//! Finding applause in a camera's sound, for an audience track under the
//! mixing desk's sound (the cameras, out in the room, hear the audience the
//! desk hardly does).
//!
//! No model: applause is loud, broadband, noise-like sound (a flat
//! spectrum) lasting seconds; where the desk's sound is there too, the
//! part of the camera's sound the desk explains (music through the PA) is
//! taken out first. Measured on a live concert (2.5 h, a camera and the
//! desk's song mixes): the spans found come every few minutes, 5–20 s
//! each, at the ends of the songs.
//!
//! Works on the 8 kHz mono copies the synchronization makes
//! (`waveform::open_sync_cached`), made first where missing.

use super::waveform::{self, SYNC_RATE};
use super::{EngineConfig, MediaSource};
use rustfft::{FftPlanner, num_complex::Complex32};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// A recording's part on the timeline.
#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    /// Where it starts on the timeline (seconds).
    pub start: f64,
    pub duration: f64,
    /// Where in the file that part starts (seconds).
    pub source_start: f64,
    /// One channel of the file's sound alone; none: the sound it plays.
    pub channel: Option<crate::sequence::AudioChannel>,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// The shortest applause kept (seconds).
    pub min_length: f64,
    /// Applause this close together is one.
    pub join: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self { min_length: 3.0, join: 3.0 }
    }
}

const HOP: usize = SYNC_RATE / 10;
const WINDOW: usize = 1024;
/// 300 Hz – 3.8 kHz: where applause and music both have energy.
const LO: usize = 300 * WINDOW / SYNC_RATE + 1;
const HI: usize = 3800 * WINDOW / SYNC_RATE;
const PER_SECOND: usize = SYNC_RATE / HOP;

/// One file's 8 kHz copy, open.
struct Pcm {
    file: std::fs::File,
    first: u64,
    samples: u64,
}

impl Pcm {
    fn open(
        path: &Path,
        channel: Option<crate::sequence::AudioChannel>,
        cfg: &EngineConfig,
        directory: &Path,
        stop: &AtomicBool,
    ) -> anyhow::Result<Self> {
        let (stream, channel) = match channel {
            Some(c) => (c.stream, Some(c.channel)),
            None => (
                super::probe::probe_playlist(&MediaSource::File(path.to_path_buf()), cfg)
                    .and_then(|r| r.audio_stream)
                    .ok_or_else(|| anyhow::anyhow!("No sound in {}", path.display()))?,
                None,
            ),
        };
        if waveform::open_sync_cached_channel(path, stream, channel, directory).is_err() {
            waveform::load_or_generate_channel(
                path,
                cfg,
                (stream, channel),
                directory,
                false,
                true,
                stop,
                &waveform::Progress::default(),
                &|| !stop.load(Ordering::Relaxed),
            )?;
        }
        let (mut file, samples) = waveform::open_sync_cached_channel(path, stream, channel, directory)?;
        let first = file.stream_position()?;
        Ok(Self { file, first, samples })
    }

    /// Adds samples `from..` of the file into `out` (zeros past its end).
    fn add(&mut self, from: i64, out: &mut [f32]) -> anyhow::Result<()> {
        let skip = (-from).max(0) as usize;
        let from = from.max(0) as u64;
        if skip >= out.len() || from >= self.samples {
            return Ok(());
        }
        let n = ((self.samples - from) as usize).min(out.len() - skip);
        let mut bytes = vec![0u8; n * 2];
        self.file.seek(SeekFrom::Start(self.first + from * 2))?;
        self.file.read_exact(&mut bytes)?;
        for (o, pair) in out[skip..skip + n].iter_mut().zip(bytes.as_chunks::<2>().0) {
            *o += f32::from(i16::from_le_bytes(*pair)) / 32768.0;
        }
        Ok(())
    }
}

/// Plays `sources` (one camera's, or the desk's) along the timeline.
struct Track {
    parts: Vec<(Source, Pcm)>,
}

impl Track {
    fn open(sources: &[Source], cfg: &EngineConfig, directory: &Path, stop: &AtomicBool) -> anyhow::Result<Self> {
        let mut parts = Vec::new();
        for s in sources {
            anyhow::ensure!(!stop.load(Ordering::Relaxed), "cancelled");
            match Pcm::open(&s.path, s.channel, cfg, directory, stop) {
                Ok(pcm) => parts.push((s.clone(), pcm)),
                Err(err) => log::warn!("applause: {} left out: {err:#}", s.path.display()),
            }
        }
        Ok(Self { parts })
    }

    /// Timeline samples from `at` (in samples) into `out`; whether all of
    /// them are covered by a recording.
    fn fill(&mut self, at: i64, out: &mut [f32]) -> anyhow::Result<bool> {
        out.fill(0.0);
        let end = at + out.len() as i64;
        let mut covered = 0i64;
        for (s, pcm) in &mut self.parts {
            let a = (s.start * SYNC_RATE as f64).round() as i64;
            let b = a + (s.duration * SYNC_RATE as f64).round() as i64;
            let (lo, hi) = (a.max(at), b.min(end));
            if hi <= lo {
                continue;
            }
            covered += hi - lo;
            let file_at = (s.source_start * SYNC_RATE as f64).round() as i64 + (lo - a);
            pcm.add(file_at, &mut out[(lo - at) as usize..(hi - at) as usize])?;
        }
        Ok(covered >= out.len() as i64)
    }
}

/// Per frame (a tenth of a second): the camera's band power, flatness and
/// the share of it the desk doesn't explain.
struct Frames {
    level: Vec<f32>,
    flat: Vec<f32>,
    unexplained: Vec<f32>,
    covered: Vec<bool>,
}

/// The spans of applause in `camera`'s sound, in timeline seconds; `desk`:
/// the mixing desk's recordings (may be none). `progress` goes to 100.
pub fn find(
    camera: &[Source],
    desk: &[Source],
    options: Options,
    cfg: &EngineConfig,
    directory: &Path,
    stop: &AtomicBool,
    progress: &AtomicU8,
) -> anyhow::Result<Vec<(f64, f64)>> {
    let t0 = camera.iter().map(|s| s.start).fold(f64::MAX, f64::min);
    let t1 = camera.iter().map(|s| s.start + s.duration).fold(f64::MIN, f64::max);
    anyhow::ensure!(t1 > t0, "The camera has no sound");
    let mut cam = Track::open(camera, cfg, directory, stop)?;
    progress.store(20, Ordering::Relaxed);
    let mut desk = Track::open(desk, cfg, directory, stop)?;
    progress.store(40, Ordering::Relaxed);
    let n = ((t1 - t0) * PER_SECOND as f64) as usize;
    let origin = (t0 * SYNC_RATE as f64).round() as i64;
    // First the desk's level against the camera's in the music (where both
    // are loud), then what of the camera's sound that leaves unexplained.
    let mut ratios = Vec::new();
    analyse(&mut cam, &mut desk, origin, n, stop, |_, c, d, _| {
        if let Some(d) = d {
            let (cp, dp) = (mean(c), mean(d));
            if cp > 1e-6 && dp > 1e-6 {
                let mut r: Vec<f32> = c.iter().zip(d).map(|(c, d)| (c + 1e-10) / (d + 1e-10)).collect();
                r.sort_by(f32::total_cmp);
                ratios.push((cp, dp, r[r.len() / 2]));
            }
        }
    })?;
    progress.store(70, Ordering::Relaxed);
    let gain = loud_median(&ratios);
    let mut frames =
        Frames { level: vec![-120.0; n], flat: vec![0.0; n], unexplained: vec![1.0; n], covered: vec![false; n] };
    analyse(&mut cam, &mut desk, origin, n, stop, |i, c, d, covered| {
        let p = mean(c) + 1e-10;
        frames.covered[i] = covered;
        frames.level[i] = 10.0 * p.log10();
        let log_mean = c.iter().map(|v| (v + 1e-10).ln()).sum::<f32>() / c.len() as f32;
        frames.flat[i] = log_mean.exp() / p;
        if let (Some(d), Some(g)) = (d, gain) {
            let left: f32 = c.iter().zip(d).map(|(c, d)| (c - 2.0 * g * d).max(0.0)).sum();
            frames.unexplained[i] = left / (p * c.len() as f32);
        }
    })?;
    progress.store(95, Ordering::Relaxed);
    Ok(detect(&frames, options).into_iter().map(|(a, b)| (t0 + a, t0 + b)).collect())
}

fn mean(v: &[f32]) -> f32 {
    v.iter().sum::<f32>() / v.len() as f32
}

/// The desk-to-camera gain in the loud music: the median of the per-frame
/// ratios where both are within 30–40 dB of their loudest.
fn loud_median(ratios: &[(f32, f32, f32)]) -> Option<f32> {
    let cmax = ratios.iter().map(|r| r.0).fold(0.0, f32::max);
    let dmax = ratios.iter().map(|r| r.1).fold(0.0, f32::max);
    let mut loud: Vec<f32> = ratios.iter().filter(|r| r.0 > cmax * 1e-4 && r.1 > dmax * 1e-3).map(|r| r.2).collect();
    if loud.len() < 50 {
        return None;
    }
    loud.sort_by(f32::total_cmp);
    Some(loud[loud.len() / 2])
}

/// Band power spectra of both, frame by frame, a minute at a time.
fn analyse(
    cam: &mut Track,
    desk: &mut Track,
    origin: i64,
    n: usize,
    stop: &AtomicBool,
    mut f: impl FnMut(usize, &[f32], Option<&[f32]>, bool),
) -> anyhow::Result<()> {
    let fft = FftPlanner::new().plan_fft_forward(WINDOW);
    let window: Vec<f32> =
        (0..WINDOW).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (WINDOW - 1) as f32).cos()).collect();
    let mut scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
    let mut spectrum = vec![Complex32::default(); WINDOW];
    let band = |buf: &[f32], spectrum: &mut [Complex32], scratch: &mut [Complex32]| -> Vec<f32> {
        for (k, s) in spectrum.iter_mut().enumerate() {
            *s = Complex32::new(buf[k] * window[k], 0.0);
        }
        fft.process_with_scratch(spectrum, scratch);
        spectrum[LO..HI].iter().map(|c| c.norm_sqr()).collect()
    };
    const CHUNK: usize = 600;
    let mut c = vec![0f32; CHUNK * HOP + WINDOW];
    let mut d = vec![0f32; CHUNK * HOP + WINDOW];
    let mut start = 0;
    while start < n {
        anyhow::ensure!(!stop.load(Ordering::Relaxed), "cancelled");
        let count = CHUNK.min(n - start);
        let at = origin + (start * HOP) as i64;
        let len = count * HOP + WINDOW;
        cam.fill(at, &mut c[..len])?;
        let has_desk = !desk.parts.is_empty();
        if has_desk {
            desk.fill(at, &mut d[..len])?;
        }
        for i in 0..count {
            let frame = &c[i * HOP..i * HOP + WINDOW];
            // Covered: the camera recorded the whole window.
            let covered = cam.covered(at + (i * HOP) as i64, WINDOW);
            let cs = band(frame, &mut spectrum, &mut scratch);
            let dframe = &d[i * HOP..i * HOP + WINDOW];
            let ds = (has_desk && dframe.iter().any(|v| *v != 0.0)).then(|| band(dframe, &mut spectrum, &mut scratch));
            f(start + i, &cs, ds.as_deref(), covered);
        }
        start += count;
    }
    Ok(())
}

impl Track {
    fn covered(&self, at: i64, len: usize) -> bool {
        let end = at + len as i64;
        self.parts.iter().any(|(s, _)| {
            let a = (s.start * SYNC_RATE as f64).round() as i64;
            let b = a + (s.duration * SYNC_RATE as f64).round() as i64;
            a <= at && b >= end
        })
    }
}

/// Seconds that sound like applause, joined into spans (relative to the
/// first frame).
fn detect(frames: &Frames, options: Options) -> Vec<(f64, f64)> {
    let seconds = frames.level.len() / PER_SECOND;
    let median = |v: &[f32]| {
        let mut v = v.to_vec();
        v.sort_by(f32::total_cmp);
        v[v.len() / 2]
    };
    let mut level = Vec::with_capacity(seconds);
    let mut flat = Vec::with_capacity(seconds);
    let mut unexplained = Vec::with_capacity(seconds);
    let mut on = Vec::with_capacity(seconds);
    for s in 0..seconds {
        let r = s * PER_SECOND..(s + 1) * PER_SECOND;
        level.push(frames.level[r.clone()].iter().sum::<f32>() / PER_SECOND as f32);
        flat.push(median(&frames.flat[r.clone()]));
        unexplained.push(median(&frames.unexplained[r.clone()]));
        on.push(frames.covered[r].iter().all(|c| *c));
    }
    let heard: Vec<f32> = level.iter().zip(&on).filter(|(_, on)| **on).map(|(l, _)| *l).collect();
    if heard.is_empty() {
        return Vec::new();
    }
    let typical = median(&heard);
    // How flat counts as applause, from how flat the recording usually is:
    // a concert camera's music is fuller (applause there 0.3 and more); a
    // conference hall's camera mostly hears speech (0.03), its applause
    // 0.11–0.17 (BFS, PXW-X200).
    let usual: Vec<f32> = flat.iter().zip(&on).filter(|(_, on)| **on).map(|(f, _)| *f).collect();
    let flat_enough = (3.5 * median(&usual)).clamp(0.08, 0.22);
    let hit: Vec<bool> = (0..seconds)
        .map(|s| on[s] && flat[s] > flat_enough && level[s] > typical - 8.0 && unexplained[s] > 0.5)
        .collect();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut open = None;
    for (s, h) in hit.iter().chain([&false]).enumerate() {
        match (open, h) {
            (None, true) => open = Some(s),
            (Some(a), false) => {
                match spans.last_mut() {
                    Some(last) if (a - last.1) as f64 <= options.join => last.1 = s,
                    _ => spans.push((a, s)),
                }
                open = None;
            }
            _ => {}
        }
    }
    spans.into_iter().filter(|(a, b)| (b - a) as f64 >= options.min_length).map(|(a, b)| (a as f64, b as f64)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Applause in a real sequence's track, from one channel: A_OTIO,
    /// A_TRACK (its name), A_ROOM and A_DESK ("stream:channel"; no A_DESK:
    /// alone) or A_DESK_TRACK (another track's name), A_CACHE (a copy of the cache: missing sound is made there).
    #[test]
    #[ignore]
    fn applause_in_a_real_channel() {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let seq = crate::sequence::Sequence::load(Path::new(&var("A_OTIO").unwrap())).unwrap();
        let name = var("A_TRACK").unwrap();
        let channel = |v: Option<String>| {
            v.map(|v| {
                let (s, c) = v.split_once(':').unwrap();
                crate::sequence::AudioChannel { stream: s.parse().unwrap(), channel: c.parse().unwrap() }
            })
        };
        let track = seq.tracks.iter().position(|t| t.name == name && !t.video).unwrap();
        let sources = |track: usize, channel| -> Vec<Source> {
            seq.tracks[track]
                .clips
                .iter()
                .map(|c| Source {
                    path: c.path.clone(),
                    start: c.start,
                    duration: c.duration,
                    source_start: c.source_start,
                    channel,
                })
                .collect()
        };
        let room = sources(track, channel(var("A_ROOM")));
        let mut desk = channel(var("A_DESK")).map(|c| sources(track, Some(c))).unwrap_or_default();
        // Or another track's whole sound (a desk recording).
        if let Some(name) = var("A_DESK_TRACK") {
            desk = sources(seq.tracks.iter().position(|t| t.name == name && !t.video).unwrap(), None);
        }
        let directory = PathBuf::from(var("A_CACHE").unwrap());
        let (stop, progress) = (AtomicBool::new(false), AtomicU8::new(0));
        let spans =
            find(&room, &desk, Options::default(), &EngineConfig::default(), &directory, &stop, &progress).unwrap();
        let clock = |t: f64| {
            let t = t as i64;
            format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
        };
        eprintln!("{} spans", spans.len());
        for (a, b) in spans {
            eprintln!("{} – {} ({:.0} s)", clock(a), clock(b), b - a);
        }
    }

    #[test]
    fn applause_needs_flat_loud_unexplained_seconds() {
        let n = 60 * PER_SECOND;
        let mut frames =
            Frames { level: vec![0.0; n], flat: vec![0.05; n], unexplained: vec![0.2; n], covered: vec![true; n] };
        // 10..18 s: applause; 30..32 s: too short; 40..50 s: flat but the desk explains it.
        for i in 10 * PER_SECOND..18 * PER_SECOND {
            frames.flat[i] = 0.35;
            frames.unexplained[i] = 0.9;
        }
        for i in 30 * PER_SECOND..32 * PER_SECOND {
            frames.flat[i] = 0.35;
            frames.unexplained[i] = 0.9;
        }
        frames.flat[40 * PER_SECOND..50 * PER_SECOND].fill(0.35);
        assert_eq!(detect(&frames, Options::default()), vec![(10.0, 18.0)]);
    }
}
