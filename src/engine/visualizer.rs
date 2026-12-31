//! The music visualizer: a picture of the sound, made as an RGBA frame with
//! a transparent background, so the same frames can be shown live, saved to
//! a video or laid over another video (an overlay). Nothing here knows the
//! UI: the live player only shows what this draws, and an export can step
//! it frame by frame at its own rate for the same look.
//!
//! [`Analyser`] turns the sound heard at a moment into levels per band (a
//! spectrum on a musical, logarithmic scale), smoothed from one frame to the
//! next; [`draw_bars`] draws them as bars, [`Ring`] as a ring of light
//! around an empty middle (where the UI puts the cover art).

use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use std::collections::VecDeque;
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

/// Colors of the bars, left to right (RGB): NAVP's cyan into its purple.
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

/// The ring's empty middle: its radius, as a fraction of the picture's side
/// (the UI puts the cover art there, a little smaller).
pub const RING_HOLE: f32 = 0.27;
/// How far the loudest sound pushes the ring out, as a fraction of the side.
const RING_REACH: f32 = 0.17;
/// Shapes drawn at once: the newest and those of the frames before it,
/// fainter, as strands trailing behind.
const RING_TRAIL: usize = 14;
/// Points around the ring.
const RING_POINTS: usize = 360;

/// The ring: the spectrum bent into a circle (lowest at the top, mirrored
/// left and right), drawn as strands of light, the newest shape and the
/// last few frames' fainter behind it, over a soft glow. Keeps its trail
/// from one frame to the next.
#[derive(Default)]
pub struct Ring {
    trail: VecDeque<Vec<f32>>,
    light: Vec<f32>,
    strand: Vec<f32>,
    /// The pixels the strand being drawn touched (the rest stays 0).
    touched: Vec<u32>,
}

impl Ring {
    /// Draws the `levels` (and the trail of those before) in a `side`×`side`
    /// picture (RGBA, straight alpha, transparent where nothing is).
    /// Reuses `out`'s memory.
    pub fn draw(&mut self, levels: &[f32], side: u32, out: &mut Vec<u8>) {
        let side = side.max(16);
        let n = (side * side) as usize;
        self.trail.push_front(ring_profile(levels));
        self.trail.truncate(RING_TRAIL);
        self.light.clear();
        self.light.resize(n * 3, 0.);
        let s = side as f32;
        let centre = s / 2.;
        // The bass swells the whole ring a little.
        let bass = levels.iter().take(levels.len() / 8 + 1).copied().fold(0f32, f32::max);
        let hole = s * RING_HOLE * (1. + 0.04 * bass);
        let reach = s * RING_REACH;
        let width = (s / 400.).max(1.);
        for (k, profile) in self.trail.iter().enumerate().rev() {
            let age = k as f32 / RING_TRAIL as f32;
            // Newest brightest and cyan; older fainter, towards purple.
            let rgb: [f32; 3] =
                std::array::from_fn(|c| (BARS_FROM[c] as f32 + (BARS_TO[c] as f32 - BARS_FROM[c] as f32) * age) / 255.);
            let strength = if k == 0 { 1.0 } else { 0.55 * (1. - age) };
            self.strand.resize(n, 0.);
            self.touched.clear();
            let point = |i: usize| {
                let angle = i as f32 / RING_POINTS as f32 * std::f32::consts::TAU;
                let r = hole + reach * profile[i % RING_POINTS];
                (centre + r * angle.sin(), centre - r * angle.cos())
            };
            for i in 0..RING_POINTS {
                let w = if k == 0 { width * 1.6 } else { width };
                stroke(&mut self.strand, &mut self.touched, side, point(i), point(i + 1), w);
            }
            for &px in &self.touched {
                let px = px as usize;
                let cover = std::mem::take(&mut self.strand[px]);
                for c in 0..3 {
                    self.light[px * 3 + c] += rgb[c] * cover * strength;
                }
            }
            // Under the newest: the ring's body, faint, from the hole out.
            if k == 0 {
                fill_ring(&mut self.light, side, centre, hole, reach, profile, rgb);
            }
        }
        // A soft glow under it all: the light blurred, added.
        let glow = glow(&self.light, side);
        out.clear();
        out.resize(n * 4, 0);
        for i in 0..n {
            let c: [f32; 3] = std::array::from_fn(|c| self.light[i * 3 + c] + 0.9 * glow[i * 3 + c]);
            // Light on nothing: as opaque as it is bright, its color kept.
            let a = c[0].max(c[1]).max(c[2]).min(1.);
            if a <= 1. / 255. {
                continue;
            }
            for ch in 0..3 {
                out[i * 4 + ch] = ((c[ch] / a).min(1.) * 255.).round() as u8;
            }
            out[i * 4 + 3] = (a * 255.).round() as u8;
        }
    }
}

/// Threads across the ribbon.
const RIBBON_THREADS: usize = 28;
/// The ribbon's width (its threads' spread), as a fraction of the side.
const RIBBON_WIDTH: f32 = 0.05;
/// How far the sound pushes it out, as a fraction of the side.
const RIBBON_REACH: f32 = 0.075;
/// How much a kick swells it (0.3: by 30%), and how fast that settles (1/s).
const KICK_SWELL: f32 = 0.3;
const KICK_SETTLE: f32 = 5.;

/// A swarm of dots drawn into the ring on a sudden high sound.
struct Dots {
    /// Where around the ring (radians, 0 at the top).
    angle: f32,
    /// Seconds since it came.
    age: f32,
    /// Where its wind's waves start (radians), so no two flutter alike.
    phase: f32,
}

/// The ribbon: a wide, flexible ring of many fine threads, each carrying
/// the sound's shape a frame later than the one inside it, so a change
/// runs out across it like a wave through cloth. A kick (a sudden rise in
/// the bass) swells the whole ring, and a sudden high sound (hi-hats,
/// cymbals) sends a grid of dots, wrapped as round a ball, drifting in
/// from it. Draws as [`Ring`] does: RGBA with an empty middle.
#[derive(Default)]
pub struct Ribbon {
    trail: VecDeque<Vec<f32>>,
    light: Vec<f32>,
    strand: Vec<f32>,
    touched: Vec<u32>,
    /// The bass and the highs, averaged over about a second.
    bass_mean: f32,
    high_mean: f32,
    /// The kick's swell now (0 to 1), and time since the last one.
    kick: f32,
    since_kick: f32,
    since_dots: f32,
    dots: Vec<Dots>,
    /// For the dots' places: a simple sequence, the same every run.
    seed: u32,
}

impl Ribbon {
    /// Draws a frame `dt` seconds after the last (see [`Ring::draw`]).
    pub fn draw(&mut self, levels: &[f32], dt: f32, side: u32, out: &mut Vec<u8>) {
        let side = side.max(16);
        let n = (side * side) as usize;
        let dt = dt.clamp(0., 0.1);
        self.trail.push_front(ring_profile(levels));
        self.trail.truncate(RIBBON_THREADS);
        self.listen(levels, dt);
        self.light.clear();
        self.light.resize(n * 3, 0.);
        self.strand.resize(n, 0.);
        let s = side as f32;
        let centre = s / 2.;
        let swell = 1. + KICK_SWELL * self.kick;
        let hole = s * RING_HOLE;
        let width = (s / 500.).max(0.8);
        let threads = RIBBON_THREADS;
        for j in (0..threads).rev() {
            // Thread j: further out, the shape of j frames ago.
            let profile = &self.trail[j.min(self.trail.len() - 1)];
            let across = j as f32 / (threads - 1) as f32;
            let base = hole + s * RIBBON_WIDTH * across;
            let reach = s * RIBBON_REACH * (1. - 0.35 * across);
            let rgb: [f32; 3] = std::array::from_fn(|c| {
                (BARS_FROM[c] as f32 + (BARS_TO[c] as f32 - BARS_FROM[c] as f32) * across) / 255.
            });
            // Brightest in the middle of the ribbon, fading to its edges.
            let strength = 0.25 + 0.55 * (std::f32::consts::PI * (j as f32 + 0.5) / threads as f32).sin();
            let point = |i: usize| {
                let angle = i as f32 / RING_POINTS as f32 * std::f32::consts::TAU;
                let r = (base + reach * profile[i % RING_POINTS]) * swell;
                (centre + r * angle.sin(), centre - r * angle.cos())
            };
            self.touched.clear();
            for i in 0..RING_POINTS {
                stroke(&mut self.strand, &mut self.touched, side, point(i), point(i + 1), width);
            }
            for &px in &self.touched {
                let px = px as usize;
                let cover = std::mem::take(&mut self.strand[px]);
                for c in 0..3 {
                    self.light[px * 3 + c] += rgb[c] * cover * strength;
                }
            }
        }
        self.draw_dots(side, hole * swell);
        let glow = glow(&self.light, side);
        out.clear();
        out.resize(n * 4, 0);
        for i in 0..n {
            let c: [f32; 3] = std::array::from_fn(|c| self.light[i * 3 + c] + 1.1 * glow[i * 3 + c]);
            let a = c[0].max(c[1]).max(c[2]).min(1.);
            if a <= 1. / 255. {
                continue;
            }
            for ch in 0..3 {
                out[i * 4 + ch] = ((c[ch] / a).min(1.) * 255.).round() as u8;
            }
            out[i * 4 + 3] = (a * 255.).round() as u8;
        }
    }

    /// Hears kicks and sudden highs: a level well above its recent mean.
    fn listen(&mut self, levels: &[f32], dt: f32) {
        let mean = |part: &[f32]| part.iter().sum::<f32>() / part.len().max(1) as f32;
        let bands = levels.len();
        let bass = mean(&levels[..(bands / 10).max(1).min(bands)]);
        let high = mean(&levels[(bands * 2 / 3).min(bands)..]);
        let follow = (dt / 1.).min(1.);
        self.since_kick += dt;
        self.since_dots += dt;
        if bass > 0.45 && bass - self.bass_mean > 0.12 && self.since_kick > 0.18 {
            self.kick = 1.;
            self.since_kick = 0.;
        }
        if high > 0.3 && high - self.high_mean > 0.1 && self.since_dots > 0.35 && self.dots.len() < 4 {
            self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let angle = (self.seed >> 8) as f32 / (1u32 << 24) as f32 * std::f32::consts::TAU;
            let phase = (self.seed & 0xff) as f32 / 255. * std::f32::consts::TAU;
            self.dots.push(Dots { angle, age: 0., phase });
            self.since_dots = 0.;
        }
        self.bass_mean += (bass - self.bass_mean) * follow;
        self.high_mean += (high - self.high_mean) * follow;
        self.kick *= (-KICK_SETTLE * dt).exp();
        for dots in &mut self.dots {
            dots.age += dt;
        }
        self.dots.retain(|d| d.age < DOTS_LIFE);
    }

    /// The dots: a patch of a latitude/longitude grid on a ball in 3D,
    /// seen in perspective from in front, the ball's outline being the
    /// ring. The patch starts at the ball's edge by the ring and the ball
    /// turns it towards the viewer as it lives, so the dots come out of the
    /// ring, foreshortened, and open out as they face the viewer; nearer
    /// dots are larger and brighter, and those round the back are hidden.
    fn draw_dots(&mut self, side: u32, ball: f32) {
        let s = side as f32;
        let centre = s / 2.;
        // The camera's distance (in the ball's radii) and the focal length
        // that makes the ball's outline the ring.
        let d = DOTS_CAMERA;
        let focal = (d * d - 1.).sqrt();
        let behind = 1. / d;
        let size = (s / 900.).max(0.6);
        for dots in &self.dots {
            let life = dots.age / DOTS_LIFE;
            let fade = (life * 5.).min(1.) * (1. - life).powf(1.5);
            // The ball's turn: the patch's middle from by the ring to well
            // towards the viewer.
            let turn = 0.12 + 0.95 * life;
            let (st, ct) = turn.sin_cos();
            // Where around the ring (x right, y up, z towards the viewer):
            // out from the middle, and along the ring.
            let (sa, ca) = dots.angle.sin_cos();
            let out = [sa, ca, 0.];
            let along = [ca, -sa, 0.];
            for i in 0..DOTS_ACROSS {
                let lon = (i as f32 / (DOTS_ACROSS - 1) as f32 * 2. - 1.) * DOTS_SPAN;
                for k in 0..DOTS_DEEP {
                    let lat = (k as f32 / (DOTS_DEEP - 1) as f32 * 2. - 1.) * DOTS_SPAN * 0.8;
                    // Fluttering like cloth in the wind: waves running
                    // across it shift the dots over the ball and lift them
                    // off it and back.
                    let (t, ph) = (dots.age * DOTS_WIND, dots.phase);
                    let lon = lon + 0.07 * (lat * 5. + t + ph).sin() + 0.03 * (lat * 9. - t * 1.7).sin();
                    let lat = lat + 0.06 * (lon * 4. - t * 1.3 + ph).sin() + 0.025 * (lon * 11. + t * 2.1).sin();
                    let lift = 1. + 0.05 * (lon * 6. + lat * 4. - t * 1.5 + ph).sin();
                    // On the ball, the patch's middle straight out to the ring.
                    let (x0, y0, z0) = (lift * lat.cos() * lon.cos(), lift * lat.cos() * lon.sin(), lift * lat.sin());
                    // Turned about the axis along the ring, towards the viewer.
                    let (x1, z1) = (x0 * ct - z0 * st, x0 * st + z0 * ct);
                    let p: [f32; 3] = std::array::from_fn(|c| out[c] * x1 + along[c] * y0 + [0., 0., z1][c]);
                    // Hidden round the back of the ball.
                    if p[2] <= behind {
                        continue;
                    }
                    let near = focal / (d - p[2]);
                    let (x, y) = (centre + ball * p[0] * near, centre - ball * p[1] * near);
                    let facing = ((p[2] - behind) / (1. - behind)).clamp(0., 1.);
                    // Faint at the patch's edges, so it has no hard border.
                    let edge = (1. - (lon / DOTS_SPAN).abs().powi(4)) * (1. - (lat / (DOTS_SPAN * 0.8)).abs().powi(4));
                    let a = 2.2 * fade * edge * (0.25 + 0.75 * facing.sqrt());
                    let rgb: [f32; 3] = std::array::from_fn(|c| {
                        let t = 0.25 + 0.5 * (1. - facing);
                        (BARS_FROM[c] as f32 + (BARS_TO[c] as f32 - BARS_FROM[c] as f32) * t) / 255.
                    });
                    dot(&mut self.light, side, (x, y), size * near * (0.8 + 0.8 * facing), rgb, a);
                }
            }
        }
    }
}

/// The spectrogram's columns a second, and how many it keeps (its length).
const SPECTROGRAM_RATE: f32 = 30.;
const SPECTROGRAM_COLUMNS: usize = 300;

/// The spectrogram: the levels of the last ten seconds side by side, the
/// newest at the right, low bands at the bottom, flowing to the left. Quiet
/// is clear, loud is bright (cyan into purple, white at the top); the
/// oldest fade out at the left edge.
#[derive(Default)]
pub struct Spectrogram {
    columns: VecDeque<Vec<f32>>,
    /// Seconds not yet turned into a column.
    carry: f32,
}

impl Spectrogram {
    /// Draws a `w`×`h` frame `dt` seconds after the last (RGBA, straight
    /// alpha, clear where quiet). Reuses `out`'s memory.
    pub fn draw(&mut self, levels: &[f32], dt: f32, w: u32, h: u32, out: &mut Vec<u8>) {
        let (w, h) = (w.max(1), h.max(1));
        self.carry += dt.clamp(0., 0.25);
        let step = 1. / SPECTROGRAM_RATE;
        if self.columns.is_empty() {
            self.columns.push_back(levels.to_vec());
        }
        while self.carry >= step {
            self.carry -= step;
            self.columns.push_back(levels.to_vec());
        }
        while self.columns.len() > SPECTROGRAM_COLUMNS {
            self.columns.pop_front();
        }
        out.clear();
        out.resize((w * h * 4) as usize, 0);
        let bands = levels.len().max(1);
        // Each row's band (low at the bottom) and the mix to the next.
        let rows: Vec<(usize, usize, f32)> = (0..h)
            .map(|y| {
                let b = (1. - (y as f32 + 0.5) / h as f32) * (bands - 1) as f32;
                let b0 = b.floor() as usize;
                (b0, (b0 + 1).min(bands - 1), b.fract())
            })
            .collect();
        // Columns lie at fixed places across the width, the newest at the
        // right edge, moving left by the part of a column not yet made.
        let span = w as f32 / SPECTROGRAM_COLUMNS as f32;
        let shift = self.carry / step * span;
        let newest = self.columns.len() - 1;
        let fade = w as f32 * 0.18;
        for x in 0..w {
            let back = ((w as f32 - 1. - x as f32 + shift) / span).max(0.);
            let k = back.floor() as usize;
            if k > newest {
                continue;
            }
            let (a, b) = (&self.columns[newest - k], &self.columns[newest - (k + 1).min(newest)]);
            let t = back.fract();
            let edge = (x as f32 / fade).min(1.);
            for (y, &(b0, b1, f)) in rows.iter().enumerate() {
                let at =
                    |c: &Vec<f32>| c.get(b0).copied().unwrap_or(0.) * (1. - f) + c.get(b1).copied().unwrap_or(0.) * f;
                let level = at(a) * (1. - t) + at(b) * t;
                // Quiet is clear: up from a quarter of the range.
                let v = ((level - 0.25) / 0.75).clamp(0., 1.);
                if v <= 0. {
                    continue;
                }
                let alpha = (v * (2. - v)).min(1.) * edge;
                let white = ((v - 0.8) / 0.2).clamp(0., 1.);
                let i = ((y as u32 * w + x) * 4) as usize;
                for c in 0..3 {
                    let tone = BARS_FROM[c] as f32 + (BARS_TO[c] as f32 - BARS_FROM[c] as f32) * v;
                    out[i + c] = (tone + (255. - tone) * white * 0.7).round() as u8;
                }
                out[i + 3] = (alpha * 255.).round() as u8;
            }
        }
    }
}

/// How fast the vectorscope's trace fades (per second), and how fast its
/// scale follows the loudness.
const SCOPE_FADE: f32 = 7.;
const SCOPE_FOLLOW: f32 = 1.5;

/// The stereo vectorscope: each moment's left and right samples as a point,
/// turned 45° so a mono sound is an upright line and a wide one a cloud,
/// drawn as a glowing trace that fades like a phosphor screen. Centre
/// (mono) is cyan, the sides (stereo) purple. RGBA as [`Ring::draw`].
#[derive(Default)]
pub struct Vectorscope {
    light: Vec<f32>,
    side: u32,
    /// The loudness it is scaled to (follows the loudest point, slowly down).
    loud: f32,
}

impl Vectorscope {
    /// Draws a frame `dt` seconds after the last with the `stereo` samples
    /// heard since (left, right).
    pub fn draw(&mut self, stereo: &[[f32; 2]], dt: f32, side: u32, out: &mut Vec<u8>) {
        let side = side.max(16);
        let n = (side * side) as usize;
        if self.side != side || self.light.len() != n * 3 {
            self.side = side;
            self.light = vec![0.; n * 3];
        }
        let keep = (-SCOPE_FADE * dt.clamp(0., 0.25)).exp();
        for l in &mut self.light {
            *l *= keep;
        }
        let s = side as f32;
        let centre = s / 2.;
        let loudest = stereo.iter().map(|[l, r]| l.abs().max(r.abs())).fold(0f32, f32::max);
        self.loud =
            if loudest > self.loud { loudest } else { self.loud + (loudest - self.loud) * (SCOPE_FOLLOW * dt).min(1.) }
                .max(0.05);
        // Full scale in both channels at once reaches √2 out: kept within
        // the frame with room for the glow.
        let scale = s * 0.3 / self.loud;
        let r = (s / 360.).max(0.7);
        let to = |[l, rr]: [f32; 2]| {
            let (x, y) = ((rr - l) * std::f32::consts::FRAC_1_SQRT_2, (l + rr) * std::f32::consts::FRAC_1_SQRT_2);
            (centre + x * scale, centre - y * scale)
        };
        let a = (6. / stereo.len().max(1) as f32 * 60.).clamp(0.04, 0.5);
        let mut last: Option<(f32, f32)> = None;
        for &sample in stereo {
            let p = to(sample);
            let wide = {
                let [l, rr] = sample;
                let (d, m) = ((rr - l).abs(), (l + rr).abs());
                (d / (d + m + 1e-6)).clamp(0., 1.)
            };
            let rgb: [f32; 3] = std::array::from_fn(|c| {
                (BARS_FROM[c] as f32 + (BARS_TO[c] as f32 - BARS_FROM[c] as f32) * wide) / 255.
            });
            // Between samples far apart: dots along the way, so the trace is a line.
            let steps = last.map_or(1, |q| (((p.0 - q.0).hypot(p.1 - q.1) / r) as usize).clamp(1, 12));
            for k in 1..=steps {
                let t = k as f32 / steps as f32;
                let q = last.unwrap_or(p);
                let at = (q.0 + (p.0 - q.0) * t, q.1 + (p.1 - q.1) * t);
                dot(&mut self.light, side, at, r, rgb, a / steps as f32 * 2.);
            }
            last = Some(p);
        }
        let glow = glow(&self.light, side);
        out.clear();
        out.resize(n * 4, 0);
        for i in 0..n {
            let c: [f32; 3] = std::array::from_fn(|c| self.light[i * 3 + c] + 1.2 * glow[i * 3 + c]);
            let a = c[0].max(c[1]).max(c[2]).min(1.);
            if a <= 1. / 255. {
                continue;
            }
            for ch in 0..3 {
                out[i * 4 + ch] = ((c[ch] / a).min(1.) * 255.).round() as u8;
            }
            out[i * 4 + 3] = (a * 255.).round() as u8;
        }
    }
}

/// How long a swarm of dots lasts (s), and its grid.
const DOTS_LIFE: f32 = 1.3;
const DOTS_ACROSS: usize = 15;
const DOTS_DEEP: usize = 13;
/// Half the patch's width on the ball (radians; its height a little less).
const DOTS_SPAN: f32 = 0.55;
/// How fast the wind's waves run over the dots (radians a second).
const DOTS_WIND: f32 = 4.;
/// The camera's distance from the ball's middle, in its radii.
const DOTS_CAMERA: f32 = 3.;

/// A soft round dot of radius `r`, added as light.
fn dot(light: &mut [f32], side: u32, (x, y): (f32, f32), r: f32, rgb: [f32; 3], a: f32) {
    let reach = r + 1.;
    for py in ((y - reach).floor().max(0.) as u32)..((y + reach).ceil().min(side as f32) as u32) {
        for px in ((x - reach).floor().max(0.) as u32)..((x + reach).ceil().min(side as f32) as u32) {
            let d = ((px as f32 + 0.5 - x).powi(2) + (py as f32 + 0.5 - y).powi(2)).sqrt();
            let c = (reach - d).clamp(0., 1.) * a;
            if c > 0. {
                let at = (py * side + px) as usize * 3;
                for ch in 0..3 {
                    light[at + ch] += rgb[ch] * c;
                }
            }
        }
    }
}

/// The levels laid around the ring: lowest at the top, highest at the
/// bottom, the same on both sides, smoothed between bands (0 to 1 each).
fn ring_profile(levels: &[f32]) -> Vec<f32> {
    let bands = levels.len();
    let half = RING_POINTS / 2;
    let at = |x: f32| -> f32 {
        if bands == 0 {
            return 0.;
        }
        // Catmull-Rom between the bands around x (a band index).
        let i = x.floor() as isize;
        let t = x - i as f32;
        let p = |j: isize| levels[j.clamp(0, bands as isize - 1) as usize];
        let (p0, p1, p2, p3) = (p(i - 1), p(i), p(i + 1), p(i + 2));
        let v = 0.5
            * (2. * p1
                + (p2 - p0) * t
                + (2. * p0 - 5. * p1 + 4. * p2 - p3) * t * t
                + (3. * p1 - p0 - 3. * p2 + p3) * t * t * t);
        v.clamp(0., 1.)
    };
    let mut profile = vec![0.; RING_POINTS];
    for i in 0..=half {
        let v = at(i as f32 / half as f32 * (bands.max(1) - 1) as f32);
        profile[i] = v;
        profile[(RING_POINTS - i) % RING_POINTS] = v;
    }
    // Smoothed around the ring: a flowing edge rather than spikes.
    for _ in 0..3 {
        let before = profile.clone();
        for i in 0..RING_POINTS {
            let at = |d: isize| before[(i as isize + d).rem_euclid(RING_POINTS as isize) as usize];
            profile[i] = (at(-2) + 2. * at(-1) + 3. * at(0) + 2. * at(1) + at(2)) / 9.;
        }
    }
    profile
}

/// A line of `width` from `a` to `b` into `cover` (`side`×`side`, the most
/// coverage per pixel kept), its edges smooth.
fn stroke(cover: &mut [f32], touched: &mut Vec<u32>, side: u32, a: (f32, f32), b: (f32, f32), width: f32) {
    let r = width / 2. + 0.5;
    let (x0, x1) = (a.0.min(b.0) - r, a.0.max(b.0) + r);
    let (y0, y1) = (a.1.min(b.1) - r, a.1.max(b.1) + r);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = (dx * dx + dy * dy).max(1e-6);
    for y in (y0.floor().max(0.) as u32)..(y1.ceil().min(side as f32) as u32) {
        for x in (x0.floor().max(0.) as u32)..(x1.ceil().min(side as f32) as u32) {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let t = (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0., 1.);
            let (qx, qy) = (a.0 + t * dx - px, a.1 + t * dy - py);
            let d = (qx * qx + qy * qy).sqrt();
            let c = (r - d).clamp(0., 1.);
            let at = (y * side + x) as usize;
            if c > cover[at] {
                if cover[at] == 0. {
                    touched.push(at as u32);
                }
                cover[at] = c;
            }
        }
    }
}

/// The newest shape's body: from the hole out to it, faint, brighter
/// towards its edge.
fn fill_ring(light: &mut [f32], side: u32, centre: f32, hole: f32, reach: f32, profile: &[f32], rgb: [f32; 3]) {
    let outer = hole + reach;
    let lo = (centre - outer - 1.).max(0.) as u32;
    let hi = ((centre + outer + 1.) as u32).min(side);
    for y in lo..hi {
        let dy = y as f32 + 0.5 - centre;
        // Only the ring's own stretches of the row: left and right of the hole.
        let far = (outer * outer - dy * dy).max(0.).sqrt();
        let near = (hole * hole - dy * dy).max(0.).sqrt();
        let span =
            |a: f32, b: f32| ((centre + a).floor().max(0.) as u32)..((centre + b).ceil().min(side as f32) as u32);
        for x in span(-far, -near).chain(span(near, far)) {
            let dx = x as f32 + 0.5 - centre;
            let d = (dx * dx + dy * dy).sqrt();
            if d < hole || d > outer {
                continue;
            }
            let angle = fast_atan2(dx, -dy).rem_euclid(std::f32::consts::TAU);
            let i = ((angle / std::f32::consts::TAU * RING_POINTS as f32) as usize).min(RING_POINTS - 1);
            let edge = hole + reach * profile[i];
            if d > edge {
                continue;
            }
            let into = ((d - hole) / (edge - hole).max(1.)).clamp(0., 1.);
            let a = 0.08 + 0.22 * into * into;
            let at = (y * side + x) as usize * 3;
            for c in 0..3 {
                light[at + c] += rgb[c] * a;
            }
        }
    }
}

/// atan2 within about 0.005 rad, several times faster (once a pixel).
fn fast_atan2(y: f32, x: f32) -> f32 {
    use std::f32::consts::{FRAC_PI_2, PI};
    let (ax, ay) = (x.abs(), y.abs());
    if ax < 1e-9 && ay < 1e-9 {
        return 0.;
    }
    let a = ax.min(ay) / ax.max(ay);
    let s = a * a;
    let mut r = ((-0.046_496_47 * s + 0.159_314_22) * s - 0.327_622_76) * s * a + a;
    if ay > ax {
        r = FRAC_PI_2 - r;
    }
    if x < 0. {
        r = PI - r;
    }
    if y < 0. { -r } else { r }
}

/// The light blurred wide (on a quarter-size copy, as it is soft anyway).
fn glow(light: &[f32], side: u32) -> Vec<f32> {
    let small = (side / 4).max(4) as usize;
    let side = side as usize;
    let mut low = vec![0f32; small * small * 3];
    for y in 0..small {
        for x in 0..small {
            let mut sum = [0f32; 3];
            for sy in 0..4 {
                for sx in 0..4 {
                    let (ix, iy) = ((x * 4 + sx).min(side - 1), (y * 4 + sy).min(side - 1));
                    for c in 0..3 {
                        sum[c] += light[(iy * side + ix) * 3 + c];
                    }
                }
            }
            for c in 0..3 {
                low[(y * small + x) * 3 + c] = sum[c] / 16.;
            }
        }
    }
    // Three box passes each way: close to a Gaussian.
    let radius = (small / 40).max(2);
    let mut tmp = vec![0f32; low.len()];
    for _ in 0..3 {
        box_pass(&low, &mut tmp, small, radius, true);
        box_pass(&tmp, &mut low, small, radius, false);
    }
    // Back to full size, bilinear: each row's two small rows mixed once,
    // then across.
    let columns: Vec<(usize, usize, f32)> = (0..side)
        .map(|x| {
            let fx = ((x as f32 + 0.5) / 4. - 0.5).clamp(0., (small - 1) as f32);
            let x0 = fx.floor() as usize;
            (x0 * 3, (x0 + 1).min(small - 1) * 3, fx.fract())
        })
        .collect();
    let mut row = vec![0f32; small * 3];
    let mut out = vec![0f32; side * side * 3];
    for y in 0..side {
        let fy = ((y as f32 + 0.5) / 4. - 0.5).clamp(0., (small - 1) as f32);
        let (y0, ty) = (fy.floor() as usize, fy.fract());
        let y1 = (y0 + 1).min(small - 1);
        let (a, b) = (&low[y0 * small * 3..(y0 + 1) * small * 3], &low[y1 * small * 3..(y1 + 1) * small * 3]);
        for i in 0..small * 3 {
            row[i] = a[i] + (b[i] - a[i]) * ty;
        }
        let line = &mut out[y * side * 3..(y + 1) * side * 3];
        for (x, &(x0, x1, tx)) in columns.iter().enumerate() {
            for c in 0..3 {
                line[x * 3 + c] = row[x0 + c] + (row[x1 + c] - row[x0 + c]) * tx;
            }
        }
    }
    out
}

/// One box blur pass of `radius` along rows (`across`) or columns.
fn box_pass(from: &[f32], to: &mut [f32], side: usize, radius: usize, across: bool) {
    let span = (2 * radius + 1) as f32;
    for line in 0..side {
        let at = |i: usize| if across { (line * side + i) * 3 } else { (i * side + line) * 3 };
        for c in 0..3 {
            let mut sum = 0f32;
            for i in 0..=radius {
                sum += from[at(i.min(side - 1)) + c];
            }
            sum += from[at(0) + c] * radius as f32;
            for i in 0..side {
                to[at(i) + c] = sum / span;
                let (add, sub) = ((i + radius + 1).min(side - 1), i.saturating_sub(radius));
                sum += from[at(add) + c] - from[at(sub) + c];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spectrogram_shows_a_loud_band_at_its_height_and_flows_left() {
        let mut levels = vec![0.; 56];
        levels[40] = 1.;
        let mut sg = Spectrogram::default();
        let mut out = Vec::new();
        for _ in 0..60 {
            sg.draw(&levels, 1. / 60., 300, 112, &mut out);
        }
        let alpha = |x: u32, y: u32| out[((y * 300 + x) * 4 + 3) as usize];
        // Band 40 of 56 from the bottom: row about 112·(1 − 40/55).
        let row = (112. * (1. - 40. / 55.)) as u32;
        assert!(alpha(299, row) > 200, "{}", alpha(299, row));
        assert_eq!(alpha(299, 110), 0);
        // A second's columns (30, a pixel each here) reach 30 back; further
        // left is empty.
        assert!(alpha(280, row) > 0);
        assert_eq!(alpha(250, row), 0);
    }

    #[test]
    fn a_mono_sound_draws_an_upright_line_on_the_vectorscope() {
        let stereo: Vec<[f32; 2]> = (0..800).map(|i| (i as f32 * 0.05).sin()).map(|v| [v * 0.5, v * 0.5]).collect();
        let mut scope = Vectorscope::default();
        let mut out = Vec::new();
        scope.draw(&stereo, 1. / 60., 200, &mut out);
        let alpha = |x: u32, y: u32| out[((y * 200 + x) * 4 + 3) as usize];
        assert!(alpha(100, 30) > 100 && alpha(100, 170) > 100);
        // Nothing far to the sides of the line (the glow aside).
        assert!(alpha(30, 100) < 20 && alpha(170, 100) < 20);
    }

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
    #[test]
    fn the_ring_leaves_its_middle_and_corners_clear() {
        let side = 200;
        let mut ring = Ring::default();
        let levels = vec![0.8; 48];
        let mut out = Vec::new();
        for _ in 0..3 {
            ring.draw(&levels, side, &mut out);
        }
        let alpha = |x: u32, y: u32| out[((y * side + x) * 4 + 3) as usize];
        // The middle (where the cover goes) and the corners: clear.
        assert!(alpha(100, 100) < 8, "{}", alpha(100, 100));
        assert_eq!(alpha(0, 0), 0);
        // The ring itself, above the middle: lit.
        let r = (side as f32 * (RING_HOLE + 0.8 * RING_REACH)) as u32;
        assert!((100 - r - 3..100 - r + 3).any(|y| alpha(100, y) > 150));
        // Mirrored: as bright left as right.
        let side_of = |x0: u32, x1: u32| (x0..x1).map(|x| alpha(x, 100) as u32).max().unwrap_or(0);
        assert!(side_of(0, 60).abs_diff(side_of(140, 200)) < 30);
    }

    #[test]
    #[ignore = "timing, run with --release"]
    fn ring_speed() {
        let mut ring = Ring::default();
        let levels: Vec<f32> = (0..56).map(|i| 0.3 + 0.5 * ((i as f32) * 0.7).sin().abs()).collect();
        let mut out = Vec::new();
        let start = std::time::Instant::now();
        for _ in 0..60 {
            ring.draw(&levels, 720, &mut out);
        }
        eprintln!("ring 720: {:.2} ms a frame", start.elapsed().as_secs_f64() * 1000. / 60.);
    }

    #[test]
    fn a_kick_swells_the_ribbon_and_settles() {
        let mut ribbon = Ribbon::default();
        let mut out = Vec::new();
        let quiet = vec![0.2; 56];
        for _ in 0..60 {
            ribbon.draw(&quiet, 1. / 60., 200, &mut out);
        }
        assert!(ribbon.kick < 0.01);
        let mut kick = quiet.clone();
        for l in kick.iter_mut().take(6) {
            *l = 0.9;
        }
        ribbon.draw(&kick, 1. / 60., 200, &mut out);
        assert!(ribbon.kick > 0.9);
        for _ in 0..60 {
            ribbon.draw(&quiet, 1. / 60., 200, &mut out);
        }
        assert!(ribbon.kick < 0.05);
        // The middle stays clear.
        assert!(out[((100 * 200 + 100) * 4 + 3) as usize] < 8);
    }

    #[test]
    #[ignore = "timing, run with --release"]
    fn ribbon_speed() {
        let mut ribbon = Ribbon::default();
        let levels: Vec<f32> = (0..56).map(|i| 0.3 + 0.5 * ((i as f32) * 0.7).sin().abs()).collect();
        let mut out = Vec::new();
        let start = std::time::Instant::now();
        for _ in 0..60 {
            ribbon.draw(&levels, 1. / 60., 720, &mut out);
        }
        eprintln!("ribbon 720: {:.2} ms a frame", start.elapsed().as_secs_f64() * 1000. / 60.);
    }
}
