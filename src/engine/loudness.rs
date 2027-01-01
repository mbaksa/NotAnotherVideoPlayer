//! How loud a file's sound is (ITU-R BS.1770-4 / EBU R128 integrated
//! loudness, in LUFS, and its true peak), so files can be played at a
//! common loudness: measured once, kept in a cache beside the waveforms,
//! and turned into a gain by [`gain_db`].

use super::av::{self, Frame, ff};
use super::filters::Graph;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// How loud a file plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum Leveling {
    /// At the loudness chosen in Preferences (`EngineConfig::loudness_target`).
    #[default]
    Normalized,
    /// As it was recorded.
    AsRecorded,
    /// This much louder (dB; negative: quieter) than recorded.
    Gain { db: f32 },
}

/// A file's measured sound.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Loudness {
    /// Integrated loudness, LUFS (−70 and below: silence).
    pub lufs: f32,
    /// True peak (BS.1770 annex 2: the samples 4× oversampled), dBTP.
    pub peak_db: f32,
}

/// How far a file's peaks may be pressed by the limiter (dB) to bring it to
/// the common loudness: past that, a quiet file stays a little quieter
/// rather than sound squashed.
pub const MOST_LIMITING: f32 = 12.0;

/// The gain (dB) that brings `l` to `target` LUFS, within ±24 dB; the
/// peaks it lifts over the limiter's ceiling (−1 dBTP) are pressed by it,
/// at most [`MOST_LIMITING`]. Silence: none.
pub fn gain_db(l: Loudness, target: f32) -> f32 {
    if l.lufs <= -70.0 {
        return 0.0;
    }
    (target - l.lufs).min(-1.0 - l.peak_db + MOST_LIMITING).clamp(-24.0, 24.0)
}

/// BS.1770's true peak: each channel 4× oversampled (a windowed-sinc
/// interpolator, 12 taps a phase), the highest of the samples and the
/// points between them.
#[derive(Clone)]
struct TruePeak {
    history: [[f32; TAPS]; 2],
    at: usize,
    peak: f32,
}

const TAPS: usize = 12;
const PHASES: usize = 4;

/// The interpolator's coefficients per phase (each phase sums to 1).
fn phases() -> &'static [[f32; TAPS]; PHASES] {
    static P: std::sync::OnceLock<[[f32; TAPS]; PHASES]> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let n = TAPS * PHASES;
        let mut out = [[0f32; TAPS]; PHASES];
        for (p, phase) in out.iter_mut().enumerate() {
            for (k, c) in phase.iter_mut().enumerate() {
                let i = k * PHASES + p;
                // Centred between taps; in input samples.
                let t = (i as f64 - (n as f64 - 1.0) / 2.0) / PHASES as f64;
                let sinc =
                    if t.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * t).sin() / (std::f64::consts::PI * t) };
                // Blackman–Harris window.
                let x = std::f64::consts::TAU * i as f64 / (n as f64 - 1.0);
                let w = 0.35875 - 0.48829 * x.cos() + 0.14128 * (2.0 * x).cos() - 0.01168 * (3.0 * x).cos();
                *c = (sinc * w) as f32;
            }
            let sum: f32 = phase.iter().sum();
            for c in phase.iter_mut() {
                *c /= sum;
            }
        }
        out
    })
}

impl TruePeak {
    fn new() -> Self {
        Self { history: [[0.0; TAPS]; 2], at: 0, peak: 0.0 }
    }

    fn push(&mut self, frame: [f32; 2]) {
        let taps = phases();
        self.at = (self.at + 1) % TAPS;
        for (c, &s) in frame.iter().enumerate() {
            self.peak = self.peak.max(s.abs());
            let h = &mut self.history[c];
            h[self.at] = s;
            for phase in taps {
                let mut y = 0f32;
                for (k, coeff) in phase.iter().enumerate() {
                    y += coeff * h[(self.at + TAPS - k) % TAPS];
                }
                self.peak = self.peak.max(y.abs());
            }
        }
    }
}

/// The rate and layout the meter takes (K-weighting's coefficients are
/// for 48 kHz): every sound is converted to it first.
pub const RATE: i32 = 48_000;
const BLOCK: usize = RATE as usize / 10;

/// BS.1770 meter over interleaved stereo 48 kHz samples.
pub struct Meter {
    filters: [[Biquad; 2]; 2],
    /// Mean square of each 100 ms stretch (both channels summed).
    stretches: Vec<f64>,
    sum: f64,
    count: usize,
    peak: TruePeak,
}

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

impl Default for Meter {
    fn default() -> Self {
        Self::new()
    }
}

impl Meter {
    pub fn new() -> Self {
        // BS.1770's K-weighting at 48 kHz: a high shelf, then a high pass.
        let shelf = Biquad {
            b: [1.535_124_859_586_97, -2.691_696_189_406_38, 1.198_392_810_852_85],
            a: [-1.690_659_293_182_41, 0.732_480_774_215_85],
            z: [0.0; 2],
        };
        let high_pass = Biquad { b: [1.0, -2.0, 1.0], a: [-1.990_047_454_833_98, 0.990_072_250_366_21], z: [0.0; 2] };
        Self { filters: [[shelf, high_pass]; 2], stretches: Vec::new(), sum: 0.0, count: 0, peak: TruePeak::new() }
    }

    /// Adds interleaved stereo samples.
    pub fn push(&mut self, samples: &[f32]) {
        for frame in samples.as_chunks::<2>().0 {
            let mut energy = 0.0;
            self.peak.push(*frame);
            for (c, &s) in frame.iter().enumerate() {
                let [f1, f2] = &mut self.filters[c];
                let y = f2.run(f1.run(f64::from(s)));
                energy += y * y;
            }
            self.sum += energy;
            self.count += 1;
            if self.count == BLOCK {
                self.stretches.push(self.sum / BLOCK as f64);
                self.sum = 0.0;
                self.count = 0;
            }
        }
    }

    /// The loudness of everything pushed (gated blocks of 400 ms every 100 ms).
    pub fn finish(&self) -> Loudness {
        let blocks: Vec<f64> = self.stretches.windows(4).map(|w| w.iter().sum::<f64>() / 4.0).collect();
        let lufs = |e: f64| -0.691 + 10.0 * e.max(1e-20).log10();
        let mean = |v: &[f64]| if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 };
        let audible: Vec<f64> = blocks.iter().copied().filter(|&e| lufs(e) > -70.0).collect();
        let relative = lufs(mean(&audible)) - 10.0;
        let gated: Vec<f64> = audible.into_iter().filter(|&e| lufs(e) > relative).collect();
        let integrated = if gated.is_empty() { -70.0 } else { lufs(mean(&gated)).max(-70.0) };
        let peak = self.peak.peak;
        let peak_db = if peak > 0.0 { 20.0 * peak.log10() } else { -120.0 };
        Loudness { lufs: integrated as f32, peak_db }
    }
}

/// Turns decoded audio frames of any format into the meter's and measures them.
pub struct Measure {
    graph: Option<((i32, i32, String), Graph)>,
    out: Frame,
    meter: Meter,
}

impl Default for Measure {
    fn default() -> Self {
        Self::new()
    }
}

impl Measure {
    pub fn new() -> Self {
        Self { graph: None, out: Frame::new(), meter: Meter::new() }
    }

    /// Measures `frame` (its pts is not needed).
    pub fn add(&mut self, frame: &Frame) -> anyhow::Result<()> {
        let raw = frame.raw();
        let rate = raw.sample_rate;
        anyhow::ensure!(rate > 0, "invalid audio sample rate");
        let layout = super::audio::layout_string(&raw.ch_layout);
        let key = (rate, frame.format(), layout.clone());
        if self.graph.as_ref().is_none_or(|(k, _)| k != &key) {
            self.end_graph();
            let args = format!(
                "time_base=1/{rate}:sample_rate={rate}:sample_fmt={}:channel_layout={layout}",
                av::sample_fmt_name(frame.format())
            );
            let chain = format!("aformat=sample_fmts=flt:sample_rates={RATE}:channel_layouts=stereo");
            self.graph = Some((key, Graph::new("abuffer", &args, "abuffersink", &chain, 1)?));
        }
        let mut input = frame.clone_ref().ok_or_else(|| anyhow::anyhow!("frame copy"))?;
        unsafe { (*input.0).pts = av::NOPTS };
        if let Some((_, g)) = &mut self.graph {
            g.push(&mut input)?;
        }
        self.drain();
        Ok(())
    }

    fn end_graph(&mut self) {
        if let Some((_, g)) = &mut self.graph {
            g.push_eof();
        }
        self.drain();
        self.graph = None;
    }

    fn drain(&mut self) {
        let Some((_, g)) = &mut self.graph else { return };
        while g.pull(&mut self.out) {
            let raw = self.out.raw();
            let n = raw.nb_samples.max(0) as usize * 2;
            if raw.format == ff::AVSampleFormat::AV_SAMPLE_FMT_FLT as i32
                && raw.ch_layout.nb_channels == 2
                && !raw.data[0].is_null()
                && n <= raw.linesize[0].max(0) as usize / 4
            {
                self.meter.push(unsafe { std::slice::from_raw_parts(raw.data[0].cast::<f32>(), n) });
            }
            self.out.unref();
        }
    }

    pub fn finish(mut self) -> Loudness {
        self.end_graph();
        self.meter.finish()
    }
}

/// Where `path`'s stream `stream` measurement is kept: the file's path,
/// size and time in the name, so a changed file is measured again.
fn cache_file(path: &Path, stream: usize, cache_dir: &Path) -> Option<PathBuf> {
    let meta = std::fs::metadata(path).ok()?;
    let len = super::take::stamp_len(path, meta.len());
    let stamp = format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{stream}",
        path.display(),
        len,
        meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos())
    );
    let hash = stamp.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    Some(cache_dir.join("loudness").join(format!("v2-{hash:016x}.json")))
}

/// The measurement kept for `path`'s stream, if any.
pub fn cached(path: &Path, stream: usize, cache_dir: &Path) -> Option<Loudness> {
    let bytes = std::fs::read(cache_file(path, stream, cache_dir)?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Keeps a measurement (written aside, then moved in place).
pub fn keep(path: &Path, stream: usize, cache_dir: &Path, l: Loudness) {
    let Some(file) = cache_file(path, stream, cache_dir) else { return };
    let Some(dir) = file.parent() else { return };
    let tmp = file.with_extension(format!("tmp{}", std::process::id()));
    let written = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&tmp, serde_json::to_vec(&l).unwrap_or_default()))
        .and_then(|()| std::fs::rename(&tmp, &file));
    if let Err(e) = written {
        log::debug!("loudness cache: {e}");
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Measures `path`'s audio stream `stream` (decoding all of it), and keeps
/// the result.
pub fn measure(path: &Path, stream: usize, cache_dir: &Path, stop: &AtomicBool) -> anyhow::Result<Loudness> {
    let source = super::MediaSource::File(path.to_owned());
    let ic = super::demux::open_input(&source, &super::EngineConfig::default(), None)?;
    anyhow::ensure!(stream < ic.nb_streams(), "no audio stream {stream}");
    let st = ic.stream(stream);
    unsafe {
        anyhow::ensure!((*(*st).codecpar).codec_type == ff::AVMediaType::AVMEDIA_TYPE_AUDIO, "not an audio stream");
        for i in 0..ic.nb_streams() {
            if i != stream {
                (*ic.stream(i)).discard = ff::AVDiscard::AVDISCARD_ALL;
            }
        }
    }
    let codec = super::decoder::open_codec(st, 1, None, None)?;
    let mut measure = Measure::new();
    let mut frame = Frame::new();
    let mut packet = av::Packet::new();
    let mut draining = false;
    loop {
        anyhow::ensure!(!stop.load(Ordering::Relaxed), "loudness measurement stopped");
        let r = unsafe { ff::avcodec_receive_frame(codec.ctx.0, frame.0) };
        if r >= 0 {
            measure.add(&frame)?;
            frame.unref();
            continue;
        }
        if r == ff::AVERROR_EOF {
            break;
        }
        anyhow::ensure!(r == av::EAGAIN && !draining, "loudness decode: {}", av::err_str(r));
        loop {
            packet.unref();
            let r = unsafe { ff::av_read_frame(ic.0, packet.0) };
            if r == ff::AVERROR_EOF {
                unsafe { ff::avcodec_send_packet(codec.ctx.0, std::ptr::null()) };
                draining = true;
                break;
            }
            av::check(r, "loudness read")?;
            if packet.stream_index() == stream as i32 {
                // A damaged packet is left out, not the whole measurement.
                unsafe { ff::avcodec_send_packet(codec.ctx.0, packet.0) };
                break;
            }
        }
    }
    let l = measure.finish();
    keep(path, stream, cache_dir, l);
    Ok(l)
}

/// Measurements asked for and not done yet (each once a run).
static ASKED: parking_lot::Mutex<Option<std::collections::HashSet<(PathBuf, usize)>>> = parking_lot::Mutex::new(None);

/// The measurement of `path`'s stream, or none while it is measured in the
/// background (sessions then read their settings again when it is done).
pub fn known_or_measure(path: &Path, stream: usize, cache_dir: &Path) -> Option<Loudness> {
    if let Some(l) = cached(path, stream, cache_dir) {
        return Some(l);
    }
    if !ASKED.lock().get_or_insert_with(Default::default).insert((path.to_owned(), stream)) {
        return None;
    }
    let (path, cache_dir) = (path.to_owned(), cache_dir.to_owned());
    let _ = std::thread::Builder::new().name("loudness".into()).spawn(move || {
        let started = std::time::Instant::now();
        match measure(&path, stream, &cache_dir, &AtomicBool::new(false)) {
            Ok(l) => {
                log::debug!(
                    "loudness of {}: {:.1} LUFS, true peak {:.1} dBTP ({:.0} ms)",
                    path.display(),
                    l.lufs,
                    l.peak_db,
                    started.elapsed().as_secs_f64() * 1000.0
                );
                super::media_settings::changed();
            }
            Err(e) => log::debug!("loudness of {}: {e:#}", path.display()),
        }
    });
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// EBU Tech 3341's case 1: a stereo 1 kHz sine at −23 dBFS reads −23 LUFS.
    #[test]
    fn ebu_tech_3341_case_1() {
        let mut m = Meter::new();
        // 1 kHz at −23 dBFS peak in each of two channels; Tech 3341 expects −23 LUFS ± 0.1.
        let amp = 10f32.powf(-23.0 / 20.0);
        let samples: Vec<f32> = (0..RATE as usize * 20)
            .flat_map(|i| {
                let s = amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / RATE as f32).sin();
                [s, s]
            })
            .collect();
        m.push(&samples);
        let l = m.finish();
        assert!((l.lufs + 23.0).abs() < 0.1, "{l:?}");
        assert!((l.peak_db + 23.0).abs() < 0.05, "{l:?}");
    }

    #[test]
    fn quiet_stretches_are_gated_out() {
        // Tech 3341 case 3: 10 s at −36, 60 s at −23, 10 s at −36: −23 LUFS.
        let tone = |db: f32, secs: usize| -> Vec<f32> {
            let amp = 10f32.powf(db / 20.0);
            (0..RATE as usize * secs)
                .flat_map(|i| {
                    let s = amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / RATE as f32).sin();
                    [s, s]
                })
                .collect()
        };
        let mut m = Meter::new();
        m.push(&tone(-36.0, 10));
        m.push(&tone(-23.0, 60));
        m.push(&tone(-36.0, 10));
        assert!((m.finish().lufs + 23.0).abs() < 0.1);
        let silent = Meter::new().finish();
        assert_eq!(gain_db(silent, -14.0), 0.0);
    }

    #[test]
    fn the_gain_reaches_the_target_unless_the_limiter_would_press_too_hard() {
        // Quiet with a loud peak: the limiter takes the peak, the file reaches the target.
        assert!((gain_db(Loudness { lufs: -24.9, peak_db: 0.0 }, -14.0) - 10.9).abs() < 1e-4);
        assert_eq!(gain_db(Loudness { lufs: -20.0, peak_db: -20.0 }, -14.0), 6.0);
        assert_eq!(gain_db(Loudness { lufs: -8.0, peak_db: 0.0 }, -14.0), -6.0);
        // Would need more than MOST_LIMITING dB pressed: it stops there.
        assert_eq!(gain_db(Loudness { lufs: -40.0, peak_db: -2.0 }, -14.0), 13.0);
    }

    #[test]
    fn the_true_peak_is_found_between_the_samples() {
        // A quarter of the rate, 45° off: every sample at ±0.707 (−3 dB),
        // the wave itself reaching 1.0 (0 dBTP) between them.
        let mut m = Meter::new();
        let samples: Vec<f32> = (0..48_000)
            .flat_map(|i| {
                let s = (std::f64::consts::FRAC_PI_2 * i as f64 + std::f64::consts::FRAC_PI_4).sin() as f32;
                [s, s]
            })
            .collect();
        m.push(&samples);
        let l = m.finish();
        assert!(l.peak_db > -0.3 && l.peak_db < 0.2, "{l:?}");
    }
}
