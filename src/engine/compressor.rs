//! A compressor for narrowing the sound's range as it plays (the period of
//! the day's range, `dynamics::Method::Compressor`): passages louder than
//! the period's loudness are turned down by the ratio, with a soft knee,
//! quick to come in and slow to let go, the same for every channel. Unlike
//! the planned ride it needs no measurement, so streams and discs get it
//! too; it acts on what it hears, so it is heard more.

/// Its settings: above `threshold` (dBFS, RMS) the level rises 1/`ratio`
/// as fast; `makeup` (dB) gives back part of what it takes on average.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub threshold: f32,
    pub ratio: f32,
    pub makeup: f32,
}

impl Settings {
    /// For a period playing at `target` LUFS with at most `range` LU, a
    /// file measured `wide` LU (none: not measured).
    pub fn for_range(target: f32, range: f32, wide: Option<f32>) -> Option<Self> {
        let ratio = match wide {
            Some(w) if w <= range => return None,
            Some(w) => (w / range).clamp(1.3, 6.0),
            None => (20.0 / range).clamp(1.3, 4.0),
        };
        let threshold = target + 2.0;
        Some(Self { threshold, ratio, makeup: 2.0 * (1.0 - 1.0 / ratio) })
    }
}

/// How quickly the level is followed, the gain comes down and goes back.
const DETECT_SECS: f64 = 0.03;
const ATTACK_SECS: f64 = 0.02;
const RELEASE_SECS: f64 = 0.3;
/// The knee's width (dB).
const KNEE: f32 = 6.0;

pub struct Compressor {
    channels: usize,
    detect: f32,
    attack: f32,
    release: f32,
    /// The mean square followed, and the gain taken now (dB, ≥ 0).
    power: f32,
    taken: f32,
}

impl Compressor {
    pub fn new(channels: usize, rate: f64) -> Self {
        let coef = |secs: f64| 1.0 - (-1.0 / (rate.max(8000.0) * secs)).exp() as f32;
        Self {
            channels: channels.max(1),
            detect: coef(DETECT_SECS),
            attack: coef(ATTACK_SECS),
            release: coef(RELEASE_SECS),
            power: 0.0,
            taken: 0.0,
        }
    }

    /// What it turns the sound down by now, less the makeup (dB; + raises).
    pub fn gain_db(&self, s: &Settings) -> f32 {
        s.makeup - self.taken
    }

    pub fn reset(&mut self) {
        self.power = 0.0;
        self.taken = 0.0;
    }

    /// Runs interleaved `samples` through it, in place.
    pub fn run(&mut self, samples: &mut [f32], s: &Settings) {
        let ch = self.channels;
        let slope = 1.0 - 1.0 / s.ratio.max(1.0);
        for frame in samples.chunks_exact_mut(ch) {
            let sq = frame.iter().map(|x| x * x).sum::<f32>() / ch as f32;
            self.power += (sq - self.power) * self.detect;
            let level = 10.0 * self.power.max(1e-12).log10();
            let over = level - s.threshold;
            let wanted = if over <= -KNEE / 2.0 {
                0.0
            } else if over >= KNEE / 2.0 {
                over * slope
            } else {
                slope * (over + KNEE / 2.0).powi(2) / (2.0 * KNEE)
            };
            let k = if wanted > self.taken { self.attack } else { self.release };
            self.taken += (wanted - self.taken) * k;
            let g = 10f32.powf((s.makeup - self.taken) / 20.0);
            frame.iter_mut().for_each(|x| *x *= g);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loud_passages_are_turned_down_by_the_ratio() {
        let s = Settings { threshold: -20.0, ratio: 4.0, makeup: 0.0 };
        let mut c = Compressor::new(1, 48_000.0);
        // A tone 12 dB over the threshold (RMS −8 dBFS) for a second.
        let amp = 10f32.powf(-8.0 / 20.0) * std::f32::consts::SQRT_2;
        let mut x: Vec<f32> = (0..48_000).map(|i| amp * (i as f32 * 0.05).sin()).collect();
        c.run(&mut x, &s);
        let tail = &x[40_000..];
        let rms = (tail.iter().map(|v| v * v).sum::<f32>() / tail.len() as f32).sqrt();
        let out = 20.0 * rms.log10();
        // 12 dB over at 4:1 → 3 dB over.
        assert!((out - -17.0).abs() < 0.7, "{out}");
        assert!((c.gain_db(&s) - -9.0).abs() < 0.5);
        // Quiet sound passes as it is.
        c.reset();
        let mut q: Vec<f32> = (0..48_000).map(|i| 0.01 * (i as f32 * 0.05).sin()).collect();
        let before = q.clone();
        c.run(&mut q, &s);
        assert!((q[40_000] - before[40_000]).abs() < 1e-4);
    }

    #[test]
    fn a_range_within_the_period_needs_no_compressor() {
        assert!(Settings::for_range(-20.0, 8.0, Some(6.0)).is_none());
        let s = Settings::for_range(-20.0, 8.0, Some(16.0)).unwrap();
        assert!((s.ratio - 2.0).abs() < 1e-6);
        assert!(Settings::for_range(-20.0, 8.0, None).is_some());
    }
}
