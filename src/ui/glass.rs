//! Frosted glass under the fullscreen controls, after Vista's and Windows
//! 7's Aero glass: a small copy of the picture with a Gaussian blur, which
//! the GPU stretches back over it, soft diagonal streaks of light over it,
//! and an edge of light along its top (`picture::paint_glass`).

/// A made glass, and what it was made from: the picture, and what lies
/// beneath it where it is transparent.
pub type Made = (std::sync::Arc<gpui::RenderImage>, (gpui::ImageId, Option<Under>));

/// What is drawn beneath a transparent picture (`picture::paint_backdrop`),
/// as the glass must see it: its two colours (`alpha::backdrop_colours`,
/// RGB) and, for a checkerboard, its squares' side in the picture's pixels
/// (0: a plain colour). The squares start at the picture's corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Under {
    pub colours: ([u8; 3], [u8; 3]),
    pub square: f32,
}

impl Under {
    /// Its colour at the picture's pixel (`x`, `y`), in the picture's
    /// channel order (BGR).
    fn at(&self, x: u32, y: u32) -> [f32; 3] {
        let (a, b) = self.colours;
        let c = if self.square > 0. && ((x as f32 / self.square) as u32 + (y as f32 / self.square) as u32) % 2 == 1 {
            b
        } else {
            a
        };
        [c[2] as f32, c[1] as f32, c[0] as f32]
    }
}

/// The copy is about this many times smaller than the picture.
const SHRINK: u32 = 8;
/// Its width is kept within these.
const MIN_W: u32 = 16;
const MAX_W: u32 = 480;
/// Samples taken across each of its pixels' blocks, each way: enough for an
/// even average, far fewer than every pixel (a 4K picture is 8 million).
const SAMPLES: u32 = 4;
/// The blur's spread, in pixels of the copy (each is about [`SHRINK`] of
/// the picture's), and how far its kernel reaches.
const SIGMA: f32 = 2.2;
const RADIUS: i32 = 6;
/// A border of the copy's edge pixels, repeated, around it: stretched, its
/// edges would otherwise be mixed with what is beyond them (dark, and
/// flickering as the picture changes). It is drawn that much larger,
/// clipped to the picture, as the frames are.
pub const PAD: u32 = 2;
/// How far below the top of the fullscreen controls' area (where their fade
/// begins, [`FADE_ROOM`] above the bar itself) the glass begins, in logical
/// pixels: a little above the bar, which [`ABOVE_BAR`] says by how much.
pub const ABOVE_BAR: f32 = 4.;
pub const FADE_ROOM: f32 = 40.;
pub const TOP: f32 = FADE_ROOM - ABOVE_BAR;
/// The glass is darkened by this much (0 to 1), so the controls read well.
pub const DARKEN: f32 = 0.7;
/// The most it can be darkened (Preferences): fully dark would hide it.
pub const DARKEN_MOST: f32 = 0.95;
/// The glass's edge, as colours 0xRRGGBBAA (the last two digits are how
/// opaque: 00 none, ff whole): a dark line just above it, a line of light
/// on it, and a sheen under that, fading out over `EDGE_SHEEN_HEIGHT` px.
pub const EDGE_SHADOW: u32 = 0x00000030;
pub const EDGE_LIGHT: u32 = 0xffffff59;
pub const EDGE_SHEEN: u32 = 0xffffff1a;
pub const EDGE_SHEEN_HEIGHT: f32 = 14.;
/// The streaks' picture is this many times smaller than the glass it covers.
pub const STREAKS_SHRINK: f32 = 4.;

/// The blurred copy of a `w`×`h` picture in `pixels` (BGRA), which has a
/// border of `pad` repeated pixels around it. A transparent picture
/// (straight alpha) is laid over what is drawn beneath it (`under`) before
/// it is blurred, as it is seen. The copy has a border of [`PAD`] repeated
/// pixels; the size returned includes it. `None` for an empty picture.
pub fn blurred(pixels: &[u8], w: u32, h: u32, pad: u32, under: Option<Under>) -> Option<(Vec<u8>, u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    let stride = (w + 2 * pad) as usize * 4;
    if pixels.len() < stride * (h + 2 * pad) as usize {
        return None;
    }
    let tw = (w / SHRINK).clamp(MIN_W.min(w), MAX_W.min(w));
    let th = ((h as u64 * tw as u64 / w as u64) as u32).max(1);
    // The average of each block (sampled), as floats for the blur.
    let mut small = vec![[0f32; 3]; (tw * th) as usize];
    for ty in 0..th {
        for tx in 0..tw {
            let mut sum = [0f32; 3];
            for sy in 0..SAMPLES {
                let y = ((ty * SAMPLES + sy) as u64 * h as u64 / (th * SAMPLES) as u64) as u32;
                let row = (y + pad) as usize * stride;
                for sx in 0..SAMPLES {
                    let x = ((tx * SAMPLES + sx) as u64 * w as u64 / (tw * SAMPLES) as u64) as u32;
                    let i = row + (x + pad) as usize * 4;
                    match under {
                        // Over what is beneath it, as it is seen.
                        Some(under) => {
                            let alpha = pixels[i + 3] as f32 / 255.;
                            let beneath = under.at(x, y);
                            for c in 0..3 {
                                sum[c] += pixels[i + c] as f32 * alpha + beneath[c] * (1. - alpha);
                            }
                        }
                        None => {
                            for c in 0..3 {
                                sum[c] += pixels[i + c] as f32;
                            }
                        }
                    }
                }
            }
            small[(ty * tw + tx) as usize] = sum.map(|s| s / (SAMPLES * SAMPLES) as f32);
        }
    }
    let small = gaussian(&small, tw, th);
    let (pw, ph) = (tw + 2 * PAD, th + 2 * PAD);
    let mut out = vec![0u8; (pw * ph * 4) as usize];
    for y in 0..ph {
        let sy = y.saturating_sub(PAD).min(th - 1);
        for x in 0..pw {
            let sx = x.saturating_sub(PAD).min(tw - 1);
            let px = small[(sy * tw + sx) as usize];
            let o = ((y * pw + x) * 4) as usize;
            for c in 0..3 {
                out[o + c] = px[c].round().clamp(0., 255.) as u8;
            }
            out[o + 3] = 255;
        }
    }
    Some((out, pw, ph))
}

/// A Gaussian blur of a `w`×`h` picture, separable (along rows, then
/// columns), edges repeated.
fn gaussian(src: &[[f32; 3]], w: u32, h: u32) -> Vec<[f32; 3]> {
    let kernel: Vec<f32> = (-RADIUS..=RADIUS).map(|i| (-(i * i) as f32 / (2. * SIGMA * SIGMA)).exp()).collect();
    let total: f32 = kernel.iter().sum();
    let kernel: Vec<f32> = kernel.into_iter().map(|k| k / total).collect();
    let (w, h) = (w as i32, h as i32);
    let pass = |src: &[[f32; 3]], along_rows: bool| {
        let mut out = vec![[0f32; 3]; src.len()];
        for y in 0..h {
            for x in 0..w {
                let mut sum = [0f32; 3];
                for (k, weight) in (-RADIUS..=RADIUS).zip(&kernel) {
                    let (sx, sy) = if along_rows { ((x + k).clamp(0, w - 1), y) } else { (x, (y + k).clamp(0, h - 1)) };
                    let px = src[(sy * w + sx) as usize];
                    for c in 0..3 {
                        sum[c] += px[c] * weight;
                    }
                }
                out[(y * w + x) as usize] = sum;
            }
        }
        out
    };
    let rows = pass(src, true);
    pass(&rows, false)
}

/// Aero's streaks of light: soft diagonal bands of white, some broad and
/// faint, some narrow and brighter, leaning about 30° from upright, in a
/// `w`×`h` picture (white, its transparency the light) to stretch over the
/// glass. It doesn't move with the picture, as a reflection on glass.
pub fn streaks(w: u32, h: u32) -> Vec<u8> {
    // Across the bands: where (0 to 1 along the glass's width, measured
    // slantwise), how wide and how bright each is.
    const BANDS: [(f32, f32, f32); 6] = [
        (0.08, 0.05, 0.07),
        (0.16, 0.012, 0.10),
        (0.34, 0.09, 0.05),
        (0.58, 0.02, 0.09),
        (0.66, 0.06, 0.06),
        (0.9, 0.015, 0.08),
    ];
    let (w, h) = (w.max(1), h.max(1));
    let slant = 0.58; // tan 30°: how far the bands move sideways per height
    let aspect = h as f32 / w as f32;
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let (u, v) = ((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
            let across = u + v * aspect * slant;
            let light: f32 =
                BANDS.iter().map(|(at, width, bright)| bright * (-((across - at) / width).powi(2)).exp()).sum();
            // Brightest towards the top, as light falls on glass.
            let alpha = (light * (1.0 - 0.5 * v)).clamp(0., 1.);
            let o = ((y * w + x) * 4) as usize;
            out[o..o + 3].fill(255);
            out[o + 3] = (alpha * 255.).round() as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_is_small_and_keeps_the_pictures_colours_where_they_were() {
        // Left half white, right half black, with a border of 2.
        let (w, h, pad) = (640u32, 360u32, 2u32);
        let stride = (w + 2 * pad) as usize;
        let mut pixels = vec![0u8; stride * (h + 2 * pad) as usize * 4];
        for y in 0..(h + 2 * pad) as usize {
            for x in 0..stride {
                let v = if x < stride / 2 { 255 } else { 0 };
                pixels[(y * stride + x) * 4..][..4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let (out, pw, ph) = blurred(&pixels, w, h, pad, None).unwrap();
        let (tw, th) = (pw - 2 * PAD, ph - 2 * PAD);
        assert_eq!((tw, th), (80, 45));
        let at = |x: u32, y: u32| out[(((y + PAD) * pw + x + PAD) * 4) as usize];
        assert_eq!(at(2, 20), 255, "white stays white away from the edge");
        assert_eq!(at(77, 20), 0, "black stays black");
        let edge = at(40, 20);
        assert!(edge > 20 && edge < 235, "the edge between them is soft: {edge}");
        // Smooth: it falls from white to black without steps.
        let steps: Vec<i32> = (30..50).map(|x| at(x, 20) as i32 - at(x + 1, 20) as i32).collect();
        assert!(steps.iter().all(|s| (0..80).contains(s)), "{steps:?}");
        // Opaque, and the border repeats the edge.
        assert_eq!(out[3], 255);
        assert_eq!(out[((PAD * pw) * 4) as usize], at(0, 0));
        assert!(blurred(&pixels, 0, h, pad, None).is_none());
    }

    #[test]
    fn a_transparent_picture_is_seen_over_what_is_beneath_it() {
        // Wholly transparent (and black where it would show).
        let (w, h) = (320u32, 180u32);
        let pixels = vec![0u8; (w * h * 4) as usize];
        let at = |out: &[u8], pw: u32, x: u32, y: u32| {
            let i = (((y + PAD) * pw + x + PAD) * 4) as usize;
            [out[i], out[i + 1], out[i + 2]]
        };
        // A plain colour (RGB 0x2040c0): the glass is that colour (in BGR).
        let plain = Under { colours: ([0x20, 0x40, 0xc0], [0x20, 0x40, 0xc0]), square: 0. };
        let (out, pw, _) = blurred(&pixels, w, h, 0, Some(plain)).unwrap();
        assert_eq!(at(&out, pw, 20, 10), [0xc0, 0x40, 0x20]);
        // A checkerboard of squares smaller than the copy's pixels: blurred,
        // halfway between its two greys.
        let checker = Under { colours: ([0x99; 3], [0x66; 3]), square: 2. };
        let (out, pw, _) = blurred(&pixels, w, h, 0, Some(checker)).unwrap();
        let grey = at(&out, pw, 20, 10)[0] as i32;
        assert!((grey - 0x80).abs() <= 3, "{grey:#x}");
    }

    #[test]
    fn streaks_are_faint_and_lean() {
        let (w, h) = (400, 60);
        let s = streaks(w, h);
        let alpha = |x: u32, y: u32| s[((y * w + x) * 4 + 3) as usize];
        // Faint: never more than a fifth.
        assert!((0..w * h).all(|i| s[(i * 4 + 3) as usize] <= 51));
        // A band lower down sits further left (it leans).
        let peak = |y: u32| (0..w / 4).max_by_key(|x| alpha(*x, y)).unwrap();
        assert!(peak(h - 1) < peak(0), "{} {}", peak(h - 1), peak(0));
    }
}
