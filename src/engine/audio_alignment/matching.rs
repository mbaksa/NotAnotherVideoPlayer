//! Match recordings using the timing of changes in several frequency bands.
use crate::engine::waveform::{self, SYNC_RATE};
use rustfft::{FftPlanner, num_complex::Complex32};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const WINDOW: usize = 256;
const HOP: usize = SYNC_RATE / 100;
const BANDS: usize = 7;
const BAND_EDGES: [usize; BANDS + 1] = [2, 4, 8, 16, 32, 56, 88, 129];
const MIN_OVERLAP: usize = 150;

#[derive(Clone, Copy, Default)]
struct Moments {
    sum: [f64; BANDS],
    squares: f64,
}

pub(super) struct Features {
    frames: Vec<[f32; BANDS]>,
    prefix: Vec<Moments>,
    pub samples: u64,
}

impl Features {
    pub(super) fn usable(&self) -> bool {
        self.frames.len() >= MIN_OVERLAP && self.prefix.last().is_some_and(|m| m.squares >= 1.0)
    }
}

pub(super) fn features(path: &Path, stream: usize, directory: &Path) -> anyhow::Result<Features> {
    let (file, samples) = waveform::open_sync_cached(path, stream, directory)?;
    extract(BufReader::new(file), samples)
}

fn extract(mut reader: impl Read, samples: u64) -> anyhow::Result<Features> {
    let len = usize::try_from(samples)?.div_ceil(HOP);
    let mut frames = Vec::new();
    frames.try_reserve_exact(len)?;
    let fft = FftPlanner::new().plan_fft_forward(WINDOW);
    let window: [f32; WINDOW] =
        std::array::from_fn(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos());
    let mut pcm = [0; WINDOW * 2];
    let mut spectrum = [Complex32::default(); WINDOW];
    let mut scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
    let mut remaining = samples;
    let mut previous = [0.0; BANDS];
    for i in 0..len {
        let incoming = if i == 0 { WINDOW } else { HOP };
        let bytes = incoming.min(remaining as usize) * 2;
        let tail = &mut pcm[(WINDOW - incoming) * 2..];
        reader.read_exact(&mut tail[..bytes])?;
        tail[bytes..].fill(0);
        remaining -= (bytes / 2) as u64;
        for (k, pair) in pcm.as_chunks::<2>().0.iter().enumerate() {
            spectrum[k] = Complex32::new(f32::from(i16::from_le_bytes(*pair)) * window[k] / 32768.0, 0.0);
        }
        fft.process_with_scratch(&mut spectrum, &mut scratch);
        let mut flux = [0.0; BANDS];
        for (band, bins) in BAND_EDGES.windows(2).enumerate() {
            let energy = spectrum[bins[0]..bins[1]].iter().map(Complex32::norm_sqr).sum::<f32>();
            let level = energy.ln_1p();
            // Avoid making every file's first frame an artificial transient.
            if i > 0 {
                flux[band] = (level - previous[band]).max(0.0);
            }
            previous[band] = level;
        }
        frames.push(flux);
        pcm.copy_within(HOP * 2.., 0);
    }
    let mut sums = [0.0f64; BANDS];
    let mut totals = [0.0f64; BANDS];
    for frame in &frames {
        for (b, &value) in frame.iter().enumerate() {
            sums[b] += f64::from(value);
            totals[b] += f64::from(value).powi(2);
        }
    }
    // Scale bands independently to reduce the effect of different microphones.
    let gains: [f32; BANDS] = std::array::from_fn(|b| {
        let n = len.max(1) as f64;
        let stddev = (totals[b] / n - (sums[b] / n).powi(2)).max(0.0).sqrt();
        (1.0 / stddev.max(0.02)) as f32
    });
    let mut prefix = Vec::new();
    prefix.try_reserve_exact(len + 1)?;
    let mut moment = Moments::default();
    prefix.push(moment);
    for frame in &mut frames {
        for (b, value) in frame.iter_mut().enumerate() {
            *value = (*value * gains[b]).min(12.0);
            moment.sum[b] += f64::from(*value);
            moment.squares += f64::from(*value).powi(2);
        }
        prefix.push(moment);
    }
    Ok(Features { frames, prefix, samples })
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Match {
    /// Position of the second file's time zero in the first file's coordinates.
    pub offset: i64,
    pub confidence: f32,
}

fn centered(f: &Features, start: usize, len: usize) -> ([f64; BANDS], f64) {
    let (lo, hi) = (&f.prefix[start], &f.prefix[start + len]);
    let sum = std::array::from_fn(|k| hi.sum[k] - lo.sum[k]);
    let energy = hi.squares - lo.squares - sum.iter().map(|x| x * x).sum::<f64>() / len as f64;
    (sum, energy)
}

/// Test a narrow range using three separate portions of the common audio.
/// A local match can survive EQ changes, material added to the mix and drift
/// that washed out the peak over an entire take.
pub(super) fn align_near(a: &Features, b: &Features, estimate: i64, radius: usize) -> Option<Match> {
    let middle = ((estimate as f64) / HOP as f64).round() as i64;
    let a_len = a.frames.len() as i64;
    let b_len = b.frames.len() as i64;
    let from = (middle - radius as i64).max(-(b_len - MIN_OVERLAP as i64));
    let to = (middle + radius as i64).min(a_len - MIN_OVERLAP as i64);
    if from > to {
        return None;
    }
    // Use fixed B windows across all candidates, so score differences are
    // explained by alignment and not by sampling different parts of B.
    let lo = (-from).max(0);
    let hi = b_len.min(a_len - to);
    let len = ((hi - lo) / 3).min(600);
    if len < 65 {
        return None;
    }
    let starts = [lo, lo + (hi - lo - len) / 2, hi - len];
    let windows = starts.map(|offset| (offset as usize, centered(b, offset as usize, len as usize)));
    let score = |lag| {
        let mut scores = windows.map(|(b_start, (b_sum, b_energy))| {
            let a_start = (b_start as i64 + lag) as usize;
            let (a_sum, a_energy) = centered(a, a_start, len as usize);
            if a_energy < 1.0 || b_energy < 1.0 {
                return 0.0;
            }
            let dot = a.frames[a_start..a_start + len as usize]
                .iter()
                .zip(&b.frames[b_start..b_start + len as usize])
                .map(|(x, y)| x.iter().zip(y).map(|(&x, &y)| x * y).sum::<f32>())
                .sum::<f32>();
            let dc = a_sum.iter().zip(b_sum).map(|(x, y)| x * y).sum::<f64>() / len as f64;
            ((f64::from(dot) - dc) / (a_energy * b_energy).sqrt()) as f32
        });
        scores.sort_by(f32::total_cmp);
        scores[1]
    };
    let scores: Vec<_> = (from..=to).map(|lag| (lag, score(lag))).collect();
    let &(lag, confidence) = scores.iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
    let second = scores.iter().filter(|(k, _)| k.abs_diff(lag) > 12).map(|x| x.1).fold(0.0f32, f32::max);
    (confidence >= 0.23 && confidence >= second * 1.1).then_some(Match { offset: lag * HOP as i64, confidence })
}

pub(super) fn align(a: &Features, b: &Features) -> Option<Match> {
    let (a_len, b_len) = (a.frames.len(), b.frames.len());
    let shorter = a_len.min(b_len);
    if shorter < MIN_OVERLAP || a.prefix.last()?.squares < 1.0 || b.prefix.last()?.squares < 1.0 {
        return None;
    }
    let size = a_len.checked_add(b_len)?.checked_next_power_of_two()?;
    let mut planner = FftPlanner::new();
    let forward = planner.plan_fft_forward(size);
    let inverse = planner.plan_fft_inverse(size);
    let mut scratch =
        vec![Complex32::default(); forward.get_inplace_scratch_len().max(inverse.get_inplace_scratch_len())];
    let mut a_fft = vec![Complex32::default(); size];
    let mut b_fft = vec![Complex32::default(); size];
    let mut cross = vec![Complex32::default(); size];
    for band in 0..BANDS {
        a_fft.fill(Complex32::default());
        b_fft.fill(Complex32::default());
        for (dst, frame) in a_fft.iter_mut().zip(&a.frames) {
            dst.re = frame[band];
        }
        for (dst, frame) in b_fft.iter_mut().zip(&b.frames) {
            dst.re = frame[band];
        }
        forward.process_with_scratch(&mut a_fft, &mut scratch);
        forward.process_with_scratch(&mut b_fft, &mut scratch);
        for ((sum, x), y) in cross.iter_mut().zip(&a_fft).zip(&b_fft) {
            *sum += x * y.conj();
        }
    }
    inverse.process_with_scratch(&mut cross, &mut scratch);
    let min_overlap = (shorter / 6).clamp(MIN_OVERLAP, 1000);
    let lags = -(b_len as i64 - min_overlap as i64)..=(a_len as i64 - min_overlap as i64);
    let rate = size as f64;
    let score = |lag: i64| {
        let a_start = lag.max(0i64) as usize;
        let b_start = (-lag).max(0) as usize;
        let overlap = (a_len - a_start).min(b_len - b_start);
        let (a_sum, a_energy) = centered(a, a_start, overlap);
        let (b_sum, b_energy) = centered(b, b_start, overlap);
        if a_energy < 1.0 || b_energy < 1.0 {
            return (0.0, 0.0);
        }
        let delta = a_sum.iter().zip(b_sum).map(|(x, y)| x * y).sum::<f64>() / overlap as f64;
        let dot = f64::from(cross[lag.rem_euclid(size as i64) as usize].re) / rate;
        let correlation = ((dot - delta) / (a_energy * b_energy).sqrt()).clamp(-1.0, 1.0) as f32;
        (correlation * (overlap as f32 / shorter as f32).sqrt(), correlation)
    };
    let (lag, rank, correlation) = lags
        .clone()
        .map(|lag| {
            let (rank, correlation) = score(lag);
            (lag, rank, correlation)
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    if correlation < 0.19 || rank < 0.12 {
        return None;
    }
    let alternative = lags.filter(|other| other.abs_diff(lag) > 20).map(|other| score(other).0).fold(0.0f32, f32::max);
    if rank < alternative * 1.12 {
        return None;
    }
    let offset = lag * HOP as i64;
    if correlation < 0.27 {
        return align_near(a, b, offset, 15);
    }
    Some(Match { offset, confidence: correlation })
}

/// Where `b` sits in `a` and how its clock runs, from sample-accurate
/// comparisons spread along the shared audio.
#[derive(Clone, Copy, Debug)]
pub(super) struct Timing {
    /// Position of `b`'s time zero in `a` that is right at the middle of `b`, in samples.
    pub offset: i64,
    /// How much faster `a`'s clock runs than `b`'s, in parts per million.
    pub drift_ppm: f64,
    /// Points that agreed with the fit.
    pub points: usize,
}

const SEGMENT: usize = 2 * SYNC_RATE;
/// How far from the coarse offset a segment may lie: ±125 ms, which also
/// covers 30 ppm of drift across both halves of a two-hour recording.
const SEARCH: usize = 1000;
/// Drift beyond this is not a clock: a cut, a speed change, or a false match.
const MAX_DRIFT: f64 = 300e-6;
const MIN_DRIFT_SPAN: f64 = 300.0 * SYNC_RATE as f64;

fn read_samples(file: &mut std::fs::File, base: u64, len: u64, start: i64, count: usize) -> anyhow::Result<Vec<f32>> {
    let mut out = vec![0.0; count];
    let from = start.max(0) as u64;
    let to = (start + count as i64).clamp(0, len as i64) as u64;
    if from < to {
        file.seek(SeekFrom::Start(base + 2 * from))?;
        let mut bytes = vec![0; 2 * (to - from) as usize];
        file.read_exact(&mut bytes)?;
        let skip = (from as i64 - start) as usize;
        for (dst, pair) in out[skip..].iter_mut().zip(bytes.as_chunks::<2>().0) {
            *dst = f32::from(i16::from_le_bytes(*pair));
        }
    }
    Ok(out)
}

/// GCC-PHAT of a `b` segment against the stretch of `a` around it. Returns
/// the lag and how far the peak stands above the rest of the correlation.
fn compare(a: &[f32], b: &[f32], fft: &Fft) -> (i64, f32) {
    let size = fft.size;
    let load = |x: &[f32], at: usize| {
        let mut out = vec![Complex32::default(); size];
        let mut previous = 0.0;
        for (i, &v) in x.iter().enumerate() {
            out[at + i].re = v - 0.95 * previous;
            previous = v;
        }
        out
    };
    let mut x = load(a, 0);
    let mut y = load(b, SEARCH);
    fft.forward.process(&mut x);
    fft.forward.process(&mut y);
    for (p, q) in x.iter_mut().zip(&y) {
        let cross = *p * q.conj();
        *p = cross / (cross.norm().powf(0.8) + 1e-9);
    }
    fft.inverse.process(&mut x);
    let value = |lag: i64| x[lag.rem_euclid(size as i64) as usize].re.abs();
    let range = -(SEARCH as i64)..=SEARCH as i64;
    let lag = range.clone().max_by(|&p, &q| value(p).total_cmp(&value(q))).unwrap_or(0);
    let rms = (range.clone().map(|l| value(l).powi(2)).sum::<f32>() / (2 * SEARCH + 1) as f32).sqrt();
    (lag, value(lag) / rms.max(1e-12))
}

struct Fft {
    size: usize,
    forward: std::sync::Arc<dyn rustfft::Fft<f32>>,
    inverse: std::sync::Arc<dyn rustfft::Fft<f32>>,
}

/// Compare short segments along the overlap near `coarse`, then fit offset
/// and drift to the segments that agree. `None` when no segment is clear.
pub(super) fn measure(
    a: (&Path, usize),
    b: (&Path, usize),
    directory: &Path,
    coarse: i64,
) -> anyhow::Result<Option<Timing>> {
    let (mut a_file, a_len) = waveform::open_sync_cached(a.0, a.1, directory)?;
    let (mut b_file, b_len) = waveform::open_sync_cached(b.0, b.1, directory)?;
    let (a_base, b_base) = (a_file.stream_position()?, b_file.stream_position()?);
    let margin = SEARCH as i64;
    // b positions whose compared stretch of a lies inside a.
    let first = (margin - coarse).max(0);
    let last = (a_len as i64 - margin - SEGMENT as i64 - coarse).min(b_len as i64 - SEGMENT as i64);
    if last < first {
        return Ok(None);
    }
    let span = (last - first) as usize;
    let step = (span / 8).clamp(SEGMENT, 30 * SYNC_RATE);
    let mut planner = FftPlanner::new();
    let size = (2 * (SEGMENT + 2 * SEARCH)).next_power_of_two();
    let fft = Fft { size, forward: planner.plan_fft_forward(size), inverse: planner.plan_fft_inverse(size) };
    let mut points = Vec::new();
    let mut at = first;
    loop {
        let x = read_samples(&mut a_file, a_base, a_len, at + coarse - margin, SEGMENT + 2 * SEARCH)?;
        let y = read_samples(&mut b_file, b_base, b_len, at, SEGMENT)?;
        let (lag, clarity) = compare(&x, &y, &fft);
        if clarity >= 6.0 && lag.unsigned_abs() < SEARCH as u64 {
            points.push(((at + SEGMENT as i64 / 2) as f64, (coarse + lag) as f64));
        }
        if at == last {
            break;
        }
        at = (at + step as i64).min(last);
    }
    Ok(fit(&points, b_len as f64 / 2.0))
}

/// Robust straight line through `(b position, offset)` points, evaluated at `centre`.
fn fit(points: &[(f64, f64)], centre: f64) -> Option<Timing> {
    let median = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    if points.is_empty() {
        return None;
    }
    let constant = |kept: &[(f64, f64)]| Timing {
        offset: median(kept.iter().map(|p| p.1).collect()).round() as i64,
        drift_ppm: 0.0,
        points: kept.len(),
    };
    let spread =
        points.iter().map(|p| p.0).fold(f64::MIN, f64::max) - points.iter().map(|p| p.0).fold(f64::MAX, f64::min);
    let mut kept = points.to_vec();
    // Over a few minutes, a clock's drift is smaller than the scatter that
    // a moving camera and the room add to each point.
    if kept.len() < 5 || spread < MIN_DRIFT_SPAN {
        let middle = median(kept.iter().map(|p| p.1).collect());
        kept.retain(|p| (p.1 - middle).abs() <= 16.0);
        return Some(constant(&kept));
    }
    let line = |kept: &[(f64, f64)]| {
        let n = kept.len() as f64;
        let mx = kept.iter().map(|p| p.0).sum::<f64>() / n;
        let my = kept.iter().map(|p| p.1).sum::<f64>() / n;
        let sxx = kept.iter().map(|p| (p.0 - mx).powi(2)).sum::<f64>();
        let sxy = kept.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>();
        let slope = if sxx > 0.0 { sxy / sxx } else { 0.0 };
        (slope, my - slope * mx)
    };
    // Start from the median offset so that echoes and stray matches do not pull the first fit.
    let middle = median(kept.iter().map(|p| p.1).collect());
    let mut slope = 0.0;
    let mut intercept = middle;
    for _ in 0..4 {
        let residuals: Vec<f64> = kept.iter().map(|p| (p.1 - intercept - slope * p.0).abs()).collect();
        let limit = (3.0 * 1.4826 * median(residuals.clone())).max(16.0);
        let next: Vec<_> = kept.iter().zip(&residuals).filter(|(_, r)| **r <= limit).map(|(p, _)| *p).collect();
        if next.len() < 5 {
            break;
        }
        kept = next;
        (slope, intercept) = line(&kept);
    }
    if slope.abs() > MAX_DRIFT || kept.len() < 5 {
        let middle = median(kept.iter().map(|p| p.1).collect());
        let mut kept = points.to_vec();
        kept.retain(|p| (p.1 - middle).abs() <= 16.0);
        return Some(constant(&kept));
    }
    Some(Timing { offset: (intercept + slope * centre).round() as i64, drift_ppm: slope * 1e6, points: kept.len() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_fit_measures_drift_and_ignores_echoes() {
        let rate = SYNC_RATE as f64;
        // 20 ppm over ten minutes, with two points on an echo 37 ms late.
        let points: Vec<_> = (0..20)
            .map(|i| {
                let t = i as f64 * 30.0 * rate;
                let echo = if i == 5 || i == 12 { 296.0 } else { 0.0 };
                (t, 1000.0 + 20e-6 * t + echo)
            })
            .collect();
        let timing = fit(&points, 300.0 * rate).unwrap();
        assert!((timing.drift_ppm - 20.0).abs() < 0.5, "{timing:?}");
        assert!((timing.offset - (1000.0 + 20e-6 * 300.0 * rate) as i64).abs() <= 1, "{timing:?}");
        assert_eq!(timing.points, 18);
        // A short clip is placed by the median, without a drift.
        let short = fit(&points[..6], 60.0 * rate).unwrap();
        assert_eq!(short.drift_ppm, 0.0);
    }

    #[test]
    fn alignment_finds_a_shorter_recording_at_either_sign_and_rejects_silence() {
        let mut seed = 12345u32;
        let pcm: Vec<i16> = (0..SYNC_RATE * 12)
            .map(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let pulse = if i % (3400 + i / 600) < 510 { 1 } else { 6 };
                ((seed >> 16) as i16) / pulse
            })
            .collect();
        let prepare = |samples: &[i16]| {
            let data: Vec<u8> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
            extract(data.as_slice(), samples.len() as u64).unwrap()
        };
        let offset = 3 * SYNC_RATE + 6 * HOP;
        let filtered: Vec<i16> = pcm[offset..offset + 5 * SYNC_RATE]
            .windows(2)
            .map(|x| (i32::from(x[0]) + i32::from(x[1])) as f32 / 5.0)
            .map(|x| x as i16)
            .collect();
        let a = prepare(&pcm);
        let b = prepare(&filtered);
        assert!(align(&a, &b).unwrap().offset.abs_diff(offset as i64) <= HOP as u64);
        assert!(align(&b, &a).unwrap().offset.abs_diff(-(offset as i64)) <= HOP as u64);
        assert!(align(&a, &prepare(&vec![0; SYNC_RATE * 5])).is_none());
    }
}
