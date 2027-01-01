//! Scopes of the picture shown: waveform (luma), RGB parade, vectorscope
//! and histogram, as colorists read them. Measured on what the screen
//! shows (the presenter's picture, the creative look laid over when the
//! GPU draws it), a few hundred pixels across, off the UI thread; drawn as
//! pictures (BGRA) at the size of their place on screen.

use crate::engine::color::LookTable;
use std::sync::Arc;

/// A kind of scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ScopeKind {
    Waveform,
    Parade,
    Vectorscope,
    Histogram,
}

impl ScopeKind {
    pub const ALL: [ScopeKind; 4] = [Self::Waveform, Self::Parade, Self::Vectorscope, Self::Histogram];

    pub fn label(self) -> &'static str {
        match self {
            Self::Waveform => "Waveform",
            Self::Parade => "RGB Parade",
            Self::Vectorscope => "Vectorscope",
            Self::Histogram => "Histogram",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Waveform => "Brightness (luma) of each column of the picture, 0–100%",
            Self::Parade => "Red, green and blue of each column, side by side",
            Self::Vectorscope => {
                "Hue round the circle, saturation out from the middle; boxes mark 75% colors, the line skin tones"
            }
            Self::Histogram => "How many pixels at each level, red, green, blue and luma",
        }
    }
}

/// The picture measured, a few hundred pixels across, as 8-bit RGB.
pub struct Samples {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<[u8; 3]>,
}

/// At most this many samples across and down: every second pixel of a
/// 1080p picture, every fourth of 4K (FilmCraft takes 480 × 270; more
/// keeps the traces fine on a large scopes window).
const MOST: (usize, usize) = (960, 540);

/// Samples BGRA pixels `bgra` (rows of `stride` pixels; the picture is
/// `width`×`height` at `pad` pixels in from the buffer's top-left), through
/// `look` when the screen lays it over.
pub fn sample(
    bgra: &[u8],
    stride: usize,
    (width, height): (usize, usize),
    pad: usize,
    look: Option<&Arc<LookTable>>,
) -> Samples {
    let step_x = width.div_ceil(MOST.0).max(1);
    let step_y = height.div_ceil(MOST.1).max(1);
    let (sw, sh) = (width / step_x, height / step_y);
    let mut picked = Vec::with_capacity(sw * sh * 4);
    for sy in 0..sh {
        let row = (pad + sy * step_y) * stride;
        for sx in 0..sw {
            let i = (row + pad + sx * step_x) * 4;
            match bgra.get(i..i + 4) {
                Some(p) => picked.extend_from_slice(p),
                None => picked.extend_from_slice(&[0, 0, 0, 255]),
            }
        }
    }
    if let Some(look) = look {
        look.apply_bgra(&mut picked);
    }
    let rgb = picked.as_chunks::<4>().0.iter().map(|p| [p[2], p[1], p[0]]).collect();
    Samples { width: sw, height: sh, rgb }
}

/// Rec. 709 luma of gamma-encoded 8-bit RGB, 0–255.
fn luma([r, g, b]: [u8; 3]) -> f32 {
    0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)
}

/// A BGRA picture being drawn.
struct Canvas {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        let mut px = vec![0u8; w * h * 4];
        for p in px.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        Self { w, h, px }
    }

    /// Adds `rgb` × `v` (0–1) at a pixel, saturating.
    fn add(&mut self, x: usize, y: usize, rgb: [f32; 3], v: f32) {
        if x >= self.w || y >= self.h {
            return;
        }
        let i = (y * self.w + x) * 4;
        for (c, &k) in rgb.iter().enumerate() {
            let slot = &mut self.px[i + 2 - c];
            *slot = (f32::from(*slot) + k * v * 255.0).min(255.0) as u8;
        }
    }

    /// A graticule line's pixel: grey, under the trace.
    fn mark(&mut self, x: usize, y: usize, grey: u8) {
        if x >= self.w || y >= self.h {
            return;
        }
        let i = (y * self.w + x) * 4;
        for c in 0..3 {
            self.px[i + c] = self.px[i + c].max(grey);
        }
    }

    fn hline(&mut self, y: usize, x0: usize, x1: usize, grey: u8) {
        for x in x0..x1.min(self.w) {
            self.mark(x, y, grey);
        }
    }
}

const GRID: u8 = 48;
const WHITE: [f32; 3] = [0.92, 0.92, 0.92];
const RED: [f32; 3] = [1.0, 0.25, 0.25];
const GREEN: [f32; 3] = [0.25, 1.0, 0.35];
const BLUE: [f32; 3] = [0.3, 0.5, 1.0];

/// The levels' lines of a waveform or parade (0, 25, 50, 75, 100%) in the
/// band from `x0` to `x1`.
fn level_lines(c: &mut Canvas, x0: usize, x1: usize) {
    for k in 0..=4 {
        let y = level_y(c.h, k * 64 - usize::from(k == 4));
        c.hline(y, x0, x1, if k == 0 || k == 4 { GRID + 16 } else { GRID });
    }
}

/// The row of level `l` (0–255) in a scope `h` high.
fn level_y(h: usize, l: usize) -> usize {
    let top = MARGIN.min(h / 4);
    let span = h.saturating_sub(2 * top + 1).max(1);
    top + span - (l.min(255) * span) / 255
}

/// Room above 100% and below 0% (pixels): super-whites and blacks show.
pub const MARGIN: usize = 6;

/// One channel's (or luma's) trace over a band of the canvas. Each sample
/// lands somewhere within its 8-bit level's stretch (a fixed scatter), so
/// levels don't draw as stripes with gaps between.
fn trace(c: &mut Canvas, s: &Samples, (x0, x1): (usize, usize), value: impl Fn([u8; 3]) -> f32, color: [f32; 3]) {
    let cols = s.width.max(1);
    let rows = c.h;
    let mut counts = vec![0u32; cols * rows];
    let top = MARGIN.min(rows / 4) as f32;
    let span = rows.saturating_sub(2 * MARGIN.min(rows / 4) + 1).max(1) as f32;
    for (i, p) in s.rgb.iter().enumerate() {
        let scatter = ((i as u32).wrapping_mul(2_654_435_761) >> 16) as f32 / 65_536.0 - 0.5;
        let v = (value(*p) + scatter).clamp(0.0, 255.0);
        let y = (top + span - v * span / 255.0).round() as usize;
        counts[(i % cols) * rows + y.min(rows - 1)] += 1;
    }
    let band = x1.saturating_sub(x0).max(1);
    // As many samples in a column as rows would be one each, a faint line.
    let per = s.height.max(1) as f32 / rows as f32 * 255.0 / span;
    for x in 0..band {
        let col = x * cols / band;
        for y in 0..rows {
            let n = counts[col * rows + y];
            if n > 0 {
                let v = ((n as f32 / per) * 0.12).sqrt().min(1.0);
                c.add(x0 + x, y, color, v);
            }
        }
    }
}

fn waveform(s: &Samples, w: usize, h: usize) -> Canvas {
    let mut c = Canvas::new(w, h);
    level_lines(&mut c, 0, w);
    trace(&mut c, s, (0, w), luma, WHITE);
    c
}

fn parade(s: &Samples, w: usize, h: usize) -> Canvas {
    let mut c = Canvas::new(w, h);
    let gap = (w / 60).max(2);
    let band = (w.saturating_sub(2 * gap)) / 3;
    for (k, color) in [RED, GREEN, BLUE].into_iter().enumerate() {
        let x0 = k * (band + gap);
        level_lines(&mut c, x0, x0 + band);
        trace(&mut c, s, (x0, x0 + band), |p| f32::from(p[k]), color);
    }
    c
}

/// Rec. 709 Cb, Cr of gamma-encoded RGB (each −0.5…0.5).
fn chroma([r, g, b]: [f32; 3]) -> (f32, f32) {
    let cb = -0.1146 * r - 0.3854 * g + 0.5 * b;
    let cr = 0.5 * r - 0.4542 * g - 0.0458 * b;
    (cb, cr)
}

fn vectorscope(s: &Samples, w: usize, h: usize) -> Canvas {
    let mut c = Canvas::new(w, h);
    let side = w.min(h).max(8);
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    // Cb/Cr ±0.5 fill the circle, with a little room round it.
    let radius = side as f32 * 0.46;
    let at = |cb: f32, cr: f32| (cx + cb * 2.0 * radius, cy - cr * 2.0 * radius);
    // Graticule: the circle, the axes, 75% color targets, the skin tone line.
    let steps = (radius * 7.0) as usize;
    for i in 0..steps {
        let a = i as f32 / steps as f32 * std::f32::consts::TAU;
        c.mark((cx + radius * a.cos()) as usize, (cy + radius * a.sin()) as usize, GRID + 16);
    }
    for i in 0..(2.0 * radius) as usize {
        let d = i as f32 - radius;
        c.mark((cx + d) as usize, cy as usize, GRID);
        c.mark(cx as usize, (cy + d) as usize, GRID);
    }
    let skin = chroma([0.80, 0.55, 0.45]);
    let len = (skin.0 * skin.0 + skin.1 * skin.1).sqrt();
    for i in 0..radius as usize {
        let t = i as f32 / radius / 2.0 / len;
        let (x, y) = at(skin.0 * t, skin.1 * t);
        c.mark(x as usize, y as usize, GRID + 24);
    }
    let box_half = (side / 60).max(2) as isize;
    for rgb in
        [[0.75, 0.0, 0.0], [0.75, 0.75, 0.0], [0.0, 0.75, 0.0], [0.0, 0.75, 0.75], [0.0, 0.0, 0.75], [0.75, 0.0, 0.75]]
    {
        let (cb, cr) = chroma(rgb);
        let (x, y) = at(cb, cr);
        for d in -box_half..=box_half {
            for (dx, dy) in [(d, -box_half), (d, box_half), (-box_half, d), (box_half, d)] {
                c.mark((x as isize + dx).max(0) as usize, (y as isize + dy).max(0) as usize, GRID + 40);
            }
        }
    }
    // The trace: each pixel where its chroma falls, tinted a little by its own color.
    let mut counts = vec![0u32; w * h];
    let mut tint = vec![[0f32; 3]; w * h];
    for p in &s.rgb {
        let rgb = p.map(|v| f32::from(v) / 255.0);
        let (cb, cr) = chroma(rgb);
        let (x, y) = at(cb, cr);
        if x >= 0.0 && y >= 0.0 && (x as usize) < w && (y as usize) < h {
            let i = y as usize * w + x as usize;
            counts[i] += 1;
            for k in 0..3 {
                tint[i][k] += rgb[k];
            }
        }
    }
    let total = s.rgb.len().max(1) as f32;
    let k = (side * side) as f32 / total * 0.6;
    for (i, &n) in counts.iter().enumerate() {
        if n > 0 {
            let v = (n as f32 * k).sqrt().min(1.0);
            let own = tint[i].map(|t| t / n as f32);
            let top = own.iter().cloned().fold(0.0f32, f32::max).max(1e-3);
            // Mostly white, a fifth the pixel's own hue.
            let color = [0, 1, 2].map(|j| 0.8 * WHITE[j] + 0.2 * own[j] / top);
            c.add(i % w, i / w, color, v);
        }
    }
    c
}

fn histogram(s: &Samples, w: usize, h: usize) -> Canvas {
    let mut c = Canvas::new(w, h);
    let mut bins = [[0u32; 256]; 4];
    for p in &s.rgb {
        for k in 0..3 {
            bins[k][usize::from(p[k])] += 1;
        }
        bins[3][(luma(*p) + 0.5) as usize % 256] += 1;
    }
    // Square-root heights, scaled to the tallest bin short of the ends
    // (clipped blacks or whites would flatten the rest; those stand out of
    // the top): a dark picture's few bright pixels still show.
    let top = (bins.iter().flat_map(|b| b[1..255].iter()).copied().max().unwrap_or(1).max(1) as f32).sqrt();
    for k in 0..=4 {
        let x = (k * (w - 1)) / 4;
        for y in 0..h {
            c.mark(x, y, GRID);
        }
    }
    let height = h.saturating_sub(MARGIN) as f32;
    for x in 0..w {
        let bin = x * 256 / w.max(1);
        for (k, color) in [RED, GREEN, BLUE].into_iter().enumerate() {
            let bar = (((bins[k][bin] as f32).sqrt() / top) * height).min(height) as usize;
            for y in h - bar..h {
                c.add(x, y, color, 0.45);
            }
        }
        // Luma as a line along its top.
        let bar = (((bins[3][bin] as f32).sqrt() / top) * height).min(height) as usize;
        let y = h.saturating_sub(bar.max(1));
        c.add(x, y, WHITE, 0.9);
    }
    c
}

/// Draws scope `kind` of `s` at `w`×`h` pixels, BGRA.
pub fn render(kind: ScopeKind, s: &Samples, w: usize, h: usize) -> Vec<u8> {
    let (w, h) = (w.clamp(16, 4096), h.clamp(16, 4096));
    let c = match kind {
        ScopeKind::Waveform => waveform(s, w, h),
        ScopeKind::Parade => parade(s, w, h),
        ScopeKind::Vectorscope => vectorscope(s, w, h),
        ScopeKind::Histogram => histogram(s, w, h),
    };
    c.px
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(rgb: [u8; 3]) -> Samples {
        Samples { width: 64, height: 36, rgb: vec![rgb; 64 * 36] }
    }

    fn lit(px: &[u8], w: usize, x: usize, y: usize) -> u8 {
        let i = (y * w + x) * 4;
        px[i].max(px[i + 1]).max(px[i + 2])
    }

    #[test]
    fn a_grey_picture_is_one_line_at_its_level() {
        let (w, h) = (200, 140);
        let px = render(ScopeKind::Waveform, &flat([128, 128, 128]), w, h);
        let y = level_y(h, 128);
        let best = (y - 1..=y + 1).map(|y| lit(&px, w, 100, y)).max().unwrap_or(0);
        assert!(best > 200, "{:?}", (y - 2..=y + 2).map(|y| lit(&px, w, 100, y)).collect::<Vec<_>>());
        // Nothing (but the graticule) elsewhere.
        assert!(lit(&px, w, 100, level_y(h, 200)) < 80);
        // White sits on 100%, black on 0%.
        assert_eq!(level_y(h, 255), MARGIN);
        assert_eq!(level_y(h, 0), h - MARGIN - 1);
    }

    #[test]
    fn the_parade_splits_the_channels() {
        let (w, h) = (300, 100);
        let px = render(ScopeKind::Parade, &flat([255, 0, 0]), w, h);
        // Red at 100% in the first band, green and blue at 0% in theirs.
        let i = (level_y(h, 255) * w + 40) * 4;
        assert!(px[i + 2] > 200 && px[i + 1] < 160, "red over the grid line");
        let i = (level_y(h, 0) * w + 150) * 4;
        assert!(px[i + 1] > 200);
    }

    #[test]
    fn grey_sits_in_the_middle_of_the_vectorscope_and_red_toward_its_target() {
        let (w, h) = (200, 200);
        let px = render(ScopeKind::Vectorscope, &flat([128, 128, 128]), w, h);
        assert!(lit(&px, w, 100, 100) > 200);
        let (cb, cr) = chroma([0.75, 0.0, 0.0]);
        assert!(cb < 0.0 && cr > 0.3, "red lies up and to the left");
        let px = render(ScopeKind::Vectorscope, &flat([191, 0, 0]), w, h);
        let r = 200.0 * 0.46;
        let (x, y) = (100.0 + cb * 2.0 * r, 100.0 - cr * 2.0 * r);
        assert!(lit(&px, w, x as usize, y as usize) > 200);
    }

    #[test]
    fn sampling_skips_the_pad_and_keeps_the_look_out_when_none() {
        // 4×2 picture with a 1 px pad in a 6×4 buffer: the padding is blue.
        let (stride, pad) = (6, 1);
        let mut bgra = vec![0u8; stride * 4 * 4];
        for p in bgra.as_chunks_mut::<4>().0 {
            p.copy_from_slice(&[255, 0, 0, 255]);
        }
        for y in 1..3 {
            for x in 1..5 {
                let i = (y * stride + x) * 4;
                bgra[i..i + 4].copy_from_slice(&[0, 0, 200, 255]);
            }
        }
        let s = sample(&bgra, stride, (4, 2), pad, None);
        assert_eq!((s.width, s.height), (4, 2));
        assert!(s.rgb.iter().all(|p| *p == [200, 0, 0]));
    }
}
