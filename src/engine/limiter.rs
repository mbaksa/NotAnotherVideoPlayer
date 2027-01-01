//! A look-ahead peak limiter for normalized sound: a quiet file raised to
//! the common loudness may have a few peaks (a knock, a clap) that would go
//! over full scale; those are pulled down to the ceiling, the rest passes
//! as it is. The gain is worked out over the next few milliseconds (the
//! sound is delayed by as much), held, eased in linearly and let go slowly,
//! the same for every channel, so nothing clips or clicks.

/// How far ahead it looks (and so how long the sound is delayed).
pub const LOOKAHEAD_SECS: f64 = 0.005;
/// How fast the gain comes back after a peak.
const RELEASE_SECS: f64 = 0.1;
/// The ceiling: 1 dB below full scale.
pub const CEILING: f32 = 0.891_250_9;

pub struct Limiter {
    channels: usize,
    /// Look-ahead in frames.
    len: usize,
    /// The delayed sound, `len` frames, as a ring.
    delay: Vec<f32>,
    /// Each frame's gain needed (≤ 1) over the last `len` frames, as a ring.
    needed: Vec<f32>,
    /// Sliding minimum of `needed`: (frame number, value), increasing values.
    minima: std::collections::VecDeque<(u64, f32)>,
    /// The held minima over the last `len` frames, as a ring, and their sum.
    held: Vec<f32>,
    held_sum: f64,
    frame: u64,
    gain: f32,
    release: f32,
    /// The lowest gain since [`Limiter::take_deepest`].
    deepest: f32,
}

impl Limiter {
    pub fn new(channels: usize, rate: f64) -> Self {
        let channels = channels.max(1);
        let len = ((rate * LOOKAHEAD_SECS).round() as usize).max(1);
        let release = 1.0 - (-1.0 / (RATE_FLOOR.max(rate) * RELEASE_SECS)).exp() as f32;
        Self { release, ..Self::with_len(channels, len) }
    }

    /// How far it pressed at most since it was last asked (dB, ≥ 0).
    pub fn take_deepest(&mut self) -> f32 {
        let g = std::mem::replace(&mut self.deepest, self.gain);
        if g >= 1.0 { 0.0 } else { -20.0 * g.max(1e-6).log10() }
    }

    /// The delay it adds, seconds.
    pub fn delay_secs(&self, rate: f64) -> f64 {
        (self.len - 1) as f64 / rate.max(1.0)
    }

    /// Forgets the sound in it (a seek, a pause): what comes next starts
    /// after silence.
    pub fn reset(&mut self) {
        let (channels, len, release) = (self.channels, self.len, self.release);
        *self = Self { release, ..Self::with_len(channels, len) };
    }

    fn with_len(channels: usize, len: usize) -> Self {
        Self {
            channels,
            len,
            delay: vec![0.0; len * channels],
            needed: vec![1.0; len],
            minima: std::collections::VecDeque::with_capacity(len + 1),
            held: vec![1.0; len],
            held_sum: len as f64,
            frame: 0,
            gain: 1.0,
            release: 0.0,
            deepest: 1.0,
        }
    }

    /// Runs interleaved `samples` through it, in place (delayed by
    /// `len − 1` frames). Off (`limit` false), it only delays them.
    pub fn run(&mut self, samples: &mut [f32], limit: bool) {
        let (ch, len) = (self.channels, self.len);
        for frame in samples.chunks_exact_mut(ch) {
            let slot = (self.frame % len as u64) as usize;
            // The gain this frame needs.
            let peak = frame.iter().fold(0f32, |m, s| m.max(s.abs()));
            let need = if limit && peak > CEILING { CEILING / peak } else { 1.0 };
            self.needed[slot] = need;
            // Held: the least needed over the last `len` frames.
            while self.minima.back().is_some_and(|&(_, v)| v >= need) {
                self.minima.pop_back();
            }
            self.minima.push_back((self.frame, need));
            while self.minima.front().is_some_and(|&(at, _)| at + len as u64 <= self.frame) {
                self.minima.pop_front();
            }
            let held = self.minima.front().map_or(1.0, |&(_, v)| v);
            // Eased in: the mean of the held values over `len` frames, which
            // reaches a peak's gain exactly when the peak leaves the delay.
            self.held_sum += f64::from(held) - f64::from(self.held[slot]);
            self.held[slot] = held;
            if self.frame.is_multiple_of(len as u64 * 4096) {
                // Now and then from scratch, so rounding doesn't add up over hours.
                self.held_sum = self.held.iter().map(|&v| f64::from(v)).sum();
            }
            let smooth = ((self.held_sum / len as f64) as f32).min(1.0);
            // Let go slowly (never faster than it eased in).
            self.gain = if smooth <= self.gain { smooth } else { self.gain + (smooth - self.gain) * self.release };
            self.deepest = self.deepest.min(self.gain);
            // Out goes the frame `len − 1` back, in comes this one.
            let at = ((self.frame + 1) % len as u64) as usize * ch;
            let out_at = if len == 1 { slot * ch } else { at };
            for (c, s) in frame.iter_mut().enumerate() {
                let incoming = *s;
                let outgoing = if len == 1 { incoming } else { self.delay[out_at + c] };
                self.delay[slot * ch + c] = incoming;
                *s = outgoing * self.gain;
            }
            self.frame += 1;
        }
    }
}

const RATE_FLOOR: f64 = 8_000.0;

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: f64, amp: f32, secs: f64) -> Vec<f32> {
        (0..(rate * secs) as usize)
            .flat_map(|i| {
                let s = amp * (i as f64 * 440.0 * std::f64::consts::TAU / rate).sin() as f32;
                [s, s]
            })
            .collect()
    }

    #[test]
    fn nothing_goes_over_the_ceiling() {
        let rate = 48_000.0;
        let mut l = Limiter::new(2, rate);
        // Quiet tone with a loud click in the middle.
        let mut s = sine(rate, 0.2, 1.0);
        for v in &mut s[48_000..48_010] {
            *v = 3.0;
        }
        l.run(&mut s, true);
        let top = s.iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!(top <= CEILING + 1e-4, "{top}");
        // Far from the click, the tone passes as it was (delayed).
        let d = l.len - 1;
        let before = sine(rate, 0.2, 1.0);
        for i in (10_000..20_000).step_by(97) {
            assert!((s[(i + d) * 2] - before[i * 2]).abs() < 1e-5);
        }
    }

    #[test]
    fn off_it_only_delays() {
        let rate = 44_100.0;
        let mut l = Limiter::new(2, rate);
        let before = sine(rate, 1.5, 0.2);
        let mut s = before.clone();
        l.run(&mut s, false);
        let d = l.len - 1;
        assert_eq!(s[(1000 + d) * 2], before[1000 * 2]);
        assert!(s.iter().any(|v| v.abs() > 1.2), "not limited when off");
    }

    #[test]
    fn it_runs_in_pieces_as_in_one() {
        let rate = 48_000.0;
        let mut whole = sine(rate, 1.4, 0.3);
        let mut parts = whole.clone();
        Limiter::new(2, rate).run(&mut whole, true);
        let mut l = Limiter::new(2, rate);
        for piece in parts.chunks_mut(2 * 333) {
            l.run(piece, true);
        }
        assert!(whole.iter().zip(&parts).all(|(a, b)| (a - b).abs() < 1e-6));
    }
}
