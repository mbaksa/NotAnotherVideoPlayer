//! What the audio output plays, kept for a moment for a picture of it (the
//! music visualizer): the last samples written to the device, mixed to
//! mono, before the volume (so a muted song still moves it), with when they
//! are heard. Filled only while someone looks (`enabled`), and never waited
//! for by the audio callback (a sample block it can't take is skipped).

use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Samples kept: about a sixth of a second at 48 kHz, more than one
/// analysis needs.
const KEPT: usize = 8192;

#[derive(Default)]
pub struct Scope {
    pub enabled: AtomicBool,
    ring: Mutex<Ring>,
}

#[derive(Default)]
struct Ring {
    samples: Vec<f32>,
    /// The first two channels (the first twice for mono), for the level meter.
    left: Vec<f32>,
    right: Vec<f32>,
    /// Where the next sample goes.
    at: usize,
    /// Samples written in all (to tell how far it has filled).
    total: u64,
    rate: f64,
    /// When the last block was written (`sync::now`), when its last sample
    /// is heard then (seconds after), and how many samples it had.
    written: f64,
    heard_after: f64,
}

impl Scope {
    /// From the audio callback: `out` (interleaved, `channels` a frame) is
    /// what goes to the device now, `latency` until its first frame is heard.
    pub fn push(&self, out: &[f32], channels: usize, rate: f64, latency: f64, now: f64) {
        if !self.enabled.load(Ordering::Relaxed) || channels == 0 {
            return;
        }
        let Some(mut ring) = self.ring.try_lock() else { return };
        if ring.samples.len() != KEPT || ring.rate != rate {
            *ring = Ring {
                samples: vec![0.0; KEPT],
                left: vec![0.0; KEPT],
                right: vec![0.0; KEPT],
                rate,
                ..Ring::default()
            };
        }
        let frames = out.len() / channels;
        for frame in out.chunks_exact(channels) {
            let mono = frame.iter().sum::<f32>() / channels as f32;
            let at = ring.at;
            ring.samples[at] = mono;
            ring.left[at] = frame[0];
            ring.right[at] = frame[if channels > 1 { 1 } else { 0 }];
            ring.at = (at + 1) % KEPT;
        }
        ring.total += frames as u64;
        ring.written = now;
        ring.heard_after = latency + frames as f64 / rate;
    }

    /// The `n` samples heard last at time `now` (oldest first), and their
    /// rate. `None` before there are that many.
    pub fn heard(&self, n: usize, now: f64) -> Option<(Vec<f32>, f64)> {
        let ring = self.ring.lock();
        if ring.rate <= 0. || n == 0 || n > KEPT || ring.total < n as u64 {
            return None;
        }
        // The newest sample is heard `heard_after` after it was written: the
        // one heard now is that much older, less the time since.
        let behind = ((ring.heard_after - (now - ring.written)).max(0.) * ring.rate) as usize;
        let behind = behind.min(KEPT - n);
        let end = (ring.at + KEPT - behind) % KEPT;
        let start = (end + KEPT - n) % KEPT;
        let samples = (0..n).map(|i| ring.samples[(start + i) % KEPT]).collect();
        Some((samples, ring.rate))
    }

    /// The first two channels' last `n` samples heard at time `now` (left,
    /// right), and the rate.
    pub fn heard_stereo(&self, n: usize, now: f64) -> Option<(Vec<[f32; 2]>, f64)> {
        let ring = self.ring.lock();
        if ring.rate <= 0. || n == 0 || n > KEPT || ring.left.len() != KEPT || ring.total < n as u64 {
            return None;
        }
        let behind = ((ring.heard_after - (now - ring.written)).max(0.) * ring.rate) as usize;
        let behind = behind.min(KEPT - n);
        let end = (ring.at + KEPT - behind) % KEPT;
        let start = (end + KEPT - n) % KEPT;
        Some(((0..n).map(|i| [ring.left[(start + i) % KEPT], ring.right[(start + i) % KEPT]]).collect(), ring.rate))
    }

    /// The loudest sample (absolute) of each of the first two channels over
    /// the last `seconds` heard at time `now`.
    pub fn peaks(&self, seconds: f64, now: f64) -> Option<[f32; 2]> {
        let ring = self.ring.lock();
        if ring.rate <= 0. || ring.left.len() != KEPT {
            return None;
        }
        let n = ((seconds * ring.rate) as usize).clamp(1, KEPT / 2);
        if ring.total < n as u64 {
            return None;
        }
        let behind = ((ring.heard_after - (now - ring.written)).max(0.) * ring.rate) as usize;
        let behind = behind.min(KEPT - n);
        let end = (ring.at + KEPT - behind) % KEPT;
        let start = (end + KEPT - n) % KEPT;
        let mut peak = [0f32; 2];
        for i in 0..n {
            let at = (start + i) % KEPT;
            peak[0] = peak[0].max(ring.left[at].abs());
            peak[1] = peak[1].max(ring.right[at].abs());
        }
        Some(peak)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_heard_lags_what_was_written_by_the_latency() {
        let scope = Scope::default();
        scope.enabled.store(true, Ordering::Relaxed);
        // Stereo frames counting up: 0, 1, 2…, written in one block at time
        // 10, its first heard 0.01 s later, at 1000 Hz.
        let out: Vec<f32> = (0..200).flat_map(|i| [i as f32, i as f32]).collect();
        scope.push(&out, 2, 1000., 0.01, 10.);
        // Heard last at 10.01 + 0.2 (the block's length) → the newest, 199.
        let (s, rate) = scope.heard(4, 10.21).unwrap();
        assert_eq!((s, rate), (vec![196., 197., 198., 199.], 1000.));
        // At 10.11, 100 ms earlier in the sound: up to 99.
        assert_eq!(scope.heard(2, 10.11).unwrap().0, vec![98., 99.]);
        // Off: nothing more is taken.
        scope.enabled.store(false, Ordering::Relaxed);
        scope.push(&[5., 5.], 2, 1000., 0., 11.);
        assert_eq!(scope.heard(1, 10.21).unwrap().0, vec![199.]);
    }
}
