//! Match recordings by pairs of spectral peaks ("landmarks") and a vote on
//! the time offset that the shared pairs agree on.
//!
//! The peaks of a spectrogram survive what separates a mixing desk from a
//! camera microphone at a live event: EQ, room reverb, crowd noise and level.
//! Only the pairs both recordings contain vote, so noise adds no false peak,
//! and a partial overlap is found as easily as a full one.
use crate::engine::waveform;
use rustfft::{FftPlanner, num_complex::Complex32};
use std::collections::VecDeque;
use std::io::{BufReader, Read};
use std::path::Path;

/// 16 ms frames.
pub(super) const HOP: usize = 128;
const WINDOW: usize = 512;
/// 0–3.1 kHz: where the voices and instruments of a performance carry.
const BINS: usize = 200;
/// Below 125 Hz, rumble and handling noise dominate camera microphones.
const LOW_BIN: usize = 8;
const FREQ_RADIUS: usize = 10;
const TIME_RADIUS: usize = 15;
/// A peak must stand this far (natural log of magnitude) above the median of its frame.
const THRESHOLD: f32 = 1.5;
const FAN_OUT: usize = 39;
const MAX_DT: u32 = 96;
const MAX_DF: i32 = 60;
/// Votes within ±0.5 s of the winner belong to the same match.
const EXCLUSION: usize = 30;
const MIN_VOTES: u32 = 12;

pub(super) struct Landmarks {
    /// `hash << 32 | frame`, sorted.
    entries: Vec<u64>,
    pub frames: usize,
}

pub(super) fn landmarks(path: &Path, stream: usize, directory: &Path) -> anyhow::Result<Landmarks> {
    let (file, samples) = waveform::open_sync_cached(path, stream, directory)?;
    extract(BufReader::with_capacity(1 << 16, file), samples)
}

struct Row {
    level: [f32; BINS],
    freq_max: [f32; BINS],
    candidates: Vec<u8>,
}

pub(super) fn extract(mut reader: impl Read, samples: u64) -> anyhow::Result<Landmarks> {
    let samples = usize::try_from(samples)?;
    let frames = if samples < WINDOW { 0 } else { (samples - WINDOW) / HOP + 1 };
    let fft = FftPlanner::new().plan_fft_forward(WINDOW);
    let window: [f32; WINDOW] =
        std::array::from_fn(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (WINDOW - 1) as f32).cos());
    let mut pcm = [0u8; WINDOW * 2];
    let mut spectrum = [Complex32::default(); WINDOW];
    let mut scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
    let mut rows: VecDeque<Row> = VecDeque::with_capacity(2 * TIME_RADIUS + 2);
    let mut peaks = Peaks::default();
    let mut sorted = [0.0f32; BINS];
    for t in 0..frames {
        if t == 0 {
            reader.read_exact(&mut pcm)?;
        } else {
            pcm.copy_within(HOP * 2.., 0);
            reader.read_exact(&mut pcm[(WINDOW - HOP) * 2..])?;
        }
        for (k, pair) in pcm.as_chunks::<2>().0.iter().enumerate() {
            spectrum[k] = Complex32::new(f32::from(i16::from_le_bytes(*pair)) * window[k] / 32768.0, 0.0);
        }
        fft.process_with_scratch(&mut spectrum, &mut scratch);
        let level: [f32; BINS] = std::array::from_fn(|k| (spectrum[k].norm() + 1e-6).ln());
        let freq_max: [f32; BINS] = std::array::from_fn(|k| {
            level[k.saturating_sub(FREQ_RADIUS)..(k + FREQ_RADIUS + 1).min(BINS)]
                .iter()
                .copied()
                .fold(f32::MIN, f32::max)
        });
        sorted.copy_from_slice(&level);
        let (_, median, _) = sorted.select_nth_unstable_by(BINS / 2, f32::total_cmp);
        let floor = *median + THRESHOLD;
        let candidates =
            (LOW_BIN..BINS).filter(|&k| level[k] == freq_max[k] && level[k] > floor).map(|k| k as u8).collect();
        rows.push_back(Row { level, freq_max, candidates });
        if rows.len() > 2 * TIME_RADIUS + 1 {
            rows.pop_front();
        }
        // The row TIME_RADIUS frames back now has its whole neighbourhood.
        if t >= TIME_RADIUS {
            let centre = rows.len() - 1 - TIME_RADIUS;
            confirm(&rows, centre, (t - TIME_RADIUS) as u32, &mut peaks);
        }
    }
    let first_unconfirmed = frames.saturating_sub(TIME_RADIUS);
    for frame in first_unconfirmed..frames {
        let centre = rows.len() - (frames - frame);
        confirm(&rows, centre, frame as u32, &mut peaks);
    }
    let mut entries = peaks.entries;
    entries.sort_unstable();
    Ok(Landmarks { entries, frames })
}

fn confirm(rows: &VecDeque<Row>, centre: usize, frame: u32, peaks: &mut Peaks) {
    let lo = centre.saturating_sub(TIME_RADIUS);
    let hi = (centre + TIME_RADIUS + 1).min(rows.len());
    let row = &rows[centre];
    for &bin in &row.candidates {
        let k = usize::from(bin);
        let value = row.level[k];
        if (lo..hi).all(|r| rows[r].freq_max[k] <= value) {
            peaks.add(frame, bin);
        }
    }
}

#[derive(Default)]
struct Peaks {
    recent: VecDeque<(u32, u8)>,
    entries: Vec<u64>,
}

impl Peaks {
    /// Pair each peak with the ones that follow it closely in time and frequency.
    fn add(&mut self, frame: u32, bin: u8) {
        for &(anchor, anchor_bin) in &self.recent {
            let dt = frame - anchor;
            let df = i32::from(bin) - i32::from(anchor_bin);
            if dt > 0 && dt <= MAX_DT && df.abs() <= MAX_DF {
                let hash = u32::from(anchor_bin) << 20 | ((df + 128) as u32) << 8 | dt;
                self.entries.push(u64::from(hash) << 32 | u64::from(anchor));
            }
        }
        if self.recent.len() == FAN_OUT {
            self.recent.pop_front();
        }
        self.recent.push_back((frame, bin));
    }
}

/// Visit every pair of entries in `a` and `b` that share a hash, as `(a frame, b frame)`.
fn shared(a: &Landmarks, b: &Landmarks, mut visit: impl FnMut(i64, i64)) {
    let (mut i, mut j) = (0, 0);
    let hash = |entry: u64| entry >> 32;
    while i < a.entries.len() && j < b.entries.len() {
        let (x, y) = (hash(a.entries[i]), hash(b.entries[j]));
        if x < y {
            i += a.entries[i..].partition_point(|&e| hash(e) < y);
        } else if y < x {
            j += b.entries[j..].partition_point(|&e| hash(e) < x);
        } else {
            let a_end = i + a.entries[i..].partition_point(|&e| hash(e) == x);
            let b_end = j + b.entries[j..].partition_point(|&e| hash(e) == x);
            for &ea in &a.entries[i..a_end] {
                for &eb in &b.entries[j..b_end] {
                    visit(i64::from(ea as u32), i64::from(eb as u32));
                }
            }
            (i, j) = (a_end, b_end);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Found {
    /// Position of the second recording's time zero in the first one, in samples.
    pub offset: i64,
    pub votes: u32,
    pub runner_up: u32,
    /// The second recording holds material from elsewhere too (a cut in a
    /// mix), and only the larger part agrees with `offset`.
    pub edited: bool,
}

impl Found {
    pub(super) fn confidence(&self) -> f32 {
        let clear = 1.0 - self.runner_up as f32 / self.votes.max(1) as f32;
        if self.edited { 0.5 * clear } else { clear }
    }
}

#[derive(Debug)]
pub(super) enum Outcome {
    Found(Found),
    /// Two different offsets are supported by the same parts of the
    /// recording (repeated music). Guessing would put the clip in the wrong place.
    Ambiguous,
    /// Too little shared material to say anything.
    Weak,
}

/// Find the offset of `b` in `a`. `window` limits the search to offsets
/// (in samples) near an estimate, which also lowers the evidence needed.
pub(super) fn align(a: &Landmarks, b: &Landmarks, window: Option<(i64, i64)>) -> Outcome {
    let full = (-(b.frames as i64), a.frames as i64);
    let (lo, hi) = window.map_or(full, |(lo, hi)| {
        ((lo.div_euclid(HOP as i64)).max(full.0), (hi.div_euclid(HOP as i64) + 1).min(full.1))
    });
    if lo >= hi || a.entries.is_empty() || b.entries.is_empty() {
        return Outcome::Weak;
    }
    let mut counts = vec![0u32; (hi - lo + 1) as usize];
    shared(a, b, |ta, tb| {
        let offset = ta - tb;
        if (lo..=hi).contains(&offset) {
            counts[(offset - lo) as usize] += 1;
        }
    });
    let smoothed: Vec<u32> =
        (0..counts.len()).map(|k| counts[k.saturating_sub(1)..(k + 2).min(counts.len())].iter().sum::<u32>()).collect();
    let Some((best, &votes)) = smoothed.iter().enumerate().max_by_key(|&(k, &v)| (v, std::cmp::Reverse(k))) else {
        return Outcome::Weak;
    };
    let (second, runner_up) = smoothed
        .iter()
        .enumerate()
        .filter(|(k, _)| k.abs_diff(best) > EXCLUSION)
        .max_by_key(|&(k, &v)| (v, std::cmp::Reverse(k)))
        .map_or((usize::MAX, 0), |(k, &v)| (k, v));
    let min_votes = if window.is_some() { MIN_VOTES * 2 / 3 } else { MIN_VOTES };
    if votes < min_votes {
        return Outcome::Weak;
    }
    // The bin with most raw votes inside the smoothed peak.
    let exact = (best.saturating_sub(1)..(best + 2).min(counts.len())).max_by_key(|&k| counts[k]).unwrap_or(best);
    let mut found = Found { offset: (exact as i64 + lo) * HOP as i64, votes, runner_up, edited: false };
    let clear = votes >= 3 * runner_up.max(4);
    // A strong second offset is a cut in the recording when its votes come
    // from a different stretch of it; otherwise the music repeats.
    if second != usize::MAX && runner_up >= (2 * min_votes).max(votes / 10) {
        let support = |centre: usize| {
            let mut frames = Vec::new();
            shared(a, b, |ta, tb| {
                let k = ta - tb - lo;
                if k >= 0 && (k as usize).abs_diff(centre) <= 1 {
                    frames.push(tb);
                }
            });
            frames.sort_unstable();
            let at = |q: usize| frames.get(q * frames.len().saturating_sub(1) / 10).copied().unwrap_or(0);
            (at(1), at(9))
        };
        let (a0, a1) = support(best);
        let (b0, b1) = support(second);
        let shared_span = (a1.min(b1) - a0.max(b0)).max(0);
        let shorter = (a1 - a0).min(b1 - b0).max(1);
        if shared_span * 5 < shorter {
            found.edited = true;
            return Outcome::Found(found);
        }
    }
    if clear {
        return Outcome::Found(found);
    }
    Outcome::Ambiguous
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::waveform::SYNC_RATE;

    fn noise(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (*seed >> 8) as f32 / (1 << 24) as f32 - 0.5
    }

    /// A melody of tones with harmonics, like singing, over a noise floor.
    fn performance(seconds: usize, seed: u32) -> Vec<i16> {
        let mut seed = seed;
        let mut phase = [0.0f32; 3];
        let notes: Vec<f32> = (0..seconds * 4).map(|_| 180.0 + 500.0 * (noise(&mut seed) + 0.5)).collect();
        (0..seconds * SYNC_RATE)
            .map(|i| {
                let note = notes[i * 4 / SYNC_RATE];
                let mut x = 0.0;
                for (h, p) in phase.iter_mut().enumerate() {
                    *p += std::f32::consts::TAU * note * (h + 1) as f32 / SYNC_RATE as f32;
                    x += p.sin() / (h + 1) as f32;
                }
                (6000.0 * x) as i16
            })
            .collect()
    }

    fn landmarks_of(samples: &[i16]) -> Landmarks {
        let data: Vec<u8> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
        extract(data.as_slice(), samples.len() as u64).unwrap()
    }

    /// The camera hears the room: a different balance, an echo and crowd noise.
    fn room(samples: &[i16], seed: u32) -> Vec<i16> {
        let mut seed = seed;
        let echo = SYNC_RATE / 25;
        (0..samples.len())
            .map(|i| {
                let dry = f32::from(samples[i]);
                let late = if i >= echo { f32::from(samples[i - echo]) } else { 0.0 };
                let prev = if i > 0 { f32::from(samples[i - 1]) } else { 0.0 };
                (0.3 * (dry + prev) + 0.25 * late + 5000.0 * noise(&mut seed)) as i16
            })
            .collect()
    }

    #[test]
    fn landmarks_find_a_noisy_room_recording_and_reject_another_performance() {
        let desk = performance(90, 7);
        let offset = 23 * SYNC_RATE + 3 * HOP;
        let camera = room(&desk[offset..offset + 40 * SYNC_RATE], 99);
        let a = landmarks_of(&desk);
        let b = landmarks_of(&camera);
        // Frame-accurate is enough here: `matching::measure` refines to the sample.
        let close = |found: i64, expected: i64| found.abs_diff(expected) <= 3 * HOP as u64;
        let Outcome::Found(found) = align(&a, &b, None) else { panic!("no match") };
        assert!(close(found.offset, offset as i64), "{found:?}");
        assert!(!found.edited);
        let Outcome::Found(back) = align(&b, &a, None) else { panic!("no match") };
        assert!(close(back.offset, -(offset as i64)), "{back:?}");
        let near = align(&a, &b, Some((offset as i64 - 2 * SYNC_RATE as i64, offset as i64 + 2 * SYNC_RATE as i64)));
        assert!(matches!(near, Outcome::Found(f) if close(f.offset, offset as i64)));
        let other = landmarks_of(&room(&performance(40, 1234), 5));
        assert!(!matches!(align(&a, &other, None), Outcome::Found(_)));
    }

    #[test]
    fn landmarks_mark_a_mix_cut_from_two_places() {
        let desk = performance(120, 11);
        let mut mix = desk[70 * SYNC_RATE..95 * SYNC_RATE].to_vec();
        mix.extend_from_slice(&desk[10 * SYNC_RATE..45 * SYNC_RATE]);
        let Outcome::Found(found) = align(&landmarks_of(&desk), &landmarks_of(&mix), None) else { panic!("no match") };
        assert!(found.edited);
        // Either part may win; the offset must be that part's.
        let parts = [70 * SYNC_RATE as i64, (10 - 25) * SYNC_RATE as i64];
        assert!(parts.iter().any(|part| part.abs_diff(found.offset) <= 3 * HOP as u64), "{found:?}");
    }
}
