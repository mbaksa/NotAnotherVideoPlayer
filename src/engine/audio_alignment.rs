//! Non-destructive alignment for clips selected from a playlist.
mod landmarks;
mod matching;
mod names;
mod otio;
mod report;
mod resolve;

pub(crate) use resolve::{
    Colors, INPUT_COLOR_SCRIPT_NAME as RESOLVE_INPUT_COLOR_SCRIPT_NAME, SCRIPT_NAME as RESOLVE_SCRIPT_NAME,
    install as install_resolve_script, save as save_resolve_script,
    save_input_color as save_resolve_input_color_script, scripts_menu_dir,
};

use super::{EngineConfig, MediaInfo, TrackId, TrackKind, probe, waveform};
use anyhow::Context;
use landmarks::{Landmarks, Outcome};
use matching::Features;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The clip colors DaVinci Resolve offers, by the names its API uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum ClipColor {
    Orange,
    Apricot,
    Yellow,
    Lime,
    Olive,
    Green,
    Teal,
    Navy,
    Blue,
    Purple,
    Violet,
    Pink,
    Tan,
    Beige,
    Brown,
    Chocolate,
}

impl ClipColor {
    pub(crate) const ALL: [ClipColor; 16] = [
        Self::Orange,
        Self::Apricot,
        Self::Yellow,
        Self::Lime,
        Self::Olive,
        Self::Green,
        Self::Teal,
        Self::Navy,
        Self::Blue,
        Self::Purple,
        Self::Violet,
        Self::Pink,
        Self::Tan,
        Self::Beige,
        Self::Brown,
        Self::Chocolate,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Orange => "Orange",
            Self::Apricot => "Apricot",
            Self::Yellow => "Yellow",
            Self::Lime => "Lime",
            Self::Olive => "Olive",
            Self::Green => "Green",
            Self::Teal => "Teal",
            Self::Navy => "Navy",
            Self::Blue => "Blue",
            Self::Purple => "Purple",
            Self::Violet => "Violet",
            Self::Pink => "Pink",
            Self::Tan => "Tan",
            Self::Beige => "Beige",
            Self::Brown => "Brown",
            Self::Chocolate => "Chocolate",
        }
    }
}

/// What to write besides the .otio timeline.
#[derive(Clone, Debug)]
pub(crate) struct ExportOptions {
    /// A plain-text report next to the timeline.
    pub report: bool,
    pub colors: Colors,
    /// Begin clip names with "*" (approximate) or "x" (not synchronized).
    pub mark_names: bool,
    /// Tracks the user chose (the playlist's sync groups): a recording's
    /// path, as given, → its track's key and name, instead of its camera's.
    pub tracks: HashMap<PathBuf, (String, String)>,
    /// Set to stop: the synchronization ends with [`SyncCancelled`].
    pub stop: Option<std::sync::Arc<AtomicBool>>,
    /// Where recordings were made (the playlist's locations): path, as
    /// given, → its locations (a recording going from one to another has
    /// several). Each location is synchronized by its own sound.
    pub locations: HashMap<PathBuf, Vec<String>>,
    /// Recordings of the time-of-day camera(s), whose clock lays out the
    /// day and places the locations in it (`assemble_by_locations`).
    pub clock: HashSet<PathBuf>,
    /// The real time of day a time-of-day camera's recording started (its
    /// path, seconds counted as if UTC), when that camera's clock was not
    /// set: the timeline's time of day goes by it.
    pub clock_start: Option<(PathBuf, i64)>,
}

/// A synchronization stopped by the user (`ExportOptions::stop`).
#[derive(Debug)]
pub(crate) struct SyncCancelled;

impl std::fmt::Display for SyncCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Synchronizing stopped")
    }
}

impl std::error::Error for SyncCancelled {}

thread_local! {
    /// This thread's synchronization's stop (`ExportOptions::stop`), so that
    /// every pairing deep down gives up at once.
    static STOP: std::cell::RefCell<Option<std::sync::Arc<AtomicBool>>> = const { std::cell::RefCell::new(None) };
}

/// Puts `ExportOptions::stop` in `STOP` while it lives.
struct StopWatch;

impl StopWatch {
    fn new(options: &ExportOptions) -> Self {
        STOP.with(|stop| *stop.borrow_mut() = options.stop.clone());
        Self
    }
}

impl Drop for StopWatch {
    fn drop(&mut self) {
        STOP.with(|stop| *stop.borrow_mut() = None);
    }
}

fn stopped() -> bool {
    STOP.with(|stop| stop.borrow().as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed)))
}

/// How many pairings run at once.
fn pairing_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8)
}

/// `pair(anchor, candidate, near)` for each job, on several threads: a
/// pairing reads only the two recordings, so the results are those of one
/// after another, in the same order (the caller then places them in turn,
/// so the outcome is the same as ever).
fn pair_jobs(sources: &[Source], jobs: &[(usize, usize, Option<i64>)], directory: &Path) -> Vec<Option<Pairing>> {
    let threads = pairing_threads().min(jobs.len());
    if threads <= 1 {
        return jobs.iter().map(|&(a, c, near)| pair(&sources[a], &sources[c], near, directory)).collect();
    }
    let stop = STOP.with(|stop| stop.borrow().clone());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new(Vec::with_capacity(jobs.len()));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                STOP.with(|s| *s.borrow_mut() = stop.clone());
                let mut mine = Vec::new();
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(a, c, near)) = jobs.get(k) else { break };
                    mine.push((k, pair(&sources[a], &sources[c], near, directory)));
                }
                done.lock().unwrap_or_else(|e| e.into_inner()).extend(mine);
            });
        }
    });
    let mut found: Vec<Option<Pairing>> = jobs.iter().map(|_| None).collect();
    for (k, pairing) in done.into_inner().unwrap_or_else(|e| e.into_inner()) {
        found[k] = pairing;
    }
    found
}

/// `pair` of each candidate against `anchor`, on several threads.
fn pair_each(sources: &[Source], anchor: usize, candidates: &[usize], directory: &Path) -> Vec<Option<Pairing>> {
    let jobs: Vec<_> = candidates.iter().map(|&c| (anchor, c, None)).collect();
    pair_jobs(sources, &jobs, directory)
}

/// The first of `jobs`, in their order, whose pairing `accept` takes: a few
/// at a time on several threads, so the answer is the one going through
/// them one by one would give.
fn first_pairing(
    sources: &[Source],
    jobs: impl IntoIterator<Item = (usize, usize)>,
    directory: &Path,
    mut accept: impl FnMut(usize, usize, &Pairing) -> bool,
) -> Option<(usize, usize, Pairing)> {
    let mut jobs = jobs.into_iter().peekable();
    while jobs.peek().is_some() {
        let batch: Vec<_> = jobs.by_ref().take(pairing_threads()).map(|(a, c)| (a, c, None)).collect();
        for ((a, c, _), pairing) in batch.iter().zip(pair_jobs(sources, &batch, directory)) {
            if let Some(pairing) = pairing
                && accept(*a, *c, &pairing)
            {
                return Some((*a, *c, pairing));
            }
        }
    }
    None
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            report: true,
            colors: Colors::default(),
            mark_names: true,
            tracks: HashMap::new(),
            stop: None,
            locations: HashMap::new(),
            clock: HashSet::new(),
            clock_start: None,
        }
    }
}

#[derive(Clone, Debug)]
struct Sequence {
    name: String,
    fps: f64,
    reference: PathBuf,
    tracks: Vec<SequenceTrack>,
    markers: Vec<Marker>,
    /// The recorder's wall-clock time at the start of the timeline, in
    /// seconds counted as if UTC, when the clips were placed by it.
    wall_clock: Option<i64>,
}

impl Sequence {
    /// Where the timeline's timecode starts: the time of day of
    /// `wall_clock`, so timecode reads as the cameras' clock.
    fn start_samples(&self) -> i64 {
        self.wall_clock.map_or(0, |t| t.rem_euclid(86_400) * waveform::SYNC_RATE as i64)
    }
}

/// A span on the timeline worth a look, such as a camera's detection event.
#[derive(Clone, Debug)]
struct Marker {
    start: i64,
    duration: i64,
    name: String,
    /// One of the marker colors Resolve's API accepts (Red, Blue, Green, Yellow…).
    color: &'static str,
    /// The location it belongs to (a surveillance system's camera).
    location: Option<String>,
}

#[derive(Clone, Debug)]
struct SequenceTrack {
    name: String,
    clips: Vec<SequenceClip>,
    guide_audio: bool,
}

impl SequenceTrack {
    /// Where its clips were recorded, when they all say the same place.
    fn location(&self) -> Option<String> {
        let first = self.clips.first()?.location.clone()?;
        self.clips.iter().all(|clip| clip.location.as_deref() == Some(first.as_str())).then_some(first)
    }
}

#[derive(Clone, Debug)]
struct SequenceClip {
    path: PathBuf,
    start: i64,
    duration: i64,
    video: Option<usize>,
    audio: Option<usize>,
    confidence: Option<f32>,
    source_timecode: Option<SourceTimecode>,
    timestamp_aligned: bool,
    /// Clock drift against the reference, in parts per million.
    drift_ppm: Option<f64>,
    /// Only the larger part of the clip matched: it was cut together from
    /// more than one moment.
    edited: bool,
    /// Placed by the time stamp in its file name (surveillance cameras).
    file_name_time: bool,
    /// Synchronized only with others that share no sound with the main
    /// timeline (an "island", numbered from 1), after the timeline's end.
    island: Option<usize>,
    /// Placed by its camera's clock among that camera's clips, from one that
    /// is not synchronized ("Set sync target by camera time"): where it is
    /// is kept, but it is in step with nothing.
    clock_only: bool,
    /// The location it was synchronized at (`assemble_by_locations`).
    location: Option<String>,
    /// Its location's reference: the clip its synchronization started from.
    location_reference: bool,
    /// Placed by its device's clock, and others were found by sound from it.
    clock_anchor: bool,
    /// Synchronized by sound to a clip placed by its clock (`clock_anchor`),
    /// or to one so synchronized: in step with it, but where it is on the
    /// timeline is only as good as that clock.
    via_clock: bool,
}

impl SequenceClip {
    /// Placed from the camera clock or from part of an edited clip.
    fn approximate(&self) -> bool {
        self.timestamp_aligned || self.edited
    }

    fn placed(&self) -> bool {
        self.confidence.is_some() || self.timestamp_aligned || self.file_name_time
    }

    /// Where it is is kept: placed, or by its camera's clock alone.
    fn positioned(&self) -> bool {
        self.placed() || self.clock_only
    }

    /// The largest error, in seconds, at either end of the clip, which is
    /// placed so that its middle is right.
    fn drift_error(&self) -> f64 {
        self.drift_ppm.unwrap_or(0.0).abs() * 1e-6 * self.duration as f64 / waveform::SYNC_RATE as f64 / 2.0
    }
}

#[derive(Clone, Copy, Debug)]
struct SourceTimecode {
    frame: i64,
    rate: f64,
}

impl SourceTimecode {
    fn parse(label: &str, rate: f64) -> Option<Self> {
        let nominal = rate.round() as i64;
        let mut parts = label.trim().split([':', ';']);
        let hours: i64 = parts.next()?.parse().ok()?;
        let minutes: i64 = parts.next()?.parse().ok()?;
        let seconds: i64 = parts.next()?.parse().ok()?;
        let frames: i64 = parts.next()?.parse().ok()?;
        if parts.next().is_some()
            || !(0..24).contains(&hours)
            || !(0..60).contains(&minutes)
            || !(0..60).contains(&seconds)
            || !(0..nominal).contains(&frames)
        {
            return None;
        }
        let minutes = 60 * hours + minutes;
        let mut frame = (60 * minutes + seconds) * nominal + frames;
        if label.contains(';') {
            if !matches!(nominal, 30 | 60) || (rate - nominal as f64 * 1000.0 / 1001.0).abs() > 0.02 {
                return None;
            }
            let drop = nominal / 15;
            if minutes % 10 != 0 && seconds == 0 && frames < drop {
                return None;
            }
            frame -= drop * (minutes - minutes / 10);
        }
        Some(Self { frame, rate })
    }
}

struct Source {
    clip: SequenceClip,
    group: String,
    /// The camera (its group as probed, without the picture look; one
    /// clock), whatever the track chosen for it.
    camera: String,
    /// Where it was recorded, as the user said (`ExportOptions::locations`;
    /// several for a recording that went from one to another).
    locations: Vec<String>,
    /// A recording of the time-of-day camera (`ExportOptions::clock`).
    clock: bool,
    label: String,
    fps: Option<f64>,
    features: Option<Features>,
    landmarks: Option<Landmarks>,
    recording_start: Option<i64>,
    /// Which run of its camera's clock `recording_start` is from: a camera
    /// that lost its clock (a flat battery) numbers its files on but dates
    /// them anew (`clock_resets`); clocks of different runs say nothing
    /// about each other.
    clock_run: u32,
}

#[derive(Default)]
pub(crate) struct ExportReport {
    pub matched: usize,
    pub timestamp_aligned: usize,
    pub unmatched: Vec<String>,
    /// Clips cut together from more than one moment; placed by their larger part.
    pub edited: Vec<String>,
    /// The clip whose ends stray furthest because of clock drift: its name,
    /// drift in ppm, and the error in seconds at its ends.
    pub largest_drift: Option<(String, f64, f64)>,
    pub reference: String,
    /// The plain-text report written next to the timeline.
    pub summary: Option<PathBuf>,
    /// Detection events from the cameras' logs, as markers.
    pub events: usize,
    /// Lower-quality copies left out because their main stream was there.
    pub skipped_copies: usize,
    /// Files with no usable picture or sound, left out.
    pub unreadable: Vec<String>,
    /// Files whose name time disagreed with their own clock, placed by the clock.
    pub corrected: Vec<String>,
    /// Why nothing could be synchronized, when it couldn't: the timeline then
    /// holds the clips by camera, one after another.
    pub failed: Option<String>,
    /// The clips in the order they were placed (the reference first).
    pub placed_order: Vec<PathBuf>,
    /// Recordings synchronized only among themselves, each island's names:
    /// after the timeline's end, as nothing ties them to it.
    pub islands: Vec<Vec<String>>,
}

/// How a synchronization goes, as it goes (`synchronize_to_otio`).
pub(crate) enum SyncEvent {
    /// Reading what recording `n` (from 0) of all is: streams, length, camera.
    Reading(usize, usize),
    /// The timeline so far is in the destination file: at first the clips by
    /// camera, one after another; at the end, where they were placed.
    Written,
    /// How far the analysis of a recording's sound is, 0 to 1 (1: done).
    Analysing(PathBuf, f32),
    /// A recording's sound envelope (`waveform::Peaks` over the whole file),
    /// as far as it is analysed, then whole.
    Sound(PathBuf, std::sync::Arc<waveform::Peaks>),
    /// The order clips were placed in, before the timeline with them is written.
    Placed(Vec<PathBuf>),
    /// How many recordings are placed so far, of all, while they are being
    /// placed; each time the timeline so far is written, `Placed` and
    /// `Rewritten` follow.
    Placing(usize, usize),
    /// The timeline in the destination file again, with the clips placed so
    /// far (the rest after its end, by camera); `Written` comes at the end.
    Rewritten,
}

pub(crate) fn synchronize_to_otio(
    paths: Vec<PathBuf>,
    requested_reference: Option<PathBuf>,
    cfg: &EngineConfig,
    directory: &Path,
    destination: &Path,
    options: &ExportOptions,
    events: &dyn Fn(SyncEvent),
) -> anyhow::Result<ExportReport> {
    let _stop = StopWatch::new(options);
    let mut seen = HashSet::new();
    let total = paths.len();
    let mut wanted = Vec::new();
    for path in paths {
        let canonical = path.canonicalize().with_context(|| format!("Could not open {}", path.display()))?;
        if seen.insert(canonical.clone()) {
            wanted.push((path, canonical));
        }
    }
    // Read on several threads, kept in the order given; the first that
    // can't be read (in that order) stops it, as ever.
    let mut probed: Vec<Option<anyhow::Result<Source>>> = wanted.iter().map(|_| None).collect();
    {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let stop = STOP.with(|stop| stop.borrow().clone());
        let (send, done) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..pairing_threads().min(wanted.len()) {
                let (send, wanted, next, stop) = (send.clone(), &wanted, &next, stop.clone());
                scope.spawn(move || {
                    STOP.with(|s| *s.borrow_mut() = stop);
                    while let Some((_, path)) = wanted.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if stopped() || send.send((path.clone(), probe_source(path.clone(), cfg))).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(send);
            for (n, (path, source)) in done.into_iter().enumerate() {
                events(SyncEvent::Reading(n, total));
                if let Some(k) = wanted.iter().position(|(_, p)| *p == path) {
                    probed[k] = Some(source);
                }
            }
        });
    }
    if stopped() {
        return Err(SyncCancelled.into());
    }
    let mut sources = Vec::new();
    for ((path, _), source) in wanted.into_iter().zip(probed) {
        let Some(source) = source else { return Err(SyncCancelled.into()) };
        let mut source = source?;
        source.locations = options.locations.get(&path).cloned().unwrap_or_default();
        source.clock = options.clock.contains(&path);
        if let Some((group, label)) = options.tracks.get(&path).cloned() {
            source.group = group;
            source.label = label;
        }
        sources.push(source);
    }
    clock_resets(&mut sources);
    // Groups the user chose are named already.
    tell_cameras_apart(
        sources
            .iter_mut()
            .filter(|s| !options.tracks.values().any(|(group, _)| *group == s.group))
            .map(|s| (s.group.as_str(), s.clip.path.as_path(), &mut s.label)),
    );
    anyhow::ensure!(sources.len() >= 2, "Select at least two distinct local recordings");
    // At once: the recordings by camera, to watch while their sound is analysed.
    let name = file_name(destination);
    let by_camera = by_camera(&sources, name.clone());
    // No "x" before every name: nothing is placed, and it is what an editor
    // gets if nothing can be.
    otio::write(&by_camera, destination, &ExportOptions { mark_names: false, ..options.clone() })?;
    events(SyncEvent::Written);
    // Recordings whose sound was read before: prepared on several threads.
    let cached: Vec<(usize, PathBuf, usize)> = sources
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let stream = s.clip.audio?;
            waveform::open_sync_cached(&s.clip.path, stream, directory)
                .is_ok()
                .then(|| (i, s.clip.path.clone(), stream))
        })
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let stop = STOP.with(|stop| stop.borrow().clone());
    let (send, prepared) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..pairing_threads().min(cached.len()) {
            let send = send.clone();
            let (cached, next, stop) = (&cached, &next, stop.clone());
            scope.spawn(move || {
                STOP.with(|s| *s.borrow_mut() = stop);
                while let Some((i, path, stream)) = cached.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if stopped() || send.send((*i, prepare(path, *stream, directory))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(send);
        for (i, result) in prepared {
            let source = &mut sources[i];
            let path = source.clip.path.clone();
            take_prepared(source, result);
            if let Some(stream) = source.clip.audio
                && let Ok(peaks) = waveform::load_cached(&path, stream, directory)
            {
                events(SyncEvent::Sound(path.clone(), std::sync::Arc::new(peaks)));
            }
            events(SyncEvent::Analysing(path, 1.0));
        }
    });
    for source in sources.iter_mut().filter(|s| s.features.is_none() && s.landmarks.is_none()) {
        if stopped() {
            break;
        }
        let path = source.clip.path.clone();
        analyse(source, cfg, directory, &|done, peaks| {
            if let Some(peaks) = peaks {
                events(SyncEvent::Sound(path.clone(), std::sync::Arc::new(peaks)));
            }
            events(SyncEvent::Analysing(path.clone(), done));
        });
        if let Some(stream) = source.clip.audio
            && let Ok(peaks) = waveform::load_cached(&path, stream, directory)
        {
            events(SyncEvent::Sound(path.clone(), std::sync::Arc::new(peaks)));
        }
        events(SyncEvent::Analysing(path, 1.0));
        if stopped() {
            break;
        }
    }
    // Stopped: back to the recordings by camera.
    let give_up = || {
        otio::write(&by_camera, destination, &ExportOptions { mark_names: false, ..options.clone() })?;
        events(SyncEvent::Written);
        Err(SyncCancelled.into())
    };
    if stopped() {
        return give_up();
    }
    let requested_reference = requested_reference.map(std::fs::canonicalize).transpose()?;
    // The timeline as it is placed, at most every 1.5 s: to watch.
    let mut last_written = std::time::Instant::now();
    let mut last_placed = 0;
    let mut placing = |sources: &[Source], reference: usize, order: &[usize]| {
        events(SyncEvent::Placing(order.len(), sources.len()));
        if order.len() == last_placed || last_written.elapsed() < std::time::Duration::from_millis(1500) {
            return;
        }
        let partial = snapshot(sources, reference, name.clone());
        let marks = ExportOptions { mark_names: false, report: false, ..options.clone() };
        if otio::write(&partial, destination, &marks).is_ok() {
            events(SyncEvent::Placed(order.iter().map(|&i| sources[i].clip.path.clone()).collect()));
            events(SyncEvent::Rewritten);
        }
        last_written = std::time::Instant::now();
        last_placed = order.len();
    };
    // A time-of-day camera: its clock lays out the day, and each location
    // is synchronized by its own sound into it.
    // (A time-of-day camera alone, no location: by sound, as ever.)
    let assembled = if sources.iter().any(|s| s.clock) && sources.iter().any(|s| !s.locations.is_empty()) {
        let clock_start = options.clock_start.as_ref().and_then(|(path, at)| Some((path.canonicalize().ok()?, *at)));
        assemble_by_locations(&mut sources, directory, name.clone(), clock_start, &mut placing)
    } else {
        let mut assembled =
            assemble(&mut sources, requested_reference.as_deref(), directory, name.clone(), &mut placing);
        // A time-of-day camera without locations still gives the timeline
        // its time of day (Idea Knockout: the Zoom's first take, its real
        // start set, left the timeline at 00:00).
        if let Ok((sequence, _)) = &mut assembled
            && sequence.wall_clock.is_none()
        {
            let clock_start =
                options.clock_start.as_ref().and_then(|(path, at)| Some((path.canonicalize().ok()?, *at)));
            sequence.wall_clock = time_of_day_at_zero(&sources, sequence, clock_start);
        }
        assembled
    };
    if stopped() {
        return give_up();
    }
    let (sequence, report) = match assembled {
        Ok(done) => done,
        // Nothing in step: the clips stay by camera, a start for an editor.
        Err(err) => {
            let unmatched = sources.iter().map(|s| file_name(&s.clip.path)).collect();
            let report = ExportReport { unmatched, failed: Some(format!("{err:#}")), ..ExportReport::default() };
            return Ok(report);
        }
    };
    events(SyncEvent::Placed(report.placed_order.clone()));
    otio::write(&sequence, destination, options)?;
    events(SyncEvent::Written);
    let summary = options.report.then(|| report::write(&sequence, destination)).transpose()?;
    Ok(ExportReport { summary, ..report })
}

/// The time of day at a synchronized timeline's start, from a recording of
/// the time-of-day camera placed on it: what the user said it started at,
/// else its own clock (a container's date is UTC, shown in local time; a
/// name's or a recorder's time is local already).
fn time_of_day_at_zero(sources: &[Source], sequence: &Sequence, clock_start: Option<(PathBuf, i64)>) -> Option<i64> {
    let rate = waveform::SYNC_RATE as i64;
    let placed = |path: &Path| {
        sequence.tracks.iter().flat_map(|t| &t.clips).find(|c| c.path == path && c.placed()).map(|c| c.start)
    };
    let day_of = |s: &Source| -> Option<i64> {
        if let Some((path, at)) = &clock_start
            && *path == s.clip.path
        {
            return Some(*at);
        }
        let at = s.recording_start?.div_euclid(rate);
        Some(if s.clip.video.is_some() { at + local_offset(at) } else { at })
    };
    // The one the user set a real start for first, then any of the camera's.
    let mut clocked: Vec<&Source> = sources.iter().filter(|s| s.clock).collect();
    clocked.sort_by_key(|s| clock_start.as_ref().is_none_or(|(path, _)| *path != s.clip.path));
    clocked.into_iter().find_map(|s| Some(day_of(s)? - placed(&s.clip.path)?.div_euclid(rate)))
}

/// How "Set sync target" places the clips not in step yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetBy {
    /// By their sound, matched against the target's.
    Sound,
    /// The target's camera's other clips, by its clock.
    Clock,
}

/// Synchronize again around `target`, a clip of a timeline NAVP made by
/// synchronizing (`destination`, rewritten). What is synchronized already,
/// and the target, stay where they are.
///
/// By sound: the clips in step with nothing yet (not synchronized, or placed
/// by a camera clock alone) are matched against the target, then against
/// each one found so, as an island grows. The clips found join the target's
/// island, or a new one; with a target in step with the timeline, the
/// timeline itself. Same rules as islands: different cameras only, at a
/// match of `ISLAND_MATCH` or more.
///
/// By clock: the target's camera's clips not synchronized are placed by the
/// camera's clock from the target (approximately, for their order in time).
///
/// Stopped (`ExportOptions::stop`), the file is put back as it was.
pub(crate) fn synchronize_to_target(
    destination: &Path,
    target: &Path,
    by: TargetBy,
    cfg: &EngineConfig,
    directory: &Path,
    options: &ExportOptions,
    events: &dyn Fn(SyncEvent),
) -> anyhow::Result<ExportReport> {
    let _stop = StopWatch::new(options);
    let before = std::fs::read(destination)?;
    let give_up = || {
        std::fs::write(destination, &before)?;
        events(SyncEvent::Written);
        Err(SyncCancelled.into())
    };
    let model = crate::sequence::Sequence::load(destination)?;
    anyhow::ensure!(model.navp_made, "Not a sequence NAVP synchronized");
    anyhow::ensure!(model.program.is_empty(), "The sequence has a recorded program; synchronizing again would lose it");
    // Each recording once, with its lane: picture lanes first (a camera's
    // sound lane may be named apart).
    let mut lanes: Vec<&crate::sequence::Track> = model.tracks.iter().filter(|t| t.video).collect();
    lanes.extend(model.tracks.iter().filter(|t| !t.video));
    let names: Vec<String> = lanes.iter().map(|t| lane_base(&t.name, None)).collect();
    let mut clips: Vec<(String, &crate::sequence::Clip)> = Vec::new();
    for (track, name) in lanes.iter().zip(&names) {
        for clip in &track.clips {
            if !clips.iter().any(|(_, c)| c.path == clip.path) {
                clips.push((lane_base(name, Some(&names)), clip));
            }
        }
    }
    let total = clips.len();
    let mut sources = Vec::new();
    // Not in step with anything.
    let mut open = Vec::new();
    for (n, (name, clip)) in clips.into_iter().enumerate() {
        if stopped() {
            return give_up();
        }
        events(SyncEvent::Reading(n, total));
        let mut source = probe_source(clip.path.clone(), cfg)?;
        source.group = name.clone();
        source.label = name;
        let c = &mut source.clip;
        c.start = (clip.start * waveform::SYNC_RATE as f64).round() as i64;
        c.drift_ppm = clip.drift.map(|(ppm, _)| ppm);
        c.clock_anchor = clip.clock_anchor;
        c.via_clock = clip.via_clock;
        let timing = clip.timing.as_deref();
        match timing {
            Some("audio") => c.confidence = Some(clip.confidence.unwrap_or(1.0) as f32),
            Some("island") => {
                c.confidence = Some(clip.confidence.unwrap_or(1.0) as f32);
                c.island = clip.island.or(Some(1));
            }
            Some("recording_timestamp") => c.timestamp_aligned = true,
            Some("file_name_time") => c.file_name_time = true,
            Some("camera_clock") => c.clock_only = true,
            _ => {}
        }
        open.push(match by {
            TargetBy::Sound => {
                matches!(timing, None | Some("unmatched") | Some("camera_clock") | Some("recording_timestamp"))
            }
            TargetBy::Clock => matches!(timing, None | Some("unmatched") | Some("camera_clock")),
        });
        sources.push(source);
    }
    // The same file however written (Windows: `\\?\` from canonicalizing).
    clock_resets(&mut sources);
    let canonical = target.canonicalize().ok();
    let seed = sources
        .iter()
        .position(|s| s.clip.path == target || (canonical.is_some() && s.clip.path.canonicalize().ok() == canonical))
        .context("The clip is not in the sequence")?;
    let reference =
        model.reference.as_ref().and_then(|r| sources.iter().position(|s| &s.clip.path == r)).unwrap_or(seed);
    let order = match by {
        TargetBy::Sound => {
            let order = grow_from_target(
                &mut sources,
                &open,
                seed,
                reference,
                &model.name,
                cfg,
                directory,
                options,
                destination,
                events,
            )?;
            if stopped() {
                return give_up();
            }
            order
        }
        TargetBy::Clock => {
            let recorded = sources[seed].recording_start.context("The clip has no recording time")?;
            // From a clip in step with something, the rest are placed
            // approximately; from one in step with nothing, they are only in
            // order around it, in step with nothing either, and it stays as
            // it is.
            let synchronized = sources[seed].clip.placed();
            if !synchronized {
                sources[seed].clip.clock_only = true;
            }
            let mut order = vec![seed];
            for index in 0..sources.len() {
                if !open[index] || index == seed || !same_clock(&sources[index], &sources[seed]) {
                    continue;
                }
                let Some(delta) = sources[index].recording_start.and_then(|r| r.checked_sub(recorded)) else {
                    continue;
                };
                // A clock set anew (a day or more apart) says nothing.
                if delta.abs() >= 24 * 3600 * waveform::SYNC_RATE as i64 {
                    continue;
                }
                let from = sources[seed].clip.start;
                let clip = &mut sources[index].clip;
                clip.start = from + delta;
                clip.timestamp_aligned = synchronized;
                clip.clock_only = !synchronized;
                order.push(index);
            }
            anyhow::ensure!(order.len() > 1, "No clip of the camera is left to place by its clock");
            order
        }
    };
    // Where the timeline now begins (a clip found may start before it):
    // the markers move with the clips.
    let earliest = sources.iter().filter(|s| s.clip.placed()).map(|s| s.clip.start).min().unwrap_or(0);
    let sequence = snapshot(&sources, reference, model.name.clone());
    events(SyncEvent::Placed(order.iter().map(|&i| sources[i].clip.path.clone()).collect()));
    otio::write(&sequence, destination, options)?;
    if !model.markers.is_empty() {
        let shift = earliest as f64 / waveform::SYNC_RATE as f64;
        let markers: Vec<_> =
            model.markers.iter().map(|m| crate::sequence::Marker { start: m.start - shift, ..m.clone() }).collect();
        crate::sequence::write_markers(destination, &markers, model.fps)?;
    }
    events(SyncEvent::Written);
    let summary = options.report.then(|| report::write(&sequence, destination)).transpose()?;
    let unmatched = sources.iter().filter(|s| !s.clip.placed()).map(|s| file_name(&s.clip.path)).collect();
    Ok(ExportReport {
        matched: order.len() - 1,
        reference: file_name(target),
        unmatched,
        summary,
        placed_order: order.iter().map(|&i| sources[i].clip.path.clone()).collect(),
        ..ExportReport::default()
    })
}

/// "Set sync target" by sound: an island grown from `seed` over the clips
/// `open`, the timeline written at most every 1.5 s to watch. The clips
/// placed, the target first.
#[allow(clippy::too_many_arguments)]
fn grow_from_target(
    sources: &mut [Source],
    open: &[bool],
    seed: usize,
    reference: usize,
    name: &str,
    cfg: &EngineConfig,
    directory: &Path,
    options: &ExportOptions,
    destination: &Path,
    events: &dyn Fn(SyncEvent),
) -> anyhow::Result<Vec<usize>> {
    let total = sources.len();
    for index in (0..sources.len()).filter(|&i| open[i] || i == seed) {
        if stopped() {
            return Ok(Vec::new());
        }
        let path = sources[index].clip.path.clone();
        analyse(&mut sources[index], cfg, directory, &|done, _| events(SyncEvent::Analysing(path.clone(), done)));
        events(SyncEvent::Analysing(path, 1.0));
    }
    anyhow::ensure!(
        sources[seed].features.as_ref().is_some_and(Features::usable),
        "The clip has no sound to synchronize by"
    );
    // The target's island: its own, none when it is in step with the
    // timeline, else a new one.
    let in_step = sources[seed].clip.confidence.is_some() && !open[seed];
    let island = match sources[seed].clip.island {
        Some(n) => Some(n),
        None if in_step => None,
        None => Some(sources.iter().filter_map(|s| s.clip.island).max().unwrap_or(0) + 1),
    };
    {
        let clip = &mut sources[seed].clip;
        clip.island = island;
        clip.confidence = clip.confidence.or(Some(1.0));
        clip.timestamp_aligned = false;
    }
    let mut taken = HashSet::from([seed]);
    let mut queue = VecDeque::from([seed]);
    let mut order = vec![seed];
    let mut last_written = std::time::Instant::now();
    while let Some(anchor) = queue.pop_front() {
        let group = sources[anchor].group.clone();
        let candidates: Vec<usize> =
            (0..sources.len()).filter(|&i| open[i] && !taken.contains(&i) && sources[i].group != group).collect();
        let pairings = pair_each(sources, anchor, &candidates, directory);
        for (index, found) in candidates.into_iter().zip(pairings) {
            let Some(found) = found else { continue };
            if found.confidence < ISLAND_MATCH {
                continue;
            }
            // Not over its own camera's recording in the target's timeline
            // (the island, or the timeline the target is in step with).
            let start = sources[anchor].clip.start + found.offset;
            let frame =
                |_: usize, s: &Source| (s.clip.confidence.is_some() && s.clip.island == island).then_some(s.clip.start);
            if clashes(sources, index, start, frame) {
                continue;
            }
            taken.insert(index);
            place(sources, anchor, index, &found);
            sources[index].clip.island = island;
            queue.push_back(index);
            order.push(index);
            events(SyncEvent::Placing(order.len() - 1, total));
            if last_written.elapsed() >= std::time::Duration::from_millis(1500) {
                let partial = snapshot(sources, reference, name.to_owned());
                let marks = ExportOptions { mark_names: false, report: false, ..options.clone() };
                if otio::write(&partial, destination, &marks).is_ok() {
                    events(SyncEvent::Placed(order.iter().map(|&i| sources[i].clip.path.clone()).collect()));
                    events(SyncEvent::Rewritten);
                }
                last_written = std::time::Instant::now();
            }
        }
    }
    Ok(order)
}

/// A lane's camera, from its name as `lay_out` wrote it: without " ·
/// Reference", "Unmatched · " and, given the other lanes' (`names`), the
/// number of a camera's second lane ("Gimbal 2").
fn lane_base(name: &str, names: Option<&[String]>) -> String {
    let name = name.strip_prefix("Unmatched · ").unwrap_or(name);
    let name = name.strip_suffix(" · Reference").unwrap_or(name);
    if let Some(names) = names
        && let Some((head, number)) = name.rsplit_once(' ')
        && number.parse::<u32>().is_ok_and(|n| n > 1)
        && names.iter().any(|other| other == head)
    {
        return head.to_owned();
    }
    name.to_owned()
}

/// The recordings by camera, each camera's one after another (by recording
/// time, then name) from the start, a second apart, none placed.
fn by_camera(sources: &[Source], name: String) -> Sequence {
    let second = waveform::SYNC_RATE as i64;
    let mut order: Vec<usize> = (0..sources.len()).collect();
    order.sort_by(|&a, &b| {
        let (a, b) = (&sources[a], &sources[b]);
        (a.recording_start.is_none(), a.recording_start, &a.clip.path).cmp(&(
            b.recording_start.is_none(),
            b.recording_start,
            &b.clip.path,
        ))
    });
    let mut ends: HashMap<&str, i64> = HashMap::new();
    let mut entries = Vec::new();
    for index in order {
        let source = &sources[index];
        let end = ends.entry(source.group.as_str()).or_insert(0);
        let mut clip = source.clip.clone();
        clip.start = *end;
        *end += clip.duration + second;
        entries.push((source.label.clone(), source.group.clone(), clip, false));
    }
    let fps = sources.iter().filter_map(|s| s.fps).next().unwrap_or(25.0);
    let mut tracks = lay_out(entries, fps, 3);
    for track in &mut tracks {
        if let Some(name) = track.name.strip_prefix("Unmatched · ") {
            track.name = name.to_owned();
        }
    }
    let reference = sources.first().map(|s| s.clip.path.clone()).unwrap_or_default();
    Sequence { name, fps, reference, tracks, markers: Vec::new(), wall_clock: None }
}

/// The timeline while it is being placed: what is placed where it goes (the
/// earliest at the start, as at the end), the rest after it, each camera's
/// one after another, as `by_camera` has them.
fn snapshot(sources: &[Source], reference: usize, name: String) -> Sequence {
    let second = waveform::SYNC_RATE as i64;
    let placed = |s: &&Source| s.clip.positioned();
    let earliest = sources.iter().filter(placed).map(|s| s.clip.start).min().unwrap_or(0);
    let after = sources.iter().filter(placed).map(|s| s.clip.start + s.clip.duration - earliest).max().unwrap_or(0);
    let reference_group = &sources[reference].group;
    let mut rest: Vec<usize> = (0..sources.len()).filter(|&i| !sources[i].clip.positioned()).collect();
    rest.sort_by(|&a, &b| {
        let (a, b) = (&sources[a], &sources[b]);
        (a.recording_start.is_none(), a.recording_start, &a.clip.path).cmp(&(
            b.recording_start.is_none(),
            b.recording_start,
            &b.clip.path,
        ))
    });
    let mut ends: HashMap<&str, i64> = HashMap::new();
    let mut entries = Vec::new();
    let placed_first = std::iter::once(reference)
        .chain((0..sources.len()).filter(|&i| i != reference && sources[i].clip.positioned()));
    for index in placed_first.chain(rest) {
        let source = &sources[index];
        let mut clip = source.clip.clone();
        if clip.positioned() {
            clip.start -= earliest;
        } else {
            let end = ends.entry(source.group.as_str()).or_insert(after + second);
            clip.start = *end;
            *end += clip.duration + second;
        }
        let label = if index == reference { format!("{} · Reference", source.label) } else { source.label.clone() };
        let guide = source.group != *reference_group && clip.video.is_some();
        entries.push((label, source.group.clone(), clip, guide));
    }
    let fps = sources.iter().filter_map(|s| s.fps).next().unwrap_or(25.0);
    let tracks = lay_out(entries, fps, 3);
    let reference = sources[reference].clip.path.clone();
    Sequence { name, fps, reference, tracks, markers: Vec::new(), wall_clock: None }
}

/// Some recorders name a file a few seconds off now and then (a Reolink
/// named the first file after a restart 10 s early). Files also carry their
/// end time in UTC; once the time zone is known from the rest of the batch,
/// a name that disagrees with its own file's clock by more than 3 s is
/// replaced by that clock. Returns the names of the files corrected.
fn correct_name_times(clips: &mut [(&mut Option<names::NameTime>, Option<f64>)]) -> Vec<String> {
    let mut differences: Vec<f64> =
        clips.iter().filter_map(|(time, tagged)| Some(time.as_ref()?.start as f64 - (*tagged)?)).collect();
    if differences.len() < 3 {
        return Vec::new();
    }
    differences.sort_by(f64::total_cmp);
    let offset = differences[differences.len() / 2];
    // The batch must agree with itself, or the tags mean something else.
    let agreeing = differences.iter().filter(|d| (*d - offset).abs() <= 3.0).count();
    if agreeing * 4 < differences.len() * 3 {
        return Vec::new();
    }
    let mut corrected = Vec::new();
    for (time, tagged) in clips.iter_mut() {
        let (Some(time), Some(tagged)) = (time.as_mut(), *tagged) else { continue };
        let by_clock = (tagged + offset).round() as i64;
        if (time.start - by_clock).abs() > 3 {
            let shift = by_clock - time.start;
            time.start = by_clock;
            time.end = time.end.map(|end| end + shift);
            corrected.push(time.file.clone());
        }
    }
    corrected
}

/// Files of one event on the lenses of one camera end together, but the
/// later lenses start recording a few seconds after the first, and the camera
/// names them with the first one's start (or an end a few seconds off): by
/// their names they would show the same movement seconds apart. A file of
/// another lens whose name shares the start or the end (or whose own clock
/// shares the end) belongs to the same event. The longest file is placed by
/// its name and the others end with it. Returns exact starts, in seconds.
///
/// A long recording is cut into files of 5 minutes, each lens on its own
/// timer: such a file (one the same lens carries on right after) ends at no
/// shared moment and keeps the time in its name.
fn lens_starts(clips: &[(Option<&names::NameTime>, Option<f64>, f64)]) -> Vec<Option<f64>> {
    let mut exact = vec![None; clips.len()];
    let end = |(time, _, duration): &(Option<&names::NameTime>, Option<f64>, f64)| {
        time.map(|t| t.end.unwrap_or(t.start + duration.round() as i64))
    };
    let continued: Vec<bool> = clips
        .iter()
        .map(|clip| {
            let (Some(time), Some(ends)) = (clip.0, end(clip)) else { return false };
            clips.iter().any(|next| {
                next.0.is_some_and(|n| {
                    n.camera.key == time.camera.key && n.start > time.start && (n.start - ends).abs() <= 2
                })
            })
        })
        .collect();
    let mut group: Vec<Option<usize>> = vec![None; clips.len()];
    for i in 0..clips.len() {
        let Some(a) = clips[i].0.filter(|t| t.camera.lens_of.is_some() && !continued[i]) else { continue };
        for j in i + 1..clips.len() {
            let Some(b) = clips[j].0.filter(|_| !continued[j]) else { continue };
            if b.camera.lens_of != a.camera.lens_of || b.camera.key == a.camera.key {
                continue;
            }
            let together = (a.start - b.start).abs() <= 1
                || end(&clips[i]).zip(end(&clips[j])).is_some_and(|(x, y)| (x - y).abs() <= 1)
                || clips[i].1.zip(clips[j].1).is_some_and(|(x, y)| ((x + clips[i].2) - (y + clips[j].2)).abs() <= 1.5);
            if together {
                let g = group[i].or(group[j]).unwrap_or(i);
                group[i] = Some(g);
                group[j] = Some(g);
            }
        }
    }
    for g in 0..clips.len() {
        let members: Vec<usize> = (0..clips.len()).filter(|&i| group[i] == Some(g)).collect();
        let Some(&longest) = members.iter().max_by(|&&a, &&b| clips[a].2.total_cmp(&clips[b].2)) else { continue };
        let Some(anchor) = clips[longest].0 else { continue };
        let ends = anchor.start as f64 + clips[longest].2;
        for &i in &members {
            exact[i] = Some(ends - clips[i].2);
        }
    }
    exact
}

/// Build a sequence from the time stamps in the file names, as surveillance
/// cameras write them, and export it like an audio-synchronized one.
pub(crate) fn sequence_from_names_to_otio(
    paths: Vec<PathBuf>,
    cfg: &EngineConfig,
    destination: &Path,
    options: &ExportOptions,
) -> anyhow::Result<ExportReport> {
    let mut seen = HashSet::new();
    let paths: Vec<PathBuf> = paths
        .into_iter()
        .filter_map(|path| path.canonicalize().ok())
        .filter(|path| seen.insert(path.clone()))
        .collect();
    anyhow::ensure!(!paths.is_empty(), "None of the selected recordings could be opened");
    // Probing opens every file; recorders leave hundreds of short ones.
    let probed: Vec<_> = std::thread::scope(|scope| {
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
        let chunks: Vec<_> = paths.chunks(paths.len().div_ceil(workers)).collect();
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|path| (path.clone(), names::parse(path), probe::sequence_media(path, cfg)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles.into_iter().flat_map(|handle| handle.join().unwrap_or_default()).collect()
    });
    let rate = waveform::SYNC_RATE as i64;
    struct Named {
        clip: SequenceClip,
        time: Option<names::NameTime>,
        fps: Option<f64>,
        /// Start by the file's own clock: its end (`creation_time`, UTC) less its duration.
        tagged_start: Option<f64>,
    }
    let mut clips = Vec::new();
    let mut unreadable = Vec::new();
    for (path, time, media) in probed {
        let Some((result, media, timecode)) = media.filter(|(_, m, _)| m.duration.is_finite() && m.duration > 0.0)
        else {
            unreadable.push(file_name(&path));
            continue;
        };
        let fps = media
            .tracks_of(TrackKind::Video)
            .find(|track| matches!(track.id, TrackId::Stream(index) if Some(index) == result.video_stream))
            .map(|track| track.fps)
            .filter(|fps| fps.is_finite() && *fps > 0.0);
        let source_timecode = timecode.as_deref().zip(fps).and_then(|(label, rate)| SourceTimecode::parse(label, rate));
        let tagged_start = media
            .metadata
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("creation_time"))
            .and_then(|(_, value)| names::parse_iso_utc(value))
            .map(|end| end - media.duration);
        clips.push(Named {
            clip: SequenceClip {
                path,
                start: 0,
                duration: (media.duration * rate as f64).round() as i64,
                video: result.video_stream,
                audio: result.audio_stream,
                confidence: None,
                source_timecode,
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
            },
            time,
            fps,
            tagged_start,
        });
    }
    let corrected =
        correct_name_times(&mut clips.iter_mut().map(|c| (&mut c.time, c.tagged_start)).collect::<Vec<_>>());
    if !corrected.is_empty() {
        log::info!("File-name times corrected by the files' own clock: {}", corrected.join(", "));
    }
    // A sub-stream is a smaller copy of a main stream of the same moment.
    let mains: Vec<(String, i64, i64)> = clips
        .iter()
        .filter_map(|c| {
            let time = c.time.as_ref()?;
            (time.camera.sub_stream_of.is_none())
                .then(|| (time.camera.key.clone(), time.start, time.start + c.clip.duration / rate))
        })
        .collect();
    let mut copies = 0;
    clips.retain(|c| {
        let Some(time) = &c.time else { return true };
        let Some(main) = &time.camera.sub_stream_of else { return true };
        let end = time.start + c.clip.duration / rate;
        let covered =
            mains.iter().any(|(key, s, e)| key == main && (end.min(*e) - time.start.max(*s)) * 2 >= end - time.start);
        copies += usize::from(covered);
        !covered
    });
    let exact = lens_starts(
        &clips
            .iter()
            .map(|c| (c.time.as_ref(), c.tagged_start, c.clip.duration as f64 / rate as f64))
            .collect::<Vec<_>>(),
    );
    let earliest =
        clips.iter().filter_map(|c| c.time.as_ref().map(|t| t.start)).min().context(
            "No time stamps were found in the file names (for example 20260705_140658 or 2026-07-05 14-06-58)",
        )?;
    let fps = clips.iter().filter_map(|c| c.fps).next().unwrap_or(25.0);
    let mut groups: Vec<String> = Vec::new();
    let mut entries = Vec::new();
    let mut after = 0;
    for (named, exact) in clips.iter_mut().zip(exact) {
        if let Some(time) = &named.time {
            named.clip.start = match exact {
                Some(start) => ((start - earliest as f64) * rate as f64).round() as i64,
                None => (time.start - earliest) * rate,
            };
            named.clip.file_name_time = true;
            after = after.max(named.clip.start + named.clip.duration);
        }
    }
    let mut unnamed = Vec::new();
    let camera_places = camera_locations(clips.iter().filter_map(|c| c.time.as_ref()));
    clips.sort_by_key(|c| (c.time.is_none(), c.clip.start));
    for named in clips {
        let (key, label) = named.time.as_ref().map_or_else(
            || ("unnamed".to_owned(), "No time in the file name".to_owned()),
            |t| (t.camera.key.clone(), t.camera.label.clone()),
        );
        if !groups.contains(&key) {
            groups.push(key.clone());
        }
        let mut clip = named.clip;
        // Several cameras (a surveillance system): each is a location of
        // its own, so the viewer shows them one by one or all together.
        clip.location = named.time.as_ref().and_then(|t| camera_places.get(&t.camera.root).cloned());
        if named.time.is_none() {
            after += rate;
            clip.start = after;
            after += clip.duration;
            unnamed.push(file_name(&clip.path));
        }
        // The cameras of one recorder share a microphone or two; only the
        // first camera's sound is on by default.
        let guide = groups.first() != Some(&key) && clip.video.is_some();
        entries.push((label, key, clip, guide));
    }
    // One camera stream cannot record two things at once. Consecutive files
    // overlap because names give whole seconds and recorders keep a few
    // seconds from before each event; the later file holds that footage too.
    let tracks = lay_out(entries, fps, (30.0 * fps).ceil() as i64);
    let roots: HashSet<PathBuf> = tracks
        .iter()
        .flat_map(|t| &t.clips)
        .filter_map(|clip| names::parse(&clip.path).map(|t| t.camera.root))
        .collect();
    let spans: Vec<(i64, i64)> = tracks
        .iter()
        .flat_map(|t| &t.clips)
        .filter(|c| c.file_name_time)
        .map(|c| (c.start, c.start + c.duration))
        .collect();
    let markers: Vec<Marker> = roots
        .iter()
        .flat_map(|root| names::reolink_events(root).into_iter().map(move |event| (root.clone(), event)))
        .map(|(root, event)| {
            let (start, duration) = ((event.start - earliest) * rate, (event.end - event.start).max(1) * rate);
            (root, event, start, duration)
        })
        .filter(|(_, _, start, duration)| spans.iter().any(|(s, e)| start < e && start + duration > *s))
        .map(|(root, event, start, duration)| Marker {
            start,
            duration,
            name: event.kind.to_owned(),
            color: event.color(),
            location: camera_places.get(&root).cloned(),
        })
        .collect();
    let reference =
        tracks.first().and_then(|t| t.clips.first()).map(|c| c.path.clone()).context("Nothing to export")?;
    let placed = tracks.iter().flat_map(|t| &t.clips).filter(|c| c.file_name_time).count();
    let sequence = Sequence {
        name: file_name(destination),
        fps,
        reference: reference.clone(),
        tracks,
        markers,
        wall_clock: Some(earliest),
    };
    otio::write(&sequence, destination, options)?;
    let summary = options.report.then(|| report::write(&sequence, destination)).transpose()?;
    Ok(ExportReport {
        matched: placed,
        timestamp_aligned: 0,
        unmatched: unnamed,
        unreadable,
        corrected,
        edited: Vec::new(),
        largest_drift: None,
        reference: file_name(&reference),
        summary,
        events: sequence.markers.len(),
        skipped_copies: copies,
        ..ExportReport::default()
    })
}

/// Note a timeline just exported for NAVP's Resolve script (`note`), and
/// keep that script in Resolve's menu if asked (`menu`). Neither is worth
/// failing the export for. Returns whether the script was new or changed.
pub(crate) fn resolve_extras(exported: &Path, note: &Path, menu: bool) -> bool {
    if let Err(err) = resolve::note_export(note, exported) {
        log::warn!("Could not note the exported timeline for Resolve: {err:#}");
    }
    if !menu {
        return false;
    }
    match resolve::install(Some(note)) {
        Ok(path) => path.is_some(),
        Err(err) => {
            log::warn!("Could not put NAVP's script in Resolve's menu: {err:#}");
            false
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_stem().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

#[cfg(test)]
pub(crate) fn probe_source_for_test(path: PathBuf) -> Option<(i64, String)> {
    let source = probe_source(path, &EngineConfig::default()).ok()?;
    Some((source.recording_start?, names::format_wall_clock(source.recording_start? / waveform::SYNC_RATE as i64)))
}

/// What a recording is (streams, length, camera), its sound not analysed yet.
fn probe_source(path: PathBuf, cfg: &EngineConfig) -> anyhow::Result<Source> {
    let (result, media, timecode) =
        probe::sequence_media(&path, cfg).with_context(|| format!("Could not inspect {}", path.display()))?;
    anyhow::ensure!(
        media.seekable && media.duration.is_finite() && media.duration > 0.0,
        "No usable duration for {}",
        path.display()
    );
    let audio = result.audio_stream;
    let video = result.video_stream;
    anyhow::ensure!(audio.is_some() || video.is_some(), "No audio or video in {}", path.display());
    let duration = (media.duration * waveform::SYNC_RATE as f64).round() as i64;
    let fps = media
        .tracks_of(TrackKind::Video)
        .find(|track| matches!(track.id, TrackId::Stream(index) if Some(index) == video))
        .map(|track| track.fps)
        .filter(|fps| fps.is_finite() && *fps > 0.0);
    let source_timecode = timecode.as_deref().zip(fps).and_then(|(label, rate)| SourceTimecode::parse(label, rate));
    // The container's date for pictures; otherwise a time in the file's
    // name (a recorder's R_20260205-110659.wav), the recorder's own clock.
    let recording_start = video
        .and_then(|_| recording_time(&media))
        .or_else(|| names::parse(&path).map(|time| time.start * waveform::SYNC_RATE as i64))
        .or_else(|| video.is_none().then(|| bwf_start(&media)).flatten());
    let (group, label) = camera_group(&path, &media, video.is_some());
    let camera = group.split(":look:").next().unwrap_or_default().to_owned();
    Ok(Source {
        clip: SequenceClip {
            path,
            start: 0,
            duration,
            video,
            audio,
            confidence: None,
            source_timecode,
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
        },
        group,
        camera,
        locations: Vec::new(),
        clock: false,
        label,
        fps,
        features: None,
        landmarks: None,
        recording_start,
        clock_run: 0,
    })
}

/// The sound's features for matching, from NAVP's cache or worked out now
/// (`progress` hears how far, 0 to 1, with the envelope so far). A bad stream leaves the recording
/// without them: it is carried in the sequence as an unmatched clip.
fn analyse(source: &mut Source, cfg: &EngineConfig, directory: &Path, progress: &dyn Fn(f32, Option<waveform::Peaks>)) {
    let Some(stream) = source.clip.audio else { return };
    let path = source.clip.path.clone();
    let prepared = (|| {
        if waveform::open_sync_cached(&path, stream, directory).is_err() {
            let percent = waveform::Progress::default();
            // Each percent once: the checkpoint is called far more often.
            let told = std::cell::Cell::new(u32::MAX);
            waveform::load_or_generate_with_sync(
                &path,
                cfg,
                stream,
                directory,
                false,
                true,
                &AtomicBool::new(false),
                &percent,
                &|| {
                    let now = percent.percent.load(Ordering::Relaxed);
                    if told.replace(now) != now {
                        progress(now as f32 / 100.0, percent.peaks.lock().take());
                    }
                    !stopped()
                },
            )?;
        }
        prepare(&path, stream, directory)
    })();
    take_prepared(source, prepared);
}

/// A recording's sound read before, ready to be matched.
fn prepare(path: &Path, stream: usize, directory: &Path) -> anyhow::Result<(Features, landmarks::Landmarks)> {
    Ok((matching::features(path, stream, directory)?, landmarks::landmarks(path, stream, directory)?))
}

fn take_prepared(source: &mut Source, prepared: anyhow::Result<(Features, landmarks::Landmarks)>) {
    match prepared {
        Ok((features, landmarks)) => {
            source.features = Some(features);
            source.landmarks = Some(landmarks);
        }
        Err(err) => log::warn!("Could not prepare synchronization audio for {}: {err:#}", source.clip.path.display()),
    }
}

/// FFmpeg exposes a MOV/MP4 recording date in UTC. Filesystem dates are
/// deliberately excluded, since copying or transcoding changes them.
fn recording_time(media: &MediaInfo) -> Option<i64> {
    use super::av::{cstr, ff};
    let (_, value) = media
        .metadata
        .iter()
        .find(|(key, value)| key.eq_ignore_ascii_case("creation_time") && value.len() >= 20 && value.ends_with('Z'))?;
    let mut micros = 0;
    let parsed = unsafe { ff::av_parse_time(&mut micros, cstr(value).as_ptr(), 0) };
    (parsed >= 0).then(|| micros / (1_000_000 / waveform::SYNC_RATE as i64))
}

fn estimate_from_same_camera(candidate: &Source, sources: &[Source]) -> Option<i64> {
    let recorded = candidate.recording_start?;
    let mut estimates = sources
        .iter()
        .filter_map(|anchor| {
            let delta = recorded.checked_sub(anchor.recording_start?)?;
            let confidence = anchor.clip.confidence?;
            // Treat clips from a shared camera clock as belonging to the same
            // shoot only within a bounded span of the anchored recording.
            (candidate.group == anchor.group
                && candidate.clock_run == anchor.clock_run
                && delta.abs() < 12 * 3600 * waveform::SYNC_RATE as i64)
                .then_some((anchor.clip.start + delta, confidence))
        })
        .collect::<Vec<_>>();
    estimates.sort_by(|a, b| b.1.total_cmp(&a.1));
    let estimate = estimates.first()?.0;
    // Contradictory anchors can indicate a reset camera clock or two same-model
    // cameras filed together. Keep those clips for audio-only matching.
    estimates.iter().all(|(other, _)| other.abs_diff(estimate) <= 3 * waveform::SYNC_RATE as u64).then_some(estimate)
}

/// Check clips that the camera clock places near audio-placed clips of the
/// same camera against whatever overlaps the estimate. Only a confirmed
/// clip is placed here; the rest wait for [`place_by_recording_times`].
fn verify_recording_times(sources: &mut [Source], directory: &Path) -> Vec<usize> {
    let mut found = Vec::new();
    for (index, candidate) in sources.iter().enumerate() {
        if candidate.clip.placed() {
            continue;
        }
        let Some(estimate) = estimate_from_same_camera(candidate, sources) else { continue };
        let end = estimate + candidate.clip.duration;
        let mut anchors: Vec<_> = sources
            .iter()
            .enumerate()
            .filter(|(_, anchor)| anchor.clip.confidence.is_some() && anchor.group != candidate.group)
            .map(|(i, anchor)| (i, end.min(anchor.clip.start + anchor.clip.duration) - estimate.max(anchor.clip.start)))
            .filter(|(_, overlap)| *overlap > 0)
            .collect();
        anchors.sort_by_key(|(_, overlap)| std::cmp::Reverse(*overlap));
        if let Some((anchor, pairing)) = anchors.iter().find_map(|&(anchor, _)| {
            let near = estimate - sources[anchor].clip.start;
            let pairing = pair(&sources[anchor], candidate, Some(near), directory)?;
            (!clashes(sources, index, sources[anchor].clip.start + pairing.offset, on_timeline))
                .then_some((anchor, pairing))
        }) {
            found.push((index, anchor, pairing));
        }
    }
    found
        .into_iter()
        .map(|(index, anchor, pairing)| {
            place(sources, anchor, index, &pairing);
            index
        })
        .collect()
}

/// Place what the audio could not confirm by the camera clock alone.
fn place_by_recording_times(sources: &mut [Source]) {
    let estimates: Vec<_> = (0..sources.len())
        .filter(|&i| !sources[i].clip.placed())
        .filter_map(|i| Some((i, estimate_from_same_camera(&sources[i], sources)?)))
        .collect();
    for (index, estimate) in estimates {
        let clip = &mut sources[index].clip;
        clip.start = estimate;
        clip.timestamp_aligned = true;
    }
}

struct Pairing {
    /// Where the candidate's time zero sits in the anchor, in samples.
    offset: i64,
    confidence: f32,
    drift_ppm: Option<f64>,
    edited: bool,
}

/// How far the camera clock may stray from an estimate placed by it.
const NEAR: i64 = 3 * waveform::SYNC_RATE as i64;

/// Match `candidate` against `anchor`, anywhere or within [`NEAR`] of an
/// estimated offset. Landmarks decide; the onset correlation is a fallback
/// for when they have too little to go on, never when they found the music
/// repeating.
fn pair(anchor: &Source, candidate: &Source, near: Option<i64>, directory: &Path) -> Option<Pairing> {
    if stopped() {
        return None;
    }
    let window = near.map(|estimate| (estimate - NEAR, estimate + NEAR));
    let outcome = anchor
        .landmarks
        .as_ref()
        .zip(candidate.landmarks.as_ref())
        .map_or(Outcome::Weak, |(a, b)| landmarks::align(a, b, window));
    let (coarse, confidence, edited) = match outcome {
        // A camera's own recording is never cut together, nor is a long
        // one: such a match is a jingle or a song heard again.
        Outcome::Found(found)
            if found.edited && (candidate.clip.video.is_some() || candidate.clip.duration > EDITED_MAX) =>
        {
            return None;
        }
        Outcome::Found(found) => (found.offset, found.confidence(), found.edited),
        Outcome::Ambiguous => return None,
        Outcome::Weak => {
            let (a, b) = anchor.features.as_ref().zip(candidate.features.as_ref())?;
            let found = match near {
                Some(estimate) => matching::align_near(a, b, estimate, 250)?,
                None => matching::align(a, b)?,
            };
            (found.offset, found.confidence, false)
        }
    };
    if near.is_none() && !edited && confidence < MIN_MATCH {
        return None;
    }
    let timing = match (anchor.clip.audio, candidate.clip.audio) {
        (Some(a), Some(b)) => matching::measure((&anchor.clip.path, a), (&candidate.clip.path, b), directory, coarse)
            .unwrap_or_else(|err| {
                log::debug!("Could not measure {} precisely: {err:#}", candidate.clip.path.display());
                None
            }),
        _ => None,
    };
    if let Some(timing) = timing {
        log::debug!(
            "{} in {}: {:.4} s, drift {:.1} ppm from {} points{}",
            file_name(&candidate.clip.path),
            file_name(&anchor.clip.path),
            timing.offset as f64 / waveform::SYNC_RATE as f64,
            timing.drift_ppm,
            timing.points,
            if edited { ", edited" } else { "" }
        );
    }
    Some(Pairing {
        offset: timing.map_or(coarse, |t| t.offset),
        confidence,
        drift_ppm: timing.filter(|t| t.drift_ppm != 0.0).map(|t| t.drift_ppm),
        edited,
    })
}

/// How strongly a recording asks to be the reference: the longest links the
/// most clips. A separate recorder wins over a camera of about the same
/// length, but songs cut from the desk do not stand in for a camera that
/// ran all evening.
fn reference_weight(source: &Source) -> u64 {
    let samples = source.features.as_ref().map_or(0, |f| f.samples);
    if source.clip.video.is_none() { samples.saturating_mul(5) / 4 } else { samples }
}

/// The least match that joins recordings into an island. On the BFS shoot
/// true matches were 0.71 and more, wrong ones 0.43 and less.
const ISLAND_MATCH: f32 = 0.6;

/// One recording of an island: (index, start within the island, match,
/// drift in ppm, edited).
type IslandMember = (usize, i64, f32, Option<f64>, bool);

/// Recordings that share no sound with the timeline may share it with each
/// other (a stretch no camera recorded with the reference): each such group
/// is synchronized around its own longest recording, as the timeline is
/// around the reference. An island a camera clock ties to the timeline (one
/// of its recordings by a camera placed there) goes there; the others are
/// returned, to go after the timeline's end.
fn islands(sources: &mut [Source], directory: &Path) -> Vec<Vec<IslandMember>> {
    let mut floating = Vec::new();
    // Tried as a seed, or in an island already.
    let mut taken: HashSet<usize> = HashSet::new();
    loop {
        let free = |taken: &HashSet<usize>| -> Vec<usize> {
            (0..sources.len())
                .filter(|i| !taken.contains(i) && !sources[*i].clip.placed())
                .filter(|&i| sources[i].features.as_ref().is_some_and(Features::usable))
                .collect()
        };
        let candidates = free(&taken);
        if candidates.len() < 2 {
            break;
        }
        let Some(&seed) = candidates.iter().max_by_key(|&&i| reference_weight(&sources[i])) else { break };
        taken.insert(seed);
        let mut members: Vec<IslandMember> = vec![(seed, 0, 1.0, None, false)];
        let mut queue = VecDeque::from([0usize]);
        while let Some(at) = queue.pop_front() {
            let (anchor, anchor_start, _, anchor_drift, _) = members[at];
            let group = &sources[anchor].group;
            // Stricter than the timeline: no reference vouches for the
            // stretch, and a camera's own clips follow one another (on the
            // BFS shoot, weak matches between them were all wrong).
            let candidates: Vec<usize> = free(&taken).into_iter().filter(|&i| sources[i].group != *group).collect();
            let found: Vec<_> = candidates
                .iter()
                .zip(pair_each(sources, anchor, &candidates, directory))
                .filter_map(|(&i, pairing)| Some((i, pairing?)))
                .filter(|(_, pairing)| pairing.confidence >= ISLAND_MATCH)
                .collect();
            for (index, pairing) in found {
                // Not over its own camera's recording in the island.
                let start = anchor_start + pairing.offset;
                let placed: HashMap<usize, i64> = members.iter().map(|m| (m.0, m.1)).collect();
                if clashes(sources, index, start, |j, _| placed.get(&j).copied()) {
                    continue;
                }
                taken.insert(index);
                let drift = match (anchor_drift, pairing.drift_ppm) {
                    (None, None) => None,
                    (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
                };
                members.push((index, anchor_start + pairing.offset, pairing.confidence, drift, pairing.edited));
                queue.push_back(members.len() - 1);
            }
        }
        if members.len() < 2 {
            continue;
        }
        // A camera clock ties it to the timeline: where its clips by a
        // camera already there say.
        let tie =
            members.iter().find_map(|&(index, at, ..)| Some(estimate_from_same_camera(&sources[index], sources)? - at));
        match tie {
            Some(shift) => {
                for (index, at, confidence, drift_ppm, edited) in members {
                    let clip = &mut sources[index].clip;
                    clip.start = shift + at;
                    clip.confidence = Some(confidence);
                    clip.drift_ppm = drift_ppm;
                    clip.edited = edited;
                    // By the clock, as far as the timeline is concerned.
                    clip.timestamp_aligned = true;
                }
            }
            None => floating.push(members),
        }
    }
    floating
}

/// Put `index` on the timeline as `found` places it against `anchor`.
/// How far a camera's recordings may seem to overlap, placed by sound (a
/// recording ends where the next starts, give or take the sync's error).
const OWN_OVERLAP: i64 = waveform::SYNC_RATE as i64;

/// `index` at `start` would overlap one of its own camera's recordings (of
/// those `frame` says are placed in the same timeline): one camera can't
/// record two at once, so the pairing that put it there is wrong (on the BFS
/// shoot, a weak link joined two sessions into one island this way).
fn clashes(sources: &[Source], index: usize, start: i64, frame: impl Fn(usize, &Source) -> Option<i64>) -> bool {
    let me = &sources[index];
    let overlap = |at: i64, other: &Source| (start + me.clip.duration).min(at + other.clip.duration) - start.max(at);
    sources.iter().enumerate().any(|(j, other)| {
        if j == index || other.camera != me.camera {
            return false;
        }
        let Some(at) = frame(j, other) else { return false };
        // One body: never two at once.
        if one_body(&me.camera) && overlap(at, other) > OWN_OVERLAP {
            return true;
        }
        // A sound recorder's files one after the other by its clock: so on
        // the timeline, the time between them as the clock says (a pairing
        // on a jingle heard again hours later put a desk's 14:35 file before
        // its 11:06 one). Not cameras: the files a Canon splits a recording
        // into all carry the recording's start.
        match (me.recording_start, other.recording_start) {
            (Some(mine), Some(theirs))
                if me.clip.video.is_none() && other.clip.video.is_none() && me.clock_run == other.clock_run =>
            {
                let apart = if mine < theirs {
                    mine + me.clip.duration <= theirs + OWN_OVERLAP
                } else {
                    theirs + other.clip.duration <= mine + OWN_OVERLAP
                };
                apart && ((at - start) - (theirs - mine)).abs() > CLOCK_SLACK
            }
            _ => false,
        }
    })
}

/// How far forward a camera's clock may jump between two files numbered one
/// after the other on a card and still be the same clock (beyond: set again
/// after it was lost).
const CLOCK_SET_AGAIN: i64 = 30 * 24 * 3600 * waveform::SYNC_RATE as i64;

/// Two recordings dated by the same clock: the same camera, and the same
/// run of its clock (`clock_resets`).
fn same_clock(a: &Source, b: &Source) -> bool {
    a.camera == b.camera && a.clock_run == b.clock_run
}

/// Recording `i` sits where its own camera's clock put it, nothing more.
fn clock_only(sources: &[Source], i: usize) -> bool {
    let clip = &sources[i].clip;
    clip.timestamp_aligned && clip.confidence.is_none() && !clip.file_name_time
}

/// Whether the clock that placed recording `i` is tied to the timeline by
/// a sure match: another recording on it found by sound (`ISLAND_MATCH` or
/// more, not cut together). A clock tied by a weak match (BFS: a desk's
/// 18 s "edited" match at 0.14) would carry its error to all it anchors.
fn clock_is_tied(sources: &[Source], i: usize) -> bool {
    sources.iter().enumerate().any(|(j, other)| {
        j != i
            && same_clock(&sources[i], other)
            && !other.clip.timestamp_aligned
            && !other.clip.edited
            && other.clip.island.is_none()
            && other.clip.confidence.is_some_and(|c| c >= ISLAND_MATCH)
    })
}

/// The number a camera gave a file (C0213, MVI_2299, 00042): the digits
/// its name ends with.
fn file_number(path: &Path) -> Option<u64> {
    let stem = path.file_stem()?.to_str()?;
    let digits = stem.len() - stem.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    (digits > 0).then(|| stem[stem.len() - digits..].parse().ok()).flatten()
}

/// A camera numbers its files on whatever its clock says: when, among one
/// camera's files in one folder (a card), a later number is dated before
/// the one before it ended (beyond `CLOCK_SLACK`), the clock was lost there
/// (a flat or unplugged battery: an A6500 on an external one goes back to
/// its first date); a jump of more than `CLOCK_SET_AGAIN` forward is the
/// clock set right again. The files from there on are on another run of
/// the clock (`Source::clock_run`), so its dates don't place them against
/// the others; their sound still does.
fn clock_resets(sources: &mut [Source]) {
    let mut cards: HashMap<(String, PathBuf), Vec<(u64, usize)>> = HashMap::new();
    for (i, source) in sources.iter().enumerate() {
        if source.camera.is_empty() || source.recording_start.is_none() {
            continue;
        }
        let Some(number) = file_number(&source.clip.path) else { continue };
        let folder = source.clip.path.parent().map(Path::to_path_buf).unwrap_or_default();
        cards.entry((source.camera.clone(), folder)).or_default().push((number, i));
    }
    // Each run after a reset is a clock of its own (runs 0 of all cards
    // are the camera's clock as it was).
    let mut next = 1;
    for files in cards.values_mut() {
        files.sort_unstable();
        let mut run = 0;
        for pair in files.windows(2) {
            let (before, after) = (&sources[pair[0].1], &sources[pair[1].1]);
            // One body records one file at a time: a later file starting
            // before the one before it ended means the clock started over
            // (an A6500 on an external battery is back at 2016-01-01 each
            // time). Split files of one recording carry its start alike.
            let ended = |a: i64| a + before.clip.duration;
            if let (Some(a), Some(b)) = (before.recording_start, after.recording_start)
                && (b + CLOCK_SLACK < ended(a) && b != a || b > a + CLOCK_SET_AGAIN)
            {
                run = next;
                next += 1;
                log::info!(
                    "{}: its camera's clock jumps here (lost, or set again); not placed by it against {}",
                    file_name(&after.clip.path),
                    file_name(&before.clip.path)
                );
            }
            sources[pair[1].1].clock_run = run;
        }
    }
}

/// A camera key that names one body: by its serial number, or a model the
/// files name on one card (an A7 IV writes no serial). Not loose files in a
/// folder, which may come from several devices.
fn one_body(camera: &str) -> bool {
    camera.starts_with("camera:")
        || camera.starts_with("recorder:")
        || camera
            .strip_prefix("video:")
            .and_then(|key| key.rsplit(':').nth(1))
            .is_some_and(|model| model.starts_with("Some("))
}

/// How far one device's consecutive recordings may be from where its clock
/// puts them apart.
const CLOCK_SLACK: i64 = 60 * waveform::SYNC_RATE as i64;

/// The least match that places a recording, unless a clock says roughly
/// where. On the BFS shoot main-pass matches of 0.0 to 0.28 were wrong; on
/// the Kmeti concert a short clip (25 s) matched 0.35, where it belongs.
const MIN_MATCH: f32 = 0.3;

/// The longest recording that may have been cut together from more than one
/// moment (a song from the desk, say). A long recording "edited" was a
/// jingle heard again elsewhere.
const EDITED_MAX: i64 = 20 * 60 * waveform::SYNC_RATE as i64;

/// Where a clip is on the timeline, if it is synchronized to it by sound
/// (not an island's).
fn on_timeline(_: usize, source: &Source) -> Option<i64> {
    (source.clip.confidence.is_some() && source.clip.island.is_none()).then_some(source.clip.start)
}

fn place(sources: &mut [Source], anchor: usize, index: usize, found: &Pairing) {
    let start = sources[anchor].clip.start + found.offset;
    let anchor_drift = sources[anchor].clip.drift_ppm;
    // The time-of-day camera's clock (the body of the clip marked, on the
    // same run of its clock) is what the user chose to lay the day out by,
    // no guess: clips found from its clips are synchronized (BFS Sync 31:
    // all but C0221 and three more were purple).
    let day_clock = sources.iter().any(|s| s.clock && same_clock(s, &sources[anchor]));
    let by_clock = sources[anchor].clip.timestamp_aligned && !day_clock;
    let via_clock = by_clock || sources[anchor].clip.via_clock;
    if by_clock {
        sources[anchor].clip.clock_anchor = true;
    }
    let clip = &mut sources[index].clip;
    clip.start = start;
    clip.confidence = Some(found.confidence);
    clip.edited = found.edited;
    clip.timestamp_aligned = false;
    clip.clock_only = false;
    clip.clock_anchor = false;
    clip.via_clock = via_clock;
    clip.drift_ppm = match (anchor_drift, found.drift_ppm) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
    };
}

/// The track synchronizing `path` would put it on (its key and label), from
/// what NAVP knows of the file (the playlist's grouping by sync tracks).
pub(crate) fn sync_track(path: &Path, media: &MediaInfo) -> (String, String) {
    let video = media.tracks_of(TrackKind::Video).any(|track| !track.is_cover_art);
    camera_group(path, media, video)
}

/// When the file was recorded (camera metadata or the container's creation
/// time), as seconds since 1970 (UTC).
pub(crate) fn recorded_at(media: &MediaInfo) -> Option<i64> {
    recording_time(media).map(|t| t / waveform::SYNC_RATE as i64)
}

/// The camera's track: its key and label. A camera's recordings in another
/// gamma or gamut (S-Log3 and S-Cinetone, say) go on a track of their own,
/// as each needs its own color transform.
fn camera_group(path: &Path, media: &MediaInfo, has_video: bool) -> (String, String) {
    let parent = path.parent().unwrap_or(Path::new("."));
    if !has_video {
        // A field recorder (its model in the BWF header): its card, wherever
        // its takes are in folders of their own (Zoom's ZOOM0001/).
        if let Some(model) = recorder_model(media) {
            let take_folder = parent.file_name().and_then(|n| n.to_str()).is_some_and(|folder| {
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
                stem.to_ascii_lowercase().starts_with(&folder.to_ascii_lowercase())
            });
            let card = if take_folder { parent.parent().unwrap_or(parent) } else { parent };
            return (format!("recorder:{}:{model}", card.display()), recorder_label(model));
        }
        let label = parent.file_name().and_then(|name| name.to_str()).unwrap_or("Recorder");
        return (format!("audio:{}", parent.display()), label.to_owned());
    }
    let (key, label) = camera_only(path, parent, media);
    if !TRACKS_BY_LOOK.load(Ordering::Relaxed) {
        return (key, label);
    }
    match picture_look(media) {
        Some(look) => (format!("{key}:look:{}", look.to_ascii_lowercase()), format!("{label} · {look}")),
        None => (key, label),
    }
}

/// Whether a camera's recordings in another gamma or gamut go on tracks of
/// their own (`Settings::sync_tracks_by_look`).
static TRACKS_BY_LOOK: AtomicBool = AtomicBool::new(true);

/// Sets `TRACKS_BY_LOOK`; whether it changed.
pub(crate) fn set_tracks_by_look(on: bool) -> bool {
    TRACKS_BY_LOOK.swap(on, Ordering::Relaxed) != on
}

/// When a recording started by its own device's clock, as the clock showed
/// it (wall-clock seconds, local time, as `names`): what synchronizing by
/// a time-of-day camera goes by.
pub(crate) fn clock_start(path: &Path, media: &MediaInfo) -> Option<i64> {
    let video = media.tracks_of(TrackKind::Video).any(|track| !track.is_cover_art);
    let rate = waveform::SYNC_RATE as i64;
    video
        .then(|| recording_time(media))
        .flatten()
        .map(|samples| {
            let utc = samples.div_euclid(rate);
            utc + local_offset(utc)
        })
        .or_else(|| names::parse(path).map(|time| time.start))
        .or_else(|| (!video).then(|| bwf_start(media)).flatten().map(|samples| samples.div_euclid(rate)))
}

/// The recorder a WAV file's BWF header names (`ZOOM Handy Recorder H6`):
/// only with the header's time reference, which music files don't have.
fn recorder_model(media: &MediaInfo) -> Option<&str> {
    let tag = |name: &str| {
        media.metadata.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.trim())
    };
    tag("time_reference")?;
    tag("encoded_by").filter(|model| !model.is_empty())
}

/// A recorder's name as people say it: `Zoom H6`, not `ZOOM Handy Recorder H6`.
fn recorder_label(model: &str) -> String {
    let short = model.replace("Handy Recorder ", "");
    match short.strip_prefix("ZOOM ") {
        Some(rest) => format!("Zoom {rest}"),
        None => short,
    }
}

/// Where a BWF file starts on its recorder's clock: the header's date and
/// time reference (samples since midnight), wall-clock time as names give
/// it (`names`), to the sample.
fn bwf_start(media: &MediaInfo) -> Option<i64> {
    let tag = |name: &str| {
        media.metadata.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.trim())
    };
    let samples: i64 = tag("time_reference")?.parse().ok()?;
    let rate = media.tracks_of(TrackKind::Audio).map(|track| track.sample_rate).find(|rate| *rate > 0)? as i64;
    let date = tag("date")?;
    let day = names::parse_date(date)?;
    Some(day * 86_400 * waveform::SYNC_RATE as i64 + samples * waveform::SYNC_RATE as i64 / rate)
}

/// The gamma and gamut the camera says it recorded in (Sony's metadata),
/// short as cameras show them: `S-Log3 / S-Gamut3.Cine`, `S-Cinetone / Rec709`.
pub(crate) fn picture_look(media: &MediaInfo) -> Option<String> {
    let camera = media.camera.as_ref()?;
    let name = |value: &Option<String>| {
        let value = value.as_deref().map(str::trim).filter(|v| !v.is_empty())?;
        let value = match value.strip_suffix("-cine") {
            Some(base) => format!("{base}.cine"),
            None => value.to_owned(),
        };
        let words: Vec<String> = value
            .split('-')
            .map(|word| {
                let mut chars = word.chars();
                chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
            })
            .collect();
        Some(words.join("-").replace(".cine", ".Cine"))
    };
    let gamma = name(&camera.capture_gamma)?;
    Some(match name(&camera.capture_gamut) {
        Some(gamut) if gamut != gamma => format!("{gamma} / {gamut}"),
        _ => gamma,
    })
}

/// A serial number that names one body. Sony's consumer cameras (A7 IV,
/// A6500) write 4294967295, all bits set, when they have none to give.
fn real_serial(serial: &str) -> Option<&str> {
    let serial = serial.trim();
    let none = serial.is_empty()
        || serial == "4294967295"
        || serial.eq_ignore_ascii_case("ffffffff")
        || serial.chars().all(|c| c == '0');
    (!none).then_some(serial)
}

/// Cameras told apart by their serial numbers are named by their model
/// alone, unless several of that model recorded: then each is numbered
/// (`PXW-X200 (Cam 1)`), in the order of its first recording's path.
/// `groups`: each recording's (key, path, name), as `sync_track` gives them.
pub(crate) fn tell_cameras_apart<'a>(groups: impl IntoIterator<Item = (&'a str, &'a Path, &'a mut String)>) {
    // `camera:{model}:{serial}`, then perhaps `:look:…`.
    let body = |key: &str| {
        let base = key.strip_prefix("camera:")?;
        let base = base.split_once(":look:").map_or(base, |(base, _)| base);
        base.rsplit_once(':').map(|(model, serial)| (model.to_owned(), serial.to_owned()))
    };
    let groups: Vec<_> = groups.into_iter().filter_map(|(key, path, label)| Some((body(key)?, path, label))).collect();
    // Each body's first recording by path: the bodies of a model are
    // numbered in that order (KAMERA 1, KAMERA 2… come out Cam 1, Cam 2…).
    let mut first: HashMap<(&str, &str), &Path> = HashMap::new();
    for ((model, serial), path, _) in &groups {
        let at = first.entry((model, serial)).or_insert(path);
        if *path < *at {
            *at = path;
        }
    }
    let mut numbers: HashMap<(String, String), usize> = HashMap::new();
    let mut models: Vec<&str> = first.keys().map(|(model, _)| *model).collect();
    models.sort_unstable();
    models.dedup();
    for model in models {
        let mut bodies: Vec<(&Path, &str)> =
            first.iter().filter(|((m, _), _)| *m == model).map(|((_, serial), path)| (*path, *serial)).collect();
        if bodies.len() < 2 {
            continue;
        }
        bodies.sort_unstable();
        for (n, (_, serial)) in bodies.into_iter().enumerate() {
            numbers.insert((model.to_owned(), serial.to_owned()), n + 1);
        }
    }
    for ((model, serial), _, label) in groups {
        if let Some(n) = numbers.get(&(model, serial)) {
            *label = match label.split_once(" · ") {
                Some((name, look)) => format!("{name} (Cam {n}) · {look}"),
                None => format!("{label} (Cam {n})"),
            };
        }
    }
}

fn camera_only(path: &Path, parent: &Path, media: &MediaInfo) -> (String, String) {
    let model = media.camera.as_ref().and_then(|camera| camera.model.as_deref());
    let serial = media
        .metadata
        .iter()
        .find(|(key, value)| {
            matches!(
                key.to_ascii_lowercase().as_str(),
                "camera_serial_number" | "serial_number" | "com.apple.proapps.serialnumber"
            ) && real_serial(value).is_some()
        })
        .map(|(_, value)| value.trim())
        .or_else(|| media.camera.as_ref().and_then(|camera| camera.serial.as_deref()).and_then(real_serial));
    if let Some(serial) = serial {
        // The serial only where it is needed: `tell_cameras_apart`.
        let label = model.unwrap_or("Camera").to_owned();
        return (format!("camera:{model:?}:{serial}"), label);
    }
    // Spot the root of a copied card even when its clips are in DCIM/100MEDIA or PRIVATE/M4ROOT/CLIP.
    let card = parent
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("DCIM") || n.eq_ignore_ascii_case("PRIVATE"))
        })
        .and_then(Path::parent)
        .unwrap_or(parent);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    let prefix = stem
        .rsplit_once('_')
        .map(|(prefix, suffix)| (prefix, suffix.trim_start_matches(|c: char| c.is_ascii_digit())))
        .filter(|(prefix, suffix)| suffix.is_empty() && prefix.to_ascii_lowercase().starts_with("cam"))
        .map(|(prefix, _)| prefix);
    let folder = card.file_name().and_then(|n| n.to_str()).unwrap_or("Camera");
    let label = match (prefix, model) {
        (Some(prefix), _) => prefix.to_owned(),
        (None, Some(model)) => format!("{folder} · {model}"),
        _ => folder.to_owned(),
    };
    (format!("video:{}:{model:?}:{prefix:?}", card.display()), label)
}

/// Park alternate mixes alongside their matching original even if neither
/// could be placed against the reference. The folder and name only narrow
/// the candidates; the audio must still agree.
fn park_unmatched(sources: &mut [Source], remaining: &mut [usize], mut after: i64) {
    let mut parked = HashSet::new();
    let title = |path: &Path| {
        file_name(path).chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>()
    };
    remaining.sort_by_key(|&index| sources[index].clip.path.components().count());
    for &index in remaining.iter() {
        if !parked.insert(index) {
            continue;
        }
        let source = &sources[index];
        let mut alternate_starts = Vec::new();
        if source.clip.video.is_none()
            && let (Some(a), Some(parent)) = (&source.features, source.clip.path.parent())
        {
            let base_title = title(&source.clip.path);
            for &other in remaining.iter().filter(|i| !parked.contains(i)) {
                let alternate = &sources[other];
                let nested = alternate.clip.path.parent().is_some_and(|p| p != parent && p.starts_with(parent));
                if alternate.clip.video.is_some() || !nested || title(&alternate.clip.path) != base_title {
                    continue;
                }
                if let Some(b) = alternate.features.as_ref()
                    && let Some(found) = matching::align(a, b)
                {
                    alternate_starts.push((other, found.offset));
                }
            }
        }
        let first = alternate_starts.iter().map(|(_, start)| *start).min().unwrap_or(0).min(0);
        let start = after + waveform::SYNC_RATE as i64 - first;
        sources[index].clip.start = start;
        after = start + sources[index].clip.duration;
        for (alternate, offset) in alternate_starts {
            parked.insert(alternate);
            sources[alternate].clip.start = start + offset;
            after = after.max(sources[alternate].clip.start + sources[alternate].clip.duration);
        }
    }
}

/// Put `(name, group, clip, guide audio)` entries on tracks: one per group,
/// plus another wherever clips of a group overlap by more than
/// `overlap_frames`. Smaller overlaps are trimmed at export.
fn lay_out(entries: Vec<(String, String, SequenceClip, bool)>, fps: f64, overlap_frames: i64) -> Vec<SequenceTrack> {
    let mut lanes: Vec<(String, SequenceTrack)> = Vec::new();
    for (name, group, clip, guide_audio) in entries {
        // Use the sequence frame grid to avoid a sub-frame overlap quantizing
        // both clips onto the same frame at export.
        let frame = |n: i64| (n as f64 * fps / waveform::SYNC_RATE as f64).round() as i64;
        let lane = lanes
            .iter_mut()
            .filter(|(key, lane)| !group.is_empty() && *key == group && lane.guide_audio == guide_audio)
            .find(|(_, lane)| {
                lane.clips.iter().all(|other| {
                    let a = frame(clip.start);
                    let b = frame(other.start);
                    (a < b && frame(clip.start + clip.duration) <= b + overlap_frames)
                        || (b < a && frame(other.start + other.duration) <= a + overlap_frames)
                })
            });
        if let Some((_, lane)) = lane {
            lane.clips.push(clip);
        } else {
            let count = lanes.iter().filter(|(k, _)| *k == group).count();
            let name = if !group.is_empty() && count > 0 { format!("{name} {}", count + 1) } else { name };
            lanes.push((group, SequenceTrack { name, clips: vec![clip], guide_audio }));
        }
    }
    let mut tracks: Vec<SequenceTrack> = lanes
        .into_iter()
        .map(|(_, mut track)| {
            track.clips.sort_by_key(|clip| clip.start);
            if track.clips.iter().all(|clip| !clip.placed()) {
                track.name = format!("Unmatched · {}", track.name);
            }
            track
        })
        .collect();
    // Editors number video and audio tracks separately. Lanes with pictures
    // come first, so a camera on V2 has its sound on A2, and the recorders
    // follow on the audio tracks after them.
    tracks.sort_by_key(|track| !track.clips.iter().any(|clip| clip.video.is_some()));
    // Each location's tracks together, in the order they first come; those
    // of no location after them.
    let mut order: Vec<String> = Vec::new();
    for location in tracks.iter().filter_map(SequenceTrack::location) {
        if !order.contains(&location) {
            order.push(location);
        }
    }
    tracks
        .sort_by_key(|track| track.location().map_or(order.len(), |l| order.iter().position(|o| *o == l).unwrap_or(0)));
    tracks
}

/// Each camera (its recordings' folder) as a location, named after its
/// folder, when the recordings come from more than one surveillance camera;
/// none otherwise.
fn camera_locations<'a>(times: impl Iterator<Item = &'a names::NameTime>) -> HashMap<PathBuf, String> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for time in times.filter(|t| t.camera.key.starts_with("reolink:")) {
        if !roots.contains(&time.camera.root) {
            roots.push(time.camera.root.clone());
        }
    }
    if roots.len() < 2 {
        return HashMap::new();
    }
    roots.sort();
    let mut names: Vec<String> = Vec::new();
    roots
        .into_iter()
        .map(|root| {
            let base = root.file_name().map_or_else(|| "Camera".to_owned(), |n| n.to_string_lossy().into_owned());
            let mut name = base.clone();
            let mut n = 2;
            while names.contains(&name) {
                name = format!("{base} {n}");
                n += 1;
            }
            names.push(name.clone());
            (root, name)
        })
        .collect()
}

/// Hears the clips placed so far: (all sources, the reference, the order
/// they were placed in).
type Placing<'a> = dyn FnMut(&[Source], usize, &[usize]) + 'a;

/// Whether placing `sources[index]` at `start` goes against its camera's
/// own clock: another clip of the camera placed (`frame`) whose start by
/// the clock (different from this one's: a camera's split files may all
/// carry the recording's start) is more than `CLOCK_SLACK` off from where
/// the two are, within half a day. A camera's clock may be wrong, but it
/// runs right between its own clips (synchronizing by locations).
fn clock_disagrees(
    sources: &[Source],
    index: usize,
    start: i64,
    frame: impl Fn(usize, &Source) -> Option<i64>,
) -> bool {
    let me = &sources[index];
    let Some(mine) = me.recording_start else { return false };
    let half_day = 12 * 3600 * waveform::SYNC_RATE as i64;
    sources.iter().enumerate().any(|(j, other)| {
        if j == index || !same_clock(other, me) || me.camera.is_empty() {
            return false;
        }
        let (Some(theirs), Some(at)) = (other.recording_start, frame(j, other)) else { return false };
        theirs != mine && (theirs - mine).abs() < half_day && ((at - start) - (theirs - mine)).abs() > CLOCK_SLACK
    })
}

/// A clip at `location` not placed yet whose camera has a clip placed there:
/// (it, where its clock puts it from the placed clip nearest in clock
/// time). The earliest such by its clock first.
fn by_own_clock(
    sources: &[Source],
    found: &[Option<String>],
    location: &str,
    here: impl Fn(usize, &[Source]) -> bool,
) -> Option<(usize, i64)> {
    let half_day = 12 * 3600 * waveform::SYNC_RATE as i64;
    (0..sources.len())
        .filter(|&i| found[i].is_none() && here(i, sources))
        .filter_map(|i| {
            let mine = sources[i].recording_start?;
            let (j, theirs) = (0..sources.len())
                .filter(|&j| found[j].as_deref() == Some(location) && same_clock(&sources[j], &sources[i]))
                .filter_map(|j| Some((j, sources[j].recording_start?)))
                .filter(|(_, theirs)| *theirs != mine && (theirs - mine).abs() < half_day)
                .min_by_key(|(_, theirs)| (theirs - mine).abs())?;
            let start = sources[j].clip.start + mine - theirs;
            let frame = |k: usize, other: &Source| (found[k].as_deref() == Some(location)).then_some(other.clip.start);
            (!clashes(sources, i, start, frame)).then_some((i, start, mine))
        })
        .min_by_key(|(_, _, mine)| *mine)
        .map(|(i, start, _)| (i, start))
}

/// How far local time is ahead of UTC at `utc` (seconds since 1970).
fn local_offset(utc: i64) -> i64 {
    #[cfg(unix)]
    {
        let time = utc as libc::time_t;
        let mut local = unsafe { std::mem::zeroed::<libc::tm>() };
        if !unsafe { libc::localtime_r(&time, &mut local) }.is_null() {
            return local.tm_gmtoff;
        }
    }
    let _ = utc;
    0
}

/// How far a time-of-day camera's clip found by sound may be from where its
/// clock puts it (the clock is right to about a second).
const CLOCK_TRUST: i64 = 3 * waveform::SYNC_RATE as i64;

/// Synchronizes recordings made at several locations at once (halls whose
/// sound has nothing in common, recording at the same time of day), tied
/// together by a time-of-day camera that went between them:
///
/// 1. The time-of-day camera's clips lay out the day by its clock.
/// 2. At each location (the user's), a clip of that camera marked as made
///    there is found by sound in a clip of a camera standing there, which
///    anchors the location in the day; from it the location's cameras are
///    synchronized by sound, clip by clip, and the time-of-day camera's
///    clips where its clock puts them over theirs are found by sound too
///    (within `CLOCK_TRUST` of the clock), each an anchor in turn. A
///    camera belongs to the location any of its clips is marked with.
/// 3. Recordings of no location are synchronized to anything placed.
/// 4. The time-of-day camera's clips found nowhere stay where the clock
///    puts them (between the locations); other recordings found nowhere
///    are parked after the end.
fn assemble_by_locations(
    sources: &mut [Source],
    directory: &Path,
    name: String,
    clock_start: Option<(PathBuf, i64)>,
    placing: &mut Placing,
) -> anyhow::Result<(Sequence, ExportReport)> {
    // The body's clips on the clock the marked ones are on (not those dated
    // after it was lost).
    let bodies: HashSet<(String, u32)> =
        sources.iter().filter(|s| s.clock).map(|s| (s.camera.clone(), s.clock_run)).collect();
    let clocked: Vec<usize> = (0..sources.len())
        .filter(|&i| {
            bodies.contains(&(sources[i].camera.clone(), sources[i].clock_run)) && sources[i].recording_start.is_some()
        })
        .collect();
    anyhow::ensure!(!clocked.is_empty(), "The time-of-day camera's recordings carry no recording time");
    let is_clock = |i: usize| clocked.contains(&i);
    // 1. The day, by the clock.
    let first = clocked.iter().filter_map(|&i| sources[i].recording_start).min().unwrap_or(0);
    let day_utc = clocked.iter().any(|&i| sources[i].clip.video.is_some());
    // A sound recorder naming its files by its clock (a desk's), the clock
    // set (within half a day of the time of day), is never placed more than
    // `CLOCK_SEARCH` from it: a jingle heard again hours later is no match.
    // Cameras' clocks are often hours off (a time zone).
    let off_the_day = |source: &Source, start: i64| {
        let Some(own) = source.recording_start.filter(|_| source.clip.video.is_none()) else { return false };
        let rate = waveform::SYNC_RATE as i64;
        let local = |samples: i64, utc: bool| {
            let seconds = samples.div_euclid(rate);
            if utc { seconds + local_offset(seconds) } else { seconds }
        };
        let apart = (local(own, source.clip.video.is_some()) - local(first + start, day_utc)).abs() * rate;
        apart > CLOCK_SEARCH && apart < 12 * 3600 * rate
    };
    for &i in &clocked {
        let clip = &mut sources[i].clip;
        clip.start = sources[i].recording_start.unwrap_or(first) - first;
        clip.timestamp_aligned = true;
    }
    let mut order: Vec<usize> = clocked.clone();
    order.sort_by_key(|&i| sources[i].clip.start);
    // A camera standing at a location: wherever any of its clips is marked.
    let mut standing: HashMap<String, String> = HashMap::new();
    for (i, source) in sources.iter().enumerate() {
        if let Some(location) = source.locations.first().cloned().filter(|_| !is_clock(i)) {
            standing.entry(source.camera.clone()).or_insert(location);
        }
    }
    let at = |i: usize, sources: &[Source], standing: &HashMap<String, String>| {
        if is_clock(i) { None } else { standing.get(&sources[i].camera).cloned() }
    };
    let mut locations: Vec<String> = sources.iter().flat_map(|s| s.locations.clone()).collect();
    locations.sort();
    locations.dedup();
    let mut found: Vec<Option<String>> = vec![None; sources.len()];
    let mut reference = None;
    // 2. Each location.
    for location in &locations {
        let here = |i: usize, sources: &[Source], standing: &HashMap<String, String>| {
            at(i, sources, standing).as_deref() == Some(location.as_str())
        };
        let cameras: Vec<usize> = (0..sources.len()).filter(|&i| here(i, sources, &standing)).collect();
        // (Found at another location already, a recording marked with this
        // one too ties the two, from where it is.)
        let seeds = clocked
            .iter()
            .filter(|&&c| sources[c].locations.contains(location) && found[c].as_deref() != Some(location.as_str()))
            .flat_map(|&c| cameras.iter().map(move |&s| (c, s)));
        let seed = first_pairing(sources, seeds, directory, |c, _, pairing| {
            // A recording going from one location to another holds each
            // location's sound for part of its length only.
            let least = if sources[c].locations.len() > 1 { MIN_MATCH } else { ISLAND_MATCH };
            pairing.confidence >= least
        });
        let Some((c, s, pairing)) = seed else {
            log::info!(
                "Location {location}: no clip of the time-of-day camera marked there matched one of its cameras"
            );
            continue;
        };
        place(sources, c, s, &pairing);
        // The clock clip stays where the clock put it: it anchors the location.
        if found[c].is_none() {
            let clip = &mut sources[c].clip;
            clip.timestamp_aligned = false;
            clip.confidence = Some(pairing.confidence);
            found[c] = Some(location.clone());
        }
        found[s] = Some(location.clone());
        // The location's own reference (`otio::write`).
        sources[s].clip.location_reference = true;
        reference.get_or_insert(s);
        order.push(s);
        placing(sources, reference.unwrap_or(s), &order);
        let mut queue = VecDeque::from([s, c]);
        loop {
            let anchor = match queue.pop_front() {
                Some(anchor) => anchor,
                // Nothing more by sound from what is placed: a clip of this
                // location's cameras still out found in a clip of the
                // time-of-day camera, whose clock places it, starts again.
                None => match seed_from_clock(
                    sources,
                    &clocked,
                    &found,
                    location,
                    |i, sources| here(i, sources, &standing),
                    directory,
                ) {
                    Some((c, i, pairing)) => {
                        place(sources, c, i, &pairing);
                        if found[c].is_none() {
                            let clip = &mut sources[c].clip;
                            clip.timestamp_aligned = false;
                            clip.confidence = Some(pairing.confidence);
                            found[c] = Some(location.clone());
                        }
                        found[i] = Some(location.clone());
                        order.push(i);
                        queue.push_back(c);
                        i
                    }
                    // None either: a clip of a camera placed here, where its
                    // own clock puts it from its clip placed nearest in time
                    // (a camera's clock runs right between its clips).
                    None => match by_own_clock(sources, &found, location, |i, sources| here(i, sources, &standing)) {
                        Some((i, start)) => {
                            sources[i].clip.start = start;
                            sources[i].clip.timestamp_aligned = true;
                            found[i] = Some(location.clone());
                            order.push(i);
                            i
                        }
                        None => break,
                    },
                },
            };
            let mut placed_now = Vec::new();
            // This location's cameras' clips, and those of cameras of no
            // location yet (which then stand here).
            let open = |i: usize, sources: &[Source], standing: &HashMap<String, String>, found: &[Option<String>]| {
                !(found[i].is_some()
                    || is_clock(i)
                    || sources[i].group == sources[anchor].group
                    || !(here(i, sources, standing) || at(i, sources, standing).is_none()))
            };
            let candidates: Vec<usize> = (0..sources.len()).filter(|&i| open(i, sources, &standing, &found)).collect();
            let pairings = pair_each(sources, anchor, &candidates, directory);
            for (i, pairing) in candidates.into_iter().zip(pairings) {
                if !open(i, sources, &standing, &found) {
                    continue;
                }
                let Some(pairing) = pairing else { continue };
                // A camera of no location joins this one only on a clear
                // match (repeated jingles are heard everywhere).
                if !here(i, sources, &standing) && pairing.confidence < ISLAND_MATCH {
                    continue;
                }
                let frame = |j: usize, other: &Source| {
                    (found[j].as_deref() == Some(location.as_str())).then_some(other.clip.start)
                };
                let start = sources[anchor].clip.start + pairing.offset;
                if clashes(sources, i, start, frame)
                    || clock_disagrees(sources, i, start, frame)
                    || off_the_day(&sources[i], start)
                {
                    continue;
                }
                place(sources, anchor, i, &pairing);
                standing.entry(sources[i].camera.clone()).or_insert_with(|| location.clone());
                found[i] = Some(location.clone());
                placed_now.push(i);
            }
            if !is_clock(anchor) {
                // The time-of-day camera's clips its clock lays over this one.
                let (from, to) =
                    (sources[anchor].clip.start, sources[anchor].clip.start + sources[anchor].clip.duration);
                for &i in &clocked {
                    let clip = &sources[i].clip;
                    if found[i].is_some() || clip.start >= to || clip.start + clip.duration <= from {
                        continue;
                    }
                    let near = clip.start - from;
                    let Some(pairing) = pair(&sources[anchor], &sources[i], Some(near), directory) else { continue };
                    if pairing.confidence < MIN_MATCH || (pairing.offset - near).abs() > CLOCK_TRUST {
                        continue;
                    }
                    place(sources, anchor, i, &pairing);
                    found[i] = Some(location.clone());
                    placed_now.push(i);
                }
                // The same camera's other clips, where its clock puts them
                // from this one, if the sound of something placed here there
                // agrees (consecutive clips share no sound).
                if let Some(recorded) = sources[anchor].recording_start {
                    for i in 0..sources.len() {
                        if found[i].is_some() || i == anchor || !same_clock(&sources[i], &sources[anchor]) {
                            continue;
                        }
                        let Some(theirs) = sources[i].recording_start else { continue };
                        let estimate = sources[anchor].clip.start + theirs - recorded;
                        let end = estimate + sources[i].clip.duration;
                        let witness = (0..sources.len()).find_map(|j| {
                            let other = &sources[j];
                            if found[j].as_deref() != Some(location.as_str())
                                || other.camera == sources[i].camera
                                || other.clip.start >= end
                                || other.clip.start + other.clip.duration <= estimate
                            {
                                return None;
                            }
                            let near = estimate - other.clip.start;
                            let pairing = pair(other, &sources[i], Some(near), directory)?;
                            (pairing.confidence >= MIN_MATCH && (pairing.offset - near).abs() <= CLOCK_TRUST)
                                .then_some((j, pairing))
                        });
                        if let Some((j, pairing)) = witness {
                            place(sources, j, i, &pairing);
                            found[i] = Some(location.clone());
                            placed_now.push(i);
                        }
                    }
                }
            }
            for i in placed_now {
                queue.push_back(i);
                order.push(i);
            }
            placing(sources, reference.unwrap_or(s), &order);
        }
    }
    // 3. Recordings of no location, against anything placed by sound.
    let mut queue: VecDeque<usize> = (0..sources.len()).filter(|&i| found[i].is_some()).collect();
    while let Some(anchor) = queue.pop_front() {
        let candidates: Vec<usize> = (0..sources.len())
            .filter(|&i| {
                !(found[i].is_some()
                    || is_clock(i)
                    || at(i, sources, &standing).is_some()
                    || sources[i].group == sources[anchor].group)
            })
            .collect();
        let pairings = pair_each(sources, anchor, &candidates, directory);
        for (i, pairing) in candidates.into_iter().zip(pairings) {
            if found[i].is_some() {
                continue;
            }
            let Some(pairing) = pairing else { continue };
            if pairing.confidence < ISLAND_MATCH {
                continue;
            }
            let at = sources[anchor].clip.start + pairing.offset;
            if clashes(sources, i, at, on_timeline)
                || clock_disagrees(sources, i, at, on_timeline)
                || off_the_day(&sources[i], at)
            {
                continue;
            }
            place(sources, anchor, i, &pairing);
            found[i] = found[anchor].clone();
            queue.push_back(i);
            order.push(i);
            placing(sources, reference.unwrap_or(anchor), &order);
        }
    }
    // The tracks of a location's cameras are named after it; the
    // time-of-day camera's clips go on a track at each location they were
    // found at (and one of their own, between the locations).
    for (i, source) in sources.iter_mut().enumerate() {
        let location = if is_clock(i) { found[i].clone() } else { standing.get(&source.camera).cloned() };
        if let Some(location) = &location {
            source.label = format!("{location} · {}", source.label);
            if is_clock(i) {
                source.group = format!("{}@{location}", source.group);
            }
        }
        source.clip.location = location;
    }
    let reference = reference.unwrap_or(order[0]);
    let mut sequence = snapshot(sources, reference, name);
    // The time of day: the time-of-day camera's clock (a container's date is
    // UTC, shown in local time; a name's time is local already), or what the
    // user said one of its recordings started at.
    let rate = waveform::SYNC_RATE as i64;
    let earliest = sources.iter().filter(|s| s.clip.positioned()).map(|s| s.clip.start).min().unwrap_or(0);
    let at_zero = (first + earliest).div_euclid(rate);
    let utc = clocked.iter().any(|&i| sources[i].clip.video.is_some());
    let local = |seconds: i64| if utc { seconds + local_offset(seconds) } else { seconds };
    let correction = clock_start
        .and_then(|(path, at)| {
            let source = clocked.iter().map(|&i| &sources[i]).find(|s| s.clip.path == path)?;
            Some(at - local(source.recording_start?.div_euclid(rate)))
        })
        .unwrap_or(0);
    sequence.wall_clock = Some(local(at_zero) + correction);
    let report = ExportReport {
        matched: sources.iter().filter(|s| s.clip.confidence.is_some()).count(),
        timestamp_aligned: sources.iter().filter(|s| s.clip.timestamp_aligned).count(),
        unmatched: sources.iter().filter(|s| !s.clip.placed()).map(|s| file_name(&s.clip.path)).collect(),
        reference: file_name(&sources[reference].clip.path),
        placed_order: order.iter().map(|&i| sources[i].clip.path.clone()).collect(),
        ..ExportReport::default()
    };
    Ok((sequence, report))
}

/// How far from where its own camera's clock puts it a location's clip is
/// looked for in the time-of-day camera's clips (camera clocks are often off
/// by minutes).
const CLOCK_SEARCH: i64 = 30 * 60 * waveform::SYNC_RATE as i64;

/// A clip at `location` not found yet whose sound a time-of-day camera's
/// clip not found yet holds (`ISLAND_MATCH` or more): (that clip, the clip,
/// their pairing). Where the clip's camera has a clip found there, only the
/// time-of-day clips its clock puts near (`CLOCK_SEARCH`) are tried.
fn seed_from_clock(
    sources: &[Source],
    clocked: &[usize],
    found: &[Option<String>],
    location: &str,
    here: impl Fn(usize, &[Source]) -> bool,
    directory: &Path,
) -> Option<(usize, usize, Pairing)> {
    let at_location = |j: usize| found[j].as_deref() == Some(location);
    // Not found yet, or found elsewhere and marked as here too.
    let open = |c: usize| {
        found[c].is_none()
            || (sources[c].locations.iter().any(|l| l == location) && found[c].as_deref() != Some(location))
    };
    let jobs = (0..sources.len()).filter(|&i| found[i].is_none() && here(i, sources)).flat_map(|i| {
        let me = &sources[i];
        let window = me.recording_start.and_then(|mine| {
            (0..sources.len())
                .filter(|&j| at_location(j) && same_clock(&sources[j], me))
                .find_map(|j| Some(sources[j].clip.start + mine - sources[j].recording_start?))
        });
        clocked
            .iter()
            .filter(move |&&c| {
                let clip = &sources[c].clip;
                open(c)
                    && window.is_none_or(|estimate| {
                        clip.start <= estimate + me.clip.duration + CLOCK_SEARCH
                            && clip.start + clip.duration >= estimate - CLOCK_SEARCH
                    })
            })
            .map(move |&c| (c, i))
    });
    first_pairing(sources, jobs, directory, |c, i, pairing| {
        let least = if sources[c].locations.len() > 1 { MIN_MATCH } else { ISLAND_MATCH };
        let start = sources[c].clip.start + pairing.offset;
        let frame = |j: usize, other: &Source| at_location(j).then_some(other.clip.start);
        pairing.confidence >= least && !clashes(sources, i, start, frame) && !clock_disagrees(sources, i, start, frame)
    })
}

fn assemble(
    sources: &mut [Source],
    requested_reference: Option<&Path>,
    directory: &Path,
    name: String,
    placing: &mut Placing,
) -> anyhow::Result<(Sequence, ExportReport)> {
    let mut eligible = sources.iter().enumerate().filter(|(_, s)| s.features.as_ref().is_some_and(Features::usable));
    let reference = if let Some(path) = requested_reference {
        eligible.find(|(_, s)| s.clip.path == path).context("The selected reference clip has no usable audio")?
    } else {
        eligible.max_by_key(|(_, s)| reference_weight(s)).context("No usable reference audio was found")?
    }
    .0;
    let mut aligned = VecDeque::from([reference]);
    let mut order = vec![reference];
    sources[reference].clip.confidence = Some(1.0);
    // Exhaust matching by audio before the camera clock narrows the search,
    // then let every clip that confirmed it serve as an anchor in turn.
    let mut clock_anchors: HashSet<usize> = HashSet::new();
    loop {
        let Some(anchor) = aligned.pop_front() else {
            let confirmed = verify_recording_times(sources, directory);
            if confirmed.is_empty() {
                // Sound alone reaches no further: recordings placed by their
                // own device's clock from a clip found by sound (a recorder's
                // later takes, a camera's later clips) anchor those no clock
                // places (a camera whose clock was lost). Idea Knockout: the
                // Zoom's takes after the first found the A6500's clips.
                place_by_recording_times(sources);
                let waiting = (0..sources.len())
                    .any(|i| sources[i].features.is_some() && (!sources[i].clip.placed() || clock_only(sources, i)));
                let mut more: Vec<usize> = (0..sources.len())
                    .filter(|&i| sources[i].clip.timestamp_aligned && !clock_anchors.contains(&i))
                    .filter(|&i| clock_is_tied(sources, i))
                    .collect();
                // One device's clock at a time, the reference's first, then
                // the one with most such clips: the other devices' clips
                // their own clock placed are then looked for by sound near
                // there, rather than all anchoring and nothing being looked
                // for (Idea Knockout: the gimbal beside the Zoom's takes).
                let camera = more
                    .iter()
                    .find(|&&i| sources[i].camera == sources[reference].camera)
                    .or_else(|| {
                        more.iter()
                            .max_by_key(|&&i| more.iter().filter(|&&j| sources[j].camera == sources[i].camera).count())
                    })
                    .map(|&i| sources[i].camera.clone());
                more.retain(|&i| Some(&sources[i].camera) == camera.as_ref());
                if !waiting || more.is_empty() {
                    break;
                }
                clock_anchors.extend(&more);
                aligned.extend(more);
                continue;
            }
            order.extend(&confirmed);
            aligned.extend(confirmed);
            continue;
        };
        if sources[anchor].features.is_none() && sources[anchor].landmarks.is_none() {
            continue;
        }
        let anchor_group = &sources[anchor].group;
        // Once clocks anchor, recordings their own clock alone placed are
        // looked for too, near where it put them: Idea Knockout's gimbal
        // clips were found from the Zoom's later takes only by hand.
        let jobs: Vec<(usize, usize, Option<i64>)> = (0..sources.len())
            .filter(|&i| anchor == reference || sources[i].group != *anchor_group)
            .filter_map(|i| {
                if !sources[i].clip.placed() {
                    Some((anchor, i, None))
                } else if !clock_anchors.is_empty() && !clock_anchors.contains(&i) && clock_only(sources, i) {
                    Some((anchor, i, Some(sources[i].clip.start - sources[anchor].clip.start)))
                } else {
                    None
                }
            })
            .collect();
        let candidates: Vec<usize> = jobs.iter().map(|j| j.1).collect();
        // Paired on several threads, then placed in turn (a pairing reads
        // only the anchor and the candidate), so the timeline can be
        // watched filling.
        let pairings = pair_jobs(sources, &jobs, directory);
        for (index, found) in candidates.into_iter().zip(pairings) {
            if let Some(found) = found
                && !clashes(sources, index, sources[anchor].clip.start + found.offset, on_timeline)
            {
                place(sources, anchor, index, &found);
                aligned.push_back(index);
                order.push(index);
                placing(sources, reference, &order);
            }
        }
    }
    place_by_recording_times(sources);
    let floating = islands(sources, directory);
    let mut by_time: Vec<usize> =
        (0..sources.len()).filter(|i| !order.contains(i) && sources[*i].clip.placed()).collect();
    by_time.sort_by_key(|&i| sources[i].clip.start);
    order.extend(by_time);
    let timestamp_aligned = sources.iter().filter(|s| s.clip.timestamp_aligned).count();
    let placed = |s: &&Source| s.clip.placed();
    let earliest = sources.iter().filter(placed).map(|s| s.clip.start).min().unwrap_or(0);
    let mut after = sources.iter().filter(placed).map(|s| s.clip.start + s.clip.duration - earliest).max().unwrap_or(0);
    // Islands no clock ties to the timeline: one after another after its end.
    let mut island_names = Vec::new();
    for (number, members) in floating.into_iter().enumerate() {
        let first = members.iter().map(|m| m.1).min().unwrap_or(0);
        let start = earliest + after + waveform::SYNC_RATE as i64 - first;
        let mut names = Vec::new();
        for &(index, at, confidence, drift_ppm, edited) in &members {
            let clip = &mut sources[index].clip;
            clip.start = start + at;
            clip.confidence = Some(confidence);
            clip.drift_ppm = drift_ppm;
            clip.edited = edited;
            clip.island = Some(number + 1);
            after = after.max(clip.start + clip.duration - earliest);
            names.push(file_name(&clip.path));
        }
        let mut members: Vec<_> = members.iter().map(|m| m.0).collect();
        members.sort_by_key(|&i| sources[i].clip.start);
        order.extend(members);
        island_names.push(names);
    }
    let placed_order = order.iter().map(|&i| sources[i].clip.path.clone()).collect();
    let matched = sources.iter().filter(|s| s.clip.confidence.is_some()).count();
    anyhow::ensure!(matched > 1, "No reliable shared audio was found between the selected recordings");
    let fps = sources.iter().filter_map(|s| s.fps).next().unwrap_or(25.0);
    let mut tracks = Vec::new();
    let reference_path = sources[reference].clip.path.clone();
    let reference_group = sources[reference].group.clone();
    let mut unmatched = Vec::new();
    let (positioned, mut remaining): (Vec<_>, Vec<_>) =
        (0..sources.len()).filter(|&i| i != reference).partition(|&i| placed(&&sources[i]));
    park_unmatched(sources, &mut remaining, after);
    for index in std::iter::once(reference).chain(positioned).chain(remaining) {
        let source = &mut sources[index];
        if source.clip.confidence.is_none() && !source.clip.timestamp_aligned {
            unmatched.push(file_name(&source.clip.path));
            let guide = source.group != reference_group && source.clip.video.is_some();
            tracks.push((source.label.clone(), source.group.clone(), source.clip.clone(), guide));
        } else {
            source.clip.start -= earliest;
            let name = if index == reference { format!("{} · Reference", source.label) } else { source.label.clone() };
            tracks.push((
                name,
                source.group.clone(),
                source.clip.clone(),
                source.group != reference_group && source.clip.video.is_some(),
            ));
        }
    }
    let tracks = lay_out(tracks, fps, 3);
    let clips = || tracks.iter().flat_map(|track| &track.clips);
    let edited = clips().filter(|clip| clip.edited).map(|clip| file_name(&clip.path)).collect();
    let largest_drift = clips()
        .filter(|clip| clip.drift_ppm.is_some())
        .max_by(|a, b| a.drift_error().total_cmp(&b.drift_error()))
        .map(|clip| (file_name(&clip.path), clip.drift_ppm.unwrap_or(0.0), clip.drift_error()));
    let report = ExportReport {
        matched,
        timestamp_aligned,
        unmatched,
        edited,
        largest_drift,
        reference: file_name(&reference_path),
        summary: None,
        events: 0,
        skipped_copies: 0,
        unreadable: Vec::new(),
        corrected: Vec::new(),
        failed: None,
        placed_order,
        islands: island_names,
    };
    Ok((Sequence { name, fps, reference: reference_path, tracks, markers: Vec::new(), wall_clock: None }, report))
}

/// A detection a surveillance camera logged while one of its files recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct FileEvent {
    /// Seconds into the file.
    pub start: f64,
    pub end: f64,
    /// "Person", "Vehicle", "Animal" or "Motion".
    pub kind: &'static str,
    /// Its marker color (a Resolve color name).
    pub color: &'static str,
}

/// The detections logged beside a surveillance camera's file (Reolink's
/// `ev_log/`), while it recorded. Blocking: reads the recorder's logs.
/// A timecode label (`04:29:13:11`, `;` for drop frame) as a frame count at `rate`.
pub fn timecode_frames(label: &str, rate: f64) -> Option<i64> {
    SourceTimecode::parse(label, rate).map(|tc| tc.frame)
}

/// The same recording in the camera's other stream: its smaller copy
/// (`low`), or the main stream of a copy (Reolink's `RecS…` beside `RecM…`).
/// `None` when there is none, or `path` already is that one.
pub fn stream_variant(path: &Path, low: bool) -> Option<std::path::PathBuf> {
    names::stream_variant(path, low)
}

/// Seconds `other` (the same recording's other stream, from
/// [`stream_variant`]) starts before `path`: added to a time in `path`, the
/// same moment in `other`.
///
/// The names' start times are off by seconds (a Duo 3's second lens named
/// its smaller stream 2 s early; its pictures were 4 s early): both files
/// carry the recording's end as `creation_time`, so each starts its length
/// before it. The names count only when that is missing.
pub fn stream_offset(path: &Path, other: &Path) -> f64 {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    static OFFSETS: LazyLock<Mutex<HashMap<(PathBuf, PathBuf), f64>>> = LazyLock::new(Default::default);
    let key = (path.to_path_buf(), other.to_path_buf());
    if let Some(off) = OFFSETS.lock().ok().and_then(|m| m.get(&key).copied()) {
        return off;
    }
    // Its end by its clock, less its length (read once).
    let start = |p: &Path| {
        let info = super::probe::cached_info(p)
            .or_else(|| super::probe::sequence_media(p, &Default::default()).map(|(_, m, _)| m))?;
        let end =
            info.metadata.iter().find(|(k, _)| k == "creation_time").and_then(|(_, v)| names::parse_iso_utc(v))?;
        (info.duration > 0.0).then_some(end - info.duration)
    };
    let off = match (start(path), start(other)) {
        (Some(a), Some(b)) if (a - b).abs() <= 10.0 => a - b,
        _ => names::stream_offset(path, other),
    };
    if let Ok(mut m) = OFFSETS.lock() {
        m.insert(key, off);
    }
    off
}

/// Whether `path` is a surveillance camera's smaller stream (`Some(true)`)
/// or its main one (`Some(false)`), by its name; `None` for other files.
/// The folder a surveillance camera keeps its recordings in (which tells
/// cameras apart), for a file named as a camera names it.
pub fn camera_root(path: &Path) -> Option<PathBuf> {
    names::parse(path).filter(|t| t.camera.key.starts_with("reolink:")).map(|t| t.camera.root)
}

pub fn is_low_stream(path: &Path) -> Option<bool> {
    names::is_low_stream(path)
}

pub fn file_events(path: &Path, duration: f64) -> Vec<FileEvent> {
    let Some(name) = names::parse(path) else { return Vec::new() };
    let start = name.start;
    let end = name.end.map_or(start as f64 + duration, |e| (e as f64).max(start as f64 + 1.0));
    names::reolink_events(&name.camera.root)
        .into_iter()
        .filter(|e| (e.start as f64) < end && (e.end.max(e.start + 1) as f64) > start as f64)
        .map(|e| FileEvent {
            start: (e.start - start) as f64,
            end: (e.end.max(e.start + 1) - start) as f64,
            kind: e.kind,
            color: e.color(),
        })
        .collect()
}

/// A surveillance camera's file (Reolink's file names) as a sequence of its
/// own: one camera, the recorder's clock, its logged detections as markers.
/// `None` for any other file. `duration` is the file's own, if known.
pub fn surveillance_sequence(path: &Path, duration: Option<f64>) -> Option<crate::sequence::Sequence> {
    let name = names::parse(path)?;
    if !name.camera.key.starts_with("reolink:") {
        return None;
    }
    let from_name = name.end.map(|end| (end - name.start) as f64).filter(|d| *d > 0.0);
    let duration = duration.filter(|d| d.is_finite() && *d > 0.0).or(from_name)?;
    let clip = crate::sequence::Clip {
        path: path.to_path_buf(),
        name: name.file.clone(),
        start: 0.0,
        duration,
        source_start: 0.0,
        color: None,
        timing: Some("file_name_time".to_owned()),
        island: None,
        confidence: None,
        drift: None,
        channel: None,
        edited: false,
        clock_anchor: false,
        via_clock: false,
    };
    let track = |video: bool| crate::sequence::Track {
        name: name.camera.label.clone(),
        video,
        enabled: true,
        clips: vec![clip.clone()],
    };
    let markers = file_events(path, duration)
        .into_iter()
        .filter(|e| e.start < duration)
        .map(|e| crate::sequence::Marker {
            start: e.start.max(0.0),
            duration: (e.end.min(duration) - e.start.max(0.0)).max(0.0),
            name: e.kind.to_owned(),
            color: e.color.to_owned(),
            note: String::new(),
            location: None,
        })
        .collect();
    Some(crate::sequence::Sequence {
        name: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        fps: 25.0,
        wall_clock: Some(name.start),
        start_timecode: 0.0,
        tracks: vec![track(true), track(false)],
        markers,
        reference: None,
        navp_made: false,
        program: Vec::new(),
        locations: Vec::new(),
        location_references: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cameras_gammas_go_on_tracks_of_their_own() {
        let media = |gamma: &str, gamut: &str| MediaInfo {
            camera: Some(crate::engine::CameraMetadata {
                model: Some("ILCE-7M4".into()),
                capture_gamma: Some(gamma.into()),
                capture_gamut: Some(gamut.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let path = Path::new("/card/PRIVATE/M4ROOT/CLIP/C0001.MP4");
        let log = camera_group(path, &media("s-log3", "s-gamut3"), true);
        let log_cine = camera_group(path, &media("s-log3-cine", "s-gamut3-cine"), true);
        let cinetone = camera_group(path, &media("s-cinetone", "rec709"), true);
        assert_ne!(log.0, log_cine.0);
        assert_ne!(log.0, cinetone.0);
        assert_eq!(log, camera_group(path, &media("s-log3", "s-gamut3"), true));
        assert!(log.1.ends_with("· S-Log3 / S-Gamut3"), "{}", log.1);
        assert!(cinetone.1.ends_with("· S-Cinetone / Rec709"), "{}", cinetone.1);
        assert!(log_cine.1.ends_with("· S-Log3.Cine / S-Gamut3.Cine"), "{}", log_cine.1);
        // One model's bodies told apart by their serial numbers, wherever
        // their cards were copied (Sony's XDCAM clips, each in its own folder).
        let body = |serial: &str| MediaInfo {
            camera: Some(crate::engine::CameraMetadata {
                model: Some("PXW-X200".into()),
                serial: Some(serial.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let clip = |card: &str, name: &str| format!("/BFS/KAMERA 1/{card}/BPAV/CLPR/{name}/{name}.MP4");
        let a = camera_group(Path::new(&clip("KARTICA 1", "OPUS_0001")), &body("0421240"), true);
        let b = camera_group(Path::new(&clip("KARTICA 3", "OPUS_0107")), &body("0421240"), true);
        let other = camera_group(Path::new(&clip("KARTICA 1", "OPUS_0001")), &body("0421288"), true);
        assert_eq!(a, b);
        assert_ne!(a.0, other.0);
        // The serial in the name only with several of that model.
        assert_eq!(a.1, "PXW-X200");
        // Several: numbered in the order of their recordings' folders.
        let paths =
            [Path::new("/BFS/KAMERA 2/a.MP4"), Path::new("/BFS/KAMERA 2/b.MP4"), Path::new("/BFS/KAMERA 1/a.MP4")];
        let mut groups = [a.clone(), b.clone(), other.clone()];
        tell_cameras_apart(groups.iter_mut().zip(paths).map(|((key, label), path)| (key.as_str(), path, label)));
        assert_eq!(groups[0].1, "PXW-X200 (Cam 2)");
        assert_eq!(groups[1].1, "PXW-X200 (Cam 2)");
        assert_eq!(groups[2].1, "PXW-X200 (Cam 1)");
        let mut alone = [a.clone()];
        tell_cameras_apart(alone.iter_mut().map(|(key, label)| (key.as_str(), paths[0], label)));
        assert_eq!(alone[0].1, "PXW-X200");
        // "No serial" (all bits set) is no body's: such clips go by card.
        let unknown = camera_group(Path::new(&clip("KARTICA 1", "OPUS_0001")), &body("4294967295"), true);
        assert!(unknown.0.starts_with("video:"), "{}", unknown.0);
        // No metadata: the camera alone, as before.
        assert!(!camera_group(path, &MediaInfo::default(), true).0.contains(":look:"));
    }

    #[test]
    fn lenses_of_one_camera_end_together() {
        let name = |file: &str| names::parse(Path::new(&format!("/cams/Reolink/Mp4Record/2026-07-05/{file}.mp4")));
        // The real files: lens 2 started 9.95, 2.60 and 4.65 s after lens 1
        // (measured on the pictures), named with the same start, or an end
        // 10 s off, or starts 2-4 s apart.
        let files = [
            (name("RecM0A_DST20260705_140658_140806_0_67_9"), 68.314),
            (name("RecM1A_DST20260705_140658_140756_0_1F_9"), 58.351),
            (name("RecM0A_DST20260705_142634_142823_0_67_9"), 109.793),
            (name("RecM1A_DST20260705_142636_142823_0_1F_9"), 107.199),
            (name("RecM0A_DST20260705_143228_143345_0_67_9"), 77.95),
            (name("RecM1A_DST20260705_143232_143345_0_1F_9"), 73.3),
            // Another camera at the same moment is not a lens of this one.
            (names::parse(Path::new("/cams/Dahua/2026-07-05/14.06.58-14.08.06.mp4")), 68.0),
        ];
        let tagged = [Some(1.0), Some(1.0), None, None, None, None, None];
        let clips: Vec<_> = files
            .iter()
            .zip(tagged)
            .map(|((time, duration), tag)| (time.as_ref(), tag.map(|t: f64| t), *duration))
            .collect();
        let starts = lens_starts(&clips);
        let gap = |a: usize, b: usize| starts[b].unwrap() - starts[a].unwrap();
        assert!((gap(0, 1) - 9.963).abs() < 0.01, "{starts:?}");
        assert!((gap(2, 3) - 2.594).abs() < 0.01, "{starts:?}");
        assert!((gap(4, 5) - 4.65).abs() < 0.01, "{starts:?}");
        assert_eq!(starts[6], None);

        // The first 5 minutes of a long recording, carried on in the next
        // file by both lenses: no shared end, the names stand.
        let files = [
            (name("RecM0A_DST20260705_160535_161035_0_67_9"), 300.042),
            (name("RecM1A_DST20260705_160538_161038_0_1F_9"), 300.004),
            (name("RecM0A_DST20260705_161034_161158_0_67_9"), 84.656),
            (name("RecM1A_DST20260705_161037_161158_0_1F_9"), 81.546),
        ];
        let clips: Vec<_> = files.iter().map(|(time, duration)| (time.as_ref(), None, *duration)).collect();
        let starts = lens_starts(&clips);
        assert_eq!(starts[..2], [None, None]);
        // Measured on the pictures: 3.10 s.
        assert!((starts[3].unwrap() - starts[2].unwrap() - 3.11).abs() < 0.01, "{starts:?}");
    }

    #[test]
    fn names_trust_the_files_clock_over_a_wrong_name() {
        let name = |stamp: &str| {
            names::parse(Path::new(&format!(
                "/cams/Reolink/Mp4Record/2026-07-05/RecM1A_DST20260705_{stamp}_0_1F_9.mp4"
            )))
        };
        let mut times = [name("140658_140756"), name("161229_161554"), name("172320_172818"), name("183833_184051")];
        let starts: Vec<i64> = times.iter().map(|t| t.as_ref().unwrap().start).collect();
        // Tags in UTC (two hours behind), about a second after the names; the first file really began 10 s later.
        let tagged = [starts[0] + 10 - 7200, starts[1] + 1 - 7200, starts[2] - 7200, starts[3] + 1 - 7200];
        let mut pairs: Vec<_> = times.iter_mut().zip(tagged).map(|(t, s)| (t, Some(s as f64))).collect();
        let corrected = correct_name_times(&mut pairs);
        assert_eq!(corrected.len(), 1, "{corrected:?}");
        assert!(corrected[0].contains("140658"));
        assert_eq!(times[0].as_ref().unwrap().start, starts[0] + 9);
        assert_eq!(times[1].as_ref().unwrap().start, starts[1]);
    }

    fn write_wav(path: &Path, samples: &[i16]) -> std::io::Result<()> {
        let size = (samples.len() * 2) as u32;
        let rate = waveform::SYNC_RATE as u32;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36 + size).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        bytes.extend((2 * rate).to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(size.to_le_bytes());
        bytes.extend(samples.iter().flat_map(|x| x.to_le_bytes()));
        std::fs::write(path, bytes)
    }

    #[test]
    fn a_camera_known_by_its_serial_records_one_clip_at_a_time() {
        let second = waveform::SYNC_RATE as i64;
        let source = |camera: &str, start: i64| Source {
            clip: SequenceClip {
                path: PathBuf::from(format!("{camera}-{start}")),
                start,
                duration: 800 * second,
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
            },
            group: camera.into(),
            camera: camera.into(),
            locations: Vec::new(),
            clock: false,
            label: camera.into(),
            fps: Some(25.0),
            features: None,
            landmarks: None,
            recording_start: None,
            clock_run: 0,
        };
        let sources = [
            source("camera:Some(\"PXW-X200\"):0421288", 0),
            source("camera:Some(\"PXW-X200\"):0421288", 0),
            source("camera:Some(\"PXW-X200\"):0421240", 0),
            source("card:/a", 0),
            source("card:/a", 0),
        ];
        // Over its own camera's clip: no; right after it: yes; another
        // camera's, or a body not known by its serial: never in the way.
        assert!(clashes(&sources, 1, 300 * second, on_timeline));
        assert!(!clashes(&sources, 1, 800 * second, on_timeline));
        assert!(!clashes(&sources, 2, 0, |j, s| (j != 0 && j != 1).then_some(s.clip.start)));
        assert!(!clashes(&sources, 4, 0, on_timeline));
        // A recorder's files, one after another by its clock: where the
        // clock puts them apart, give or take a minute, and nowhere else.
        let mut desk = [source("audio:/desk", 0), source("audio:/desk", 0)];
        desk[0].recording_start = Some(0);
        desk[0].clip.video = None;
        desk[1].clip.video = None;
        desk[1].recording_start = Some(1000 * second);
        assert!(!clashes(&desk, 1, 1030 * second, on_timeline));
        assert!(clashes(&desk, 1, -9000 * second, on_timeline));
        assert!(clashes(&desk, 1, 900 * second, on_timeline));
    }

    #[test]
    fn alignment_uses_only_consistent_anchors_from_the_same_camera() {
        let source = |group: &str, seconds: i64, position, confidence| Source {
            clip: SequenceClip {
                path: PathBuf::from(group),
                start: position,
                duration: 8000,
                video: Some(0),
                audio: Some(1),
                confidence,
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
            },
            group: group.into(),
            camera: group.into(),
            locations: Vec::new(),
            clock: false,
            label: group.into(),
            fps: Some(25.0),
            features: None,
            landmarks: None,
            recording_start: Some(seconds * waveform::SYNC_RATE as i64),
            clock_run: 0,
        };
        let candidate = source("Camera A", 110, 0, None);
        let good = source("Camera A", 100, 8_000, Some(0.9));
        let other_camera = source("Camera B", 111, 95_000, Some(1.0));
        assert_eq!(estimate_from_same_camera(&candidate, &[good, other_camera]), Some(88_000));
        let inconsistent = source("Camera A", 120, 99_000, Some(0.8));
        assert_eq!(
            estimate_from_same_camera(&candidate, &[inconsistent, source("Camera A", 100, 8_000, Some(0.9))]),
            None
        );
    }

    #[test]
    fn a_camera_clock_set_anew_starts_another_run() {
        let rate = waveform::SYNC_RATE as i64;
        let day = 24 * 3600 * rate;
        let clip = |name: &str, at: i64| Source {
            clip: SequenceClip {
                path: PathBuf::from(format!("/card/{name}.MP4")),
                start: 0,
                duration: 60 * rate,
                video: Some(0),
                audio: Some(1),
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
            },
            group: "ILCE-6500".into(),
            camera: "ILCE-6500".into(),
            locations: Vec::new(),
            clock: false,
            label: "ILCE-6500".into(),
            fps: Some(25.0),
            features: None,
            landmarks: None,
            recording_start: Some(at),
            clock_run: 0,
        };
        // C0011 after a flat battery (back to its first date), C0013 after
        // the clock was set again; C0012 on the lost clock with C0011.
        let year = 365 * day;
        let mut sources =
            vec![clip("C0010", 9 * year), clip("C0012", 600 * rate), clip("C0011", 0), clip("C0013", 9 * year + day)];
        clock_resets(&mut sources);
        let runs: Vec<u32> = sources.iter().map(|s| s.clock_run).collect();
        assert_eq!(runs[0], 0);
        assert!(runs[2] != 0 && runs[1] == runs[2]);
        assert!(runs[3] != 0 && runs[3] != runs[2]);
        assert!(!same_clock(&sources[0], &sources[3]));
        // Idea Knockout's A6500: each file starts again at 2016-01-01 00:00,
        // a second or so after the one before it began, long before it ended.
        let mut sources = vec![clip("C0001", 4 * rate), clip("C0002", 5 * rate), clip("C0003", 36 * rate)];
        for source in &mut sources {
            source.clip.duration = 3600 * rate;
        }
        clock_resets(&mut sources);
        let runs: Vec<u32> = sources.iter().map(|s| s.clock_run).collect();
        assert!(runs[0] == 0 && runs[1] != 0 && runs[2] != 0 && runs[1] != runs[2], "{runs:?}");
        assert_eq!(file_number(Path::new("/x/MVI_2299.MOV")), Some(2299));
        assert_eq!(file_number(Path::new("/x/clip.wav")), None);
    }

    #[test]
    fn a_recording_going_from_one_location_to_another_ties_them() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-roaming-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let result = (|| {
            let noise = |seed: u32, seconds: usize, spacing: usize| {
                let mut rng = seed;
                (0..waveform::SYNC_RATE * seconds)
                    .map(|i| {
                        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                        ((rng >> 16) as i16) / if i % (spacing + i / 950) < 510 { 1 } else { 6 }
                    })
                    .collect::<Vec<i16>>()
            };
            // Two halls from 11:00:00; a recorder with someone walking from
            // hall A (its first 8 s) into hall B (the next 8 s).
            let (a, b) = (noise(1340, 20, 3000), noise(977, 20, 4300));
            let rate = waveform::SYNC_RATE;
            let walk: Vec<i16> = a[..8 * rate].iter().chain(&b[8 * rate..16 * rate]).copied().collect();
            let files = [("a/hall a.wav", &a[..]), ("b/hall b.wav", &b[..]), ("walk/R_20260205-110000.wav", &walk[..])];
            for (name, pcm) in files {
                let path = root.join(name);
                std::fs::create_dir_all(path.parent().unwrap())?;
                write_wav(&path, pcm)?;
            }
            let walk_path = root.join("walk/R_20260205-110000.wav");
            let options = ExportOptions {
                locations: HashMap::from([
                    (root.join("a/hall a.wav"), vec!["Hall A".to_owned()]),
                    (root.join("b/hall b.wav"), vec!["Hall B".to_owned()]),
                    (walk_path.clone(), vec!["Hall A".to_owned(), "Hall B".to_owned()]),
                ]),
                clock: HashSet::from([walk_path]),
                ..ExportOptions::default()
            };
            let output = root.join("synced.otio");
            let files = files.iter().map(|(name, _)| root.join(name)).collect();
            synchronize_to_otio(files, None, &EngineConfig::default(), &root, &output, &options, &|_| {})?;
            let sequence = crate::sequence::Sequence::load(&output)?;
            let clip = |name: &str| {
                sequence.tracks.iter().flat_map(|t| &t.clips).find(|c| c.path.ends_with(name)).cloned().unwrap()
            };
            assert_eq!(clip("hall b.wav").timing.as_deref(), Some("audio"));
            assert!((clip("hall a.wav").start - clip("hall b.wav").start).abs() < 0.01);
            assert!((clip("R_20260205-110000.wav").start - clip("hall a.wav").start).abs() < 0.01);
            anyhow::Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn locations_are_placed_in_the_day_by_the_time_of_day_camera() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-locations-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let result = (|| {
            let noise = |seed: u32, seconds: usize, spacing: usize| {
                let mut rng = seed;
                (0..waveform::SYNC_RATE * seconds)
                    .map(|i| {
                        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                        ((rng >> 16) as i16) / if i % (spacing + i / 950) < 510 { 1 } else { 6 }
                    })
                    .collect::<Vec<i16>>()
            };
            // Two halls recording the same 20 s, sharing no sound; the
            // time-of-day camera (a recorder naming its files by the time)
            // in hall A at 11:00:05, in hall B at 11:00:12, in a corridor at
            // 11:00:30.
            let (a, b, corridor) = (noise(1340, 20, 3000), noise(977, 20, 4300), noise(4242, 6, 3600));
            let rate = waveform::SYNC_RATE;
            let files = [
                ("a/hall a.wav", &a[..]),
                ("b/hall b.wav", &b[..]),
                ("clock/R_20260205-110005.wav", &a[5 * rate..9 * rate]),
                ("clock/R_20260205-110012.wav", &b[12 * rate..16 * rate]),
                ("clock/R_20260205-110030.wav", &corridor[..]),
            ];
            for (name, pcm) in files {
                let path = root.join(name);
                std::fs::create_dir_all(path.parent().unwrap())?;
                write_wav(&path, pcm)?;
            }
            let at = |name: &str, location: &str| (root.join(name), vec![location.to_owned()]);
            let options = ExportOptions {
                locations: HashMap::from([
                    at("a/hall a.wav", "Hall A"),
                    at("clock/R_20260205-110005.wav", "Hall A"),
                    at("clock/R_20260205-110012.wav", "Hall B"),
                    at("b/hall b.wav", "Hall B"),
                ]),
                clock: HashSet::from([root.join("clock/R_20260205-110005.wav")]),
                ..ExportOptions::default()
            };
            let output = root.join("synced.otio");
            let report = synchronize_to_otio(
                files.iter().map(|(name, _)| root.join(name)).collect(),
                None,
                &EngineConfig::default(),
                &root,
                &output,
                &options,
                &|_| {},
            )?;
            assert!(report.failed.is_none());
            let sequence = crate::sequence::Sequence::load(&output)?;
            let clip = |name: &str| {
                sequence.tracks.iter().flat_map(|t| &t.clips).find(|c| c.path.ends_with(name)).cloned().unwrap()
            };
            let start = |name: &str| clip(name).start;
            // Both halls at 11:00:00, each by its own sound.
            assert!((start("hall a.wav") - start("hall b.wav")).abs() < 0.01);
            assert!((start("R_20260205-110005.wav") - start("hall a.wav") - 5.0).abs() < 0.01);
            assert!((start("R_20260205-110012.wav") - start("hall b.wav") - 12.0).abs() < 0.01);
            assert_eq!(clip("hall b.wav").timing.as_deref(), Some("audio"));
            // The corridor where the clock puts it.
            assert!((start("R_20260205-110030.wav") - start("hall a.wav") - 30.0).abs() < 0.01);
            assert_eq!(clip("R_20260205-110030.wav").timing.as_deref(), Some("recording_timestamp"));
            assert!(sequence.tracks.iter().any(|t| t.name.starts_with("Hall B · ")));
            // The timeline in the time of day, from the halls' start.
            let day = crate::sequence::parse_wall_clock;
            assert_eq!(sequence.wall_clock, day("2026-02-05 11:00:00"));
            assert_eq!(sequence.location_names(), ["Hall A", "Hall B", "Other"]);
            assert!(sequence.reference_at(Some("Hall B")).is_some_and(|p| p.ends_with("hall b.wav")));
            // The camera's clock was an hour off: a recording's real start.
            let set = ExportOptions {
                clock_start: Some((root.join("clock/R_20260205-110012.wav"), day("2026-02-05 12:00:12").unwrap())),
                ..options
            };
            let files = files.iter().map(|(name, _)| root.join(name)).collect();
            synchronize_to_otio(files, None, &EngineConfig::default(), &root, &output, &set, &|_| {})?;
            let sequence = crate::sequence::Sequence::load(&output)?;
            assert_eq!(sequence.wall_clock, day("2026-02-05 12:00:00"));
            anyhow::Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn recordings_sharing_sound_only_with_each_other_make_an_island() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-island-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let result = (|| {
            // Bursts of noise; `spacing` sets their rhythm, so the two
            // recordings share nothing.
            let noise = |seed: u32, seconds: usize, spacing: usize| {
                let mut rng = seed;
                (0..waveform::SYNC_RATE * seconds)
                    .map(|i| {
                        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                        ((rng >> 16) as i16) / if i % (spacing + i / 950) < 510 { 1 } else { 6 }
                    })
                    .collect::<Vec<i16>>()
            };
            let (main, other) = (noise(1340, 12, 3000), noise(977, 10, 4300));
            let rate = waveform::SYNC_RATE;
            // The island's two in folders of their own: two recorders.
            let files = [
                ("main.wav", &main[..]),
                ("main part.wav", &main[3 * rate..7 * rate]),
                ("b/island.wav", &other[..]),
                ("c/island part.wav", &other[2 * rate..6 * rate]),
            ];
            for (name, pcm) in files {
                let path = root.join(name);
                std::fs::create_dir_all(path.parent().unwrap())?;
                write_wav(&path, pcm)?;
            }
            let output = root.join("synced.otio");
            let report = synchronize_to_otio(
                files.iter().map(|(name, _)| root.join(name)).collect(),
                None,
                &EngineConfig::default(),
                &root,
                &output,
                &ExportOptions::default(),
                &|_| {},
            )?;
            assert!(report.failed.is_none());
            assert_eq!(report.reference, "main");
            assert!(report.unmatched.is_empty(), "{:?}", report.unmatched);
            assert_eq!(report.islands.len(), 1);
            let sequence = crate::sequence::Sequence::load(&output)?;
            let clip = |name: &str| {
                sequence.tracks.iter().flat_map(|t| &t.clips).find(|c| c.path.ends_with(name)).cloned().unwrap()
            };
            let (island, part) = (clip("island.wav"), clip("island part.wav"));
            assert_eq!(island.timing.as_deref(), Some("island"));
            assert_eq!(island.island, Some(1));
            // In step with each other, after the timeline's end.
            assert!((part.start - island.start - 2.0).abs() < 0.01, "{} {}", part.start, island.start);
            assert!(island.start >= clip("main.wav").start + 12.0);
            assert_eq!(clip("main part.wav").timing.as_deref(), Some("audio"));
            // "Set sync target": a clip in step with nothing is synchronized
            // to the clip chosen, which stays where it is, as does the rest.
            let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&output)?)?;
            for track in json["tracks"]["children"].as_array_mut().unwrap() {
                for child in track["children"].as_array_mut().unwrap() {
                    if child["name"].as_str().is_some_and(|n| n.ends_with("island part.wav")) {
                        child["metadata"]["navp"]["timing"] = "unmatched".into();
                        child["metadata"]["navp"]["island"] = serde_json::Value::Null;
                    }
                }
            }
            std::fs::write(&output, serde_json::to_vec(&json)?)?;
            // Stopped: an error saying so, and the file as it was.
            let before = std::fs::read(&output)?;
            let stop =
                ExportOptions { stop: Some(std::sync::Arc::new(AtomicBool::new(true))), ..ExportOptions::default() };
            let stopped = synchronize_to_target(
                &output,
                &root.join("b/island.wav"),
                TargetBy::Sound,
                &EngineConfig::default(),
                &root,
                &stop,
                &|_| {},
            );
            assert!(stopped.is_err_and(|err| err.is::<SyncCancelled>()));
            assert_eq!(std::fs::read(&output)?, before);
            let report = synchronize_to_target(
                &output,
                &root.join("b/island.wav"),
                TargetBy::Sound,
                &EngineConfig::default(),
                &root,
                &ExportOptions::default(),
                &|_| {},
            )?;
            assert_eq!(report.matched, 1);
            let again = crate::sequence::Sequence::load(&output)?;
            let clip = |name: &str| {
                again.tracks.iter().flat_map(|t| &t.clips).find(|c| c.path.ends_with(name)).cloned().unwrap()
            };
            let (target, part) = (clip("island.wav"), clip("island part.wav"));
            assert!((target.start - island.start).abs() < 0.05, "{} {}", target.start, island.start);
            assert!((part.start - target.start - 2.0).abs() < 0.05, "{} {}", part.start, target.start);
            assert_eq!(part.island, Some(1));
            assert_eq!(clip("main part.wav").timing.as_deref(), Some("audio"));
            anyhow::Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn alignment_exports_a_sequence_from_uncached_recordings() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-sync-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let result = (|| {
            let recorder = root.join("recorder.wav");
            let sample = root.join("sample.wav");
            let silent = root.join("other.wav");
            let output = root.join("synced.otio");
            let mut rng = 1340u32;
            let len = waveform::SYNC_RATE * 12;
            let pcm: Vec<i16> = (0..len)
                .map(|i| {
                    rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                    ((rng >> 16) as i16) / if i % (3000 + i / 950) < 510 { 1 } else { 6 }
                })
                .collect();
            let start = 3 * waveform::SYNC_RATE;
            let end = 7 * waveform::SYNC_RATE;
            write_wav(&recorder, &pcm)?;
            write_wav(&sample, &pcm[start..end])?;
            write_wav(&silent, &vec![0; waveform::SYNC_RATE * 2])?;
            let seen = std::sync::Mutex::new(Vec::new());
            let report = synchronize_to_otio(
                vec![sample.clone(), silent.clone(), recorder.clone()],
                None,
                &EngineConfig::default(),
                &root,
                &output,
                &ExportOptions::default(),
                &|event| {
                    seen.lock().unwrap().push(match event {
                        SyncEvent::Written => "written".to_owned(),
                        SyncEvent::Analysing(path, done) if done >= 1.0 => format!("analysed {}", file_name(&path)),
                        SyncEvent::Analysing(..)
                        | SyncEvent::Reading(..)
                        | SyncEvent::Sound(..)
                        | SyncEvent::Placing(..)
                        | SyncEvent::Rewritten => return,
                        SyncEvent::Placed(order) => {
                            format!("placed {:?}", order.iter().map(|p| file_name(p)).collect::<Vec<_>>())
                        }
                    })
                },
            )?;
            // By camera at once, each sound analysed, then placed.
            let seen = seen.into_inner().unwrap();
            assert_eq!(seen.first().map(String::as_str), Some("written"));
            assert_eq!(seen.iter().filter(|e| e.starts_with("analysed")).count(), 3);
            assert_eq!(seen[seen.len() - 2], r#"placed ["recorder", "sample"]"#);
            assert_eq!(seen.last().map(String::as_str), Some("written"));
            assert!(report.failed.is_none());
            assert_eq!(report.reference, "recorder");
            assert_eq!(report.matched, 2);
            assert_eq!(report.unmatched, ["other"]);
            assert!(waveform::open_sync_cached(&sample, 0, &root).is_ok());
            let timeline: serde_json::Value = serde_json::from_slice(&std::fs::read(output)?)?;
            let tracks = timeline["tracks"]["children"].as_array().unwrap();
            assert_eq!(tracks.len(), 2);
            // Nothing shared: no error, the recordings stay by camera.
            let quiet = root.join("quiet.wav");
            write_wav(&quiet, &vec![0; waveform::SYNC_RATE * 3])?;
            let apart = root.join("apart.otio");
            let apart_report = synchronize_to_otio(
                vec![silent.clone(), quiet],
                None,
                &EngineConfig::default(),
                &root,
                &apart,
                &ExportOptions::default(),
                &|_| {},
            )?;
            assert!(apart_report.failed.is_some());
            let apart: serde_json::Value = serde_json::from_slice(&std::fs::read(apart)?)?;
            let clips: usize = apart["tracks"]["children"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["children"].as_array().unwrap().iter().filter(|c| c["OTIO_SCHEMA"] == "Clip.2").count())
                .sum();
            assert_eq!(clips, 2);
            assert_eq!(tracks[0]["children"][0]["name"], "recorder.wav");
            assert_eq!(tracks[1]["children"][0]["source_range"]["duration"]["value"], 75);
            assert_eq!(tracks[1]["children"][1]["name"], "sample.wav");
            let parked = &tracks[0]["children"][2];
            assert_eq!(parked["name"], "x other.wav");
            assert_eq!(parked["metadata"]["navp"]["timing"], "unmatched");
            assert_eq!(parked["metadata"]["navp"]["color"], "Pink");
            let summary = std::fs::read_to_string(report.summary.as_ref().unwrap())?;
            assert!(summary.contains("Not synchronized (x):   1"), "{summary}");
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        result
    }

    /// Synchronize real recordings: `NAVP_SYNC_FILES` names a file listing one
    /// path per line, `NAVP_SYNC_CACHE` the cache folder and `NAVP_SYNC_OUTPUT`
    /// the .otio to write. Run with `cargo test real_recordings -- --ignored --nocapture`.
    /// "Set sync target" on a real sequence: NAVP_SYNC_OUTPUT (rewritten),
    /// NAVP_SYNC_TARGET (a clip in it), NAVP_SYNC_CACHE.
    #[test]
    #[ignore]
    fn sync_to_a_target_in_a_real_sequence() -> anyhow::Result<()> {
        let started = std::time::Instant::now();
        // NAVP_SYNC_STOP_AFTER: stopped after that many seconds.
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        if let Some(after) = std::env::var("NAVP_SYNC_STOP_AFTER").ok().and_then(|s| s.parse().ok()) {
            let stop = stop.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs_f64(after));
                stop.store(true, Ordering::Relaxed);
            });
        }
        let options = ExportOptions { stop: Some(stop), ..ExportOptions::default() };
        let report = synchronize_to_target(
            Path::new(&std::env::var("NAVP_SYNC_OUTPUT")?),
            Path::new(&std::env::var("NAVP_SYNC_TARGET")?),
            if std::env::var_os("NAVP_SYNC_BY_CLOCK").is_some() { TargetBy::Clock } else { TargetBy::Sound },
            &EngineConfig::default(),
            Path::new(&std::env::var("NAVP_SYNC_CACHE")?),
            &options,
            &|_| {},
        )?;
        eprintln!(
            "{:.1} s: {} synchronized to {}, {} still not: {:?}",
            started.elapsed().as_secs_f64(),
            report.matched,
            report.reference,
            report.unmatched.len(),
            report.placed_order.iter().map(|p| file_name(p)).collect::<Vec<_>>()
        );
        Ok(())
    }

    #[test]
    #[ignore]
    fn alignment_of_real_recordings() -> anyhow::Result<()> {
        let list = std::env::var("NAVP_SYNC_FILES")?;
        let paths =
            std::fs::read_to_string(list)?.lines().filter(|l| !l.trim().is_empty()).map(PathBuf::from).collect();
        let started = std::time::Instant::now();
        if std::env::var_os("NAVP_SYNC_BY_NAMES").is_some() {
            let output = std::env::var("NAVP_SYNC_OUTPUT")?;
            let report = sequence_from_names_to_otio(
                paths,
                &EngineConfig::default(),
                Path::new(&output),
                &ExportOptions::default(),
            )?;
            eprintln!(
                "{:.1} s: {} placed by name, {} copies left out, {} events, without time {:?}, unreadable {:?}, corrected {:?}",
                started.elapsed().as_secs_f64(),
                report.matched,
                report.skipped_copies,
                report.events,
                report.unmatched,
                report.unreadable,
                report.corrected
            );
            return Ok(());
        }
        // NAVP_SYNC_CLOCK: the time-of-day camera's files (paths containing
        // it); NAVP_SYNC_LOCATIONS: "Hall=part|part;Other=part": files whose
        // path contains a part are at that location.
        let mut options = ExportOptions::default();
        if let Ok(clock) = std::env::var("NAVP_SYNC_CLOCK") {
            options.clock = paths.iter().filter(|p| p.to_string_lossy().contains(&clock)).cloned().collect();
        }
        // NAVP_SYNC_CLOCK_START: "path part=YYYY-MM-DD HH:MM:SS", a real start.
        if let Ok(spec) = std::env::var("NAVP_SYNC_CLOCK_START")
            && let Some((part, at)) = spec.split_once('=')
        {
            let path = paths.iter().find(|p| p.to_string_lossy().contains(part)).cloned();
            options.clock_start = path.zip(crate::sequence::parse_wall_clock(at));
        }
        for spec in std::env::var("NAVP_SYNC_LOCATIONS").unwrap_or_default().split(';').filter(|s| !s.is_empty()) {
            let (name, parts) = spec.split_once('=').unwrap_or((spec, ""));
            for path in &paths {
                if parts.split('|').any(|part| !part.is_empty() && path.to_string_lossy().contains(part)) {
                    options.locations.entry(path.clone()).or_default().push(name.to_owned());
                }
            }
        }
        let report = synchronize_to_otio(
            paths,
            std::env::var_os("NAVP_SYNC_REFERENCE").map(PathBuf::from),
            &EngineConfig::default(),
            Path::new(&std::env::var("NAVP_SYNC_CACHE")?),
            Path::new(&std::env::var("NAVP_SYNC_OUTPUT")?),
            &options,
            &|_| {},
        )?;
        eprintln!(
            "{:.1} s: {} matched to {}, {} by recording time, edited {:?}, islands {:?}, unmatched {:?}, largest drift {:?}",
            started.elapsed().as_secs_f64(),
            report.matched,
            report.reference,
            report.timestamp_aligned,
            report.edited,
            report.islands,
            report.unmatched,
            report.largest_drift
        );
        Ok(())
    }
}
