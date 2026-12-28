//! The music visualizer: a picture of the sound, made as an RGBA frame with
//! a transparent background, so the same frames can be shown live, saved to
//! a video or laid over another video (an overlay). Nothing here knows the
//! UI: the live player only shows what this draws, and an export can step
//! it frame by frame at its own rate for the same look.
//!
//! [`Analyser`] turns the sound heard at a moment into levels per band (a
//! spectrum on a musical, logarithmic scale), smoothed from one frame to the
//! next; [`draw_bars`] draws them.

use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use std::sync::Arc;

/// Samples analysed at a time: about 43 ms at 48 kHz.
pub const FFT_SIZE: usize = 2048;
/// The bands' range.
const LOWEST_HZ: f32 = 40.;
const HIGHEST_HZ: f32 = 16_000.;
/// Levels from this many dB below full scale (0) up to full scale.
const RANGE_DB: f32 = 60.;
/// Higher bands are lifted this much per octave above 1 kHz, as music has
/// less energy there than it sounds.
const TILT_DB_PER_OCTAVE: f32 = 3.;
/// How fast a level rises towards a louder one (per second, as a share of
/// the way), and how fast it falls (level per second).
const ATTACK: f32 = 30.;
const DECAY: f32 = 1.8;
/// Peak marks hold this long, then fall this fast (level per second).
const PEAK_HOLD: f32 = 0.35;
const PEAK_FALL: f32 = 0.6;

/// Levels per band, smoothed over time.
pub struct Analyser {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    levels: Vec<f32>,
    peaks: Vec<f32>,
    /// How long each peak has held.
    held: Vec<f32>,
}

impl Analyser {
    pub fn new(bands: usize) -> Self {
        let fft = FftPlanner::new().plan_fft_forward(FFT_SIZE);
        // Hann: no spill between neighbouring bands.
        let window =
            (0..FFT_SIZE).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT_SIZE as f32).cos()).collect();
        Self { fft, window, levels: vec![0.; bands], peaks: vec![0.; bands], held: vec![0.; bands] }
    }

    /// Moves `dt` seconds on, with the [`FFT_SIZE`] samples heard last (at
    /// `rate`), or `None` when nothing plays (the levels fall away).
    pub fn step(&mut self, heard: Option<(&[f32], f64)>, dt: f32) {
        let target = match heard {
            Some((samples, rate)) if samples.len() >= FFT_SIZE => {
                self.spectrum(&samples[samples.len() - FFT_SIZE..], rate)
            }
            _ => vec![0.; self.levels.len()],
        };
        for (i, want) in target.into_iter().enumerate() {
            let level = &mut self.levels[i];
            *level = if want > *level {
                *level + (want - *level) * (dt * ATTACK).min(1.)
            } else {
                (*level - dt * DECAY).max(want)
            };
            if *level >= self.peaks[i] {
                self.peaks[i] = *level;
                self.held[i] = 0.;
            } else {
                self.held[i] += dt;
                if self.held[i] > PEAK_HOLD {
                    self.peaks[i] = (self.peaks[i] - dt * PEAK_FALL).max(*level);
                }
            }
        }
    }

    /// The levels (0 to 1) and their peaks, lowest band first.
    pub fn levels(&self) -> (&[f32], &[f32]) {
        (&self.levels, &self.peaks)
    }

    /// Each band's level now: the loudest bin in it, in dB, tilted, on 0..1.
    fn spectrum(&self, samples: &[f32], rate: f64) -> Vec<f32> {
        let mut buf: Vec<Complex32> =
            samples.iter().zip(&self.window).map(|(s, w)| Complex32::new(s * w, 0.)).collect();
        self.fft.process(&mut buf);
        let bin_hz = rate as f32 / FFT_SIZE as f32;
        let top = HIGHEST_HZ.min(rate as f32 / 2.);
        let bands = self.levels.len();
        // Full scale: a sine at full amplitude under the Hann window.
        let full = FFT_SIZE as f32 / 4.;
        (0..bands)
            .map(|b| {
                let edge = |k: f32| LOWEST_HZ * (top / LOWEST_HZ).powf(k / bands as f32);
                let (lo, hi) = (edge(b as f32), edge(b as f32 + 1.));
                // The bins whose middles are in the band, each in one band
                // only; a band narrower than a bin (low down) takes the one
                // nearest its middle.
                let (mut from, mut to) = ((lo / bin_hz).ceil() as usize, (hi / bin_hz).ceil() as usize);
                if to <= from {
                    from = ((lo * hi).sqrt() / bin_hz).round() as usize;
                    to = from + 1;
                }
                let peak =
                    buf[from.min(FFT_SIZE / 2)..to.min(FFT_SIZE / 2)].iter().map(|c| c.norm()).fold(0f32, f32::max);
                let middle = (lo * hi).sqrt();
                let tilt = TILT_DB_PER_OCTAVE * (middle / 1000.).log2().max(0.);
                let db = 20. * (peak / full).max(1e-9).log10() + tilt;
                ((db + RANGE_DB) / RANGE_DB).clamp(0., 1.)
            })
            .collect()
    }
}

/// Colours of the bars, left to right (RGB): NAVP's cyan into its purple.
pub const BARS_FROM: [u8; 3] = [0x1c, 0xbf, 0xd6];
pub const BARS_TO: [u8; 3] = [0xa5, 0x48, 0xa5];

/// Draws the levels as bars in a `w`×`h` picture (RGBA, straight alpha, the
/// background transparent): each band a bar rising from a base line at 70%
/// of the height, a mark at its peak, and a faint reflection below the
/// line. Reuses `out`'s memory.
pub fn draw_bars(levels: &[f32], peaks: &[f32], w: u32, h: u32, out: &mut Vec<u8>) {
    let (w, h) = (w.max(1), h.max(1));
    out.clear();
    out.resize((w * h * 4) as usize, 0);
    let n = levels.len().max(1);
    let base = (h as f32 * 0.7).round() as i32;
    let tall = base as f32;
    let slot = w as f32 / n as f32;
    let bar = (slot * 0.72).max(1.);
    let mix = |t: f32| -> [u8; 3] {
        std::array::from_fn(|c| (BARS_FROM[c] as f32 + (BARS_TO[c] as f32 - BARS_FROM[c] as f32) * t).round() as u8)
    };
    let mut fill = |x0: i32, x1: i32, y0: i32, y1: i32, rgb: [u8; 3], alpha: &dyn Fn(i32) -> f32| {
        for y in y0.max(0)..y1.min(h as i32) {
            let a = (alpha(y).clamp(0., 1.) * 255.).round() as u8;
            if a == 0 {
                continue;
            }
            for x in x0.max(0)..x1.min(w as i32) {
                let i = ((y as u32 * w + x as u32) * 4) as usize;
                out[i..i + 3].copy_from_slice(&rgb);
                out[i + 3] = a;
            }
        }
    };
    for (i, (level, peak)) in levels.iter().zip(peaks).enumerate() {
        let x0 = (i as f32 * slot + (slot - bar) / 2.).round() as i32;
        let x1 = x0 + bar.round().max(1.) as i32;
        let rgb = mix(i as f32 / (n - 1).max(1) as f32);
        let top = base - (level * tall).round() as i32;
        // The bar, a little brighter towards its top.
        fill(x0, x1, top, base, rgb, &|y| 0.75 + 0.25 * (base - y) as f32 / tall.max(1.));
        // Its peak, a thin line held above it.
        let p = base - (peak * tall).round() as i32;
        if *peak > 0.02 {
            fill(x0, x1, p - 2, p, rgb, &|_| 0.95);
        }
        // The reflection: the bar mirrored, fading out.
        let depth = ((base - top) as f32 * 0.35).round() as i32;
        fill(x0, x1, base + 2, base + 2 + depth, rgb, &|y| 0.22 * (1. - (y - base) as f32 / depth.max(1) as f32));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_lifts_its_own_band_most() {
        let rate = 48_000.;
        // A loud 1 kHz sine.
        let tone: Vec<f32> =
            (0..FFT_SIZE).map(|i| 0.8 * (std::f32::consts::TAU * 1000. * i as f32 / rate as f32).sin()).collect();
        let mut a = Analyser::new(48);
        for _ in 0..30 {
            a.step(Some((&tone, rate)), 1. / 60.);
        }
        let (levels, peaks) = a.levels();
        let loudest = (0..levels.len()).max_by(|&x, &y| levels[x].total_cmp(&levels[y])).unwrap();
        let edge = |k: f32| LOWEST_HZ * (HIGHEST_HZ / LOWEST_HZ).powf(k / 48.);
        assert!(edge(loudest as f32) <= 1000. && 1000. <= edge(loudest as f32 + 1.), "band {loudest}");
        assert!(levels[loudest] > 0.9 && levels[2] < 0.3, "{levels:?}");
        assert!(peaks[loudest] >= levels[loudest]);
        // Silence: it falls away, the peak after it.
        for _ in 0..90 {
            a.step(None, 1. / 60.);
        }
        assert!(a.levels().0.iter().all(|l| *l == 0.));
    }

    #[test]
    fn bars_are_drawn_on_a_transparent_background() {
        let (levels, peaks) = (vec![0.0, 0.5, 1.0], vec![0.0, 0.6, 1.0]);
        let (w, h) = (30, 100);
        let mut out = Vec::new();
        draw_bars(&levels, &peaks, w, h, &mut out);
        let alpha = |x: u32, y: u32| out[((y * w + x) * 4 + 3) as usize];
        // Above every bar, and between them: transparent.
        assert_eq!(alpha(15, 1), 0);
        assert_eq!(alpha(0, 50), 0);
        // The loudest bar reaches the top; the quietest isn't there.
        assert!(alpha(25, 2) > 200);
        assert_eq!(alpha(5, 60), 0);
        // A faint reflection under the line.
        let r = alpha(25, 74);
        assert!(r > 0 && r < 80, "{r}");
    }
}
