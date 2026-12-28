//! Colour by tone: the average colour of a picture's shadows, midtones and
//! highlights, for the barcodes that show a grade (split toning, orange and
//! teal, a colour cast). The average colour of a whole frame hides these:
//! warm highlights and cool shadows average to grey.

/// Shadows, midtones, highlights.
pub(crate) const BANDS: usize = 3;
/// Luma (BT.709, 8 bit) where midtones start and highlights start.
const SPLITS: [f32; 2] = [77.0, 179.0];
/// Near black and clipped white carry no colour.
const USABLE: std::ops::RangeInclusive<f32> = 10.0..=245.0;
/// A band with fewer of the frame's pixels than this shows nothing.
const MIN_SHARE: f64 = 0.005;
/// How much the tints are strengthened to be seen (a grade moves colours a
/// little: 10 of 255 is already a clear tint).
const GAIN: f32 = 4.0;
/// Tints this small (of 255) are left out: compressing and converting the
/// samples leaves about that much on grey, and they would show strengthened.
const DEAD_ZONE: f32 = 2.0;
/// Orange as skin and warm light are graded towards, in (Cb, Cr) of 8-bit
/// BT.709 (B − Y, R − Y), normalised (135°).
const ORANGE: [f32; 2] = [-std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2];
/// Teal as shadows and walls are graded towards (−75°): not orange's
/// opposite, which is blue (jeans, sky, painted lines are no grade).
const TEAL: [f32; 2] = [0.2588, -0.9659];
/// How far a single pixel may stray from grey by noise.
const PIXEL_NOISE: f32 = 3.0;
/// A grade tints what would be grey; strongly coloured things (a red
/// carpet, a wooden floor, jeans) are what was filmed. Only pixels this
/// near grey count for orange and teal.
const GRADED_CHROMA: f32 = 40.0;
/// A pixel counts as orange or teal as much as its hue lies near it:
/// cos^HUE_POWER of the angle between, nothing past `HUE_NEAR` (45°).
const HUE_POWER: i32 = 6;
const HUE_NEAR: f32 = 0.7;
/// How much a colour contrast's two colours are strengthened to be seen
/// (they lie a standard deviation either side of the frame's mean colour).
const CONTRAST_GAIN: f32 = 2.0;

/// A frame's colour away from grey, summed per level of luma, so its bands
/// can be cut at fixed levels (what is shown) or at the frame's own thirds
/// (orange and teal, which a dark frame has in its midtones and shadows).
#[derive(Clone, Debug)]
pub(crate) struct ToneBands {
    count: [u64; 256],
    /// Sums of B − Y and R − Y.
    chroma: [[f64; 2]; 256],
    pixels: u64,
    /// Sums of how orange and how teal the pixels near grey are (see
    /// `GRADED_CHROMA`, `HUE_POWER`).
    orange: f64,
    teal: f64,
    /// Per level of luma, the pixels near grey and their B − Y, R − Y sums.
    graded_count: [u64; 256],
    graded: [[f64; 2]; 256],
    /// Over the usable pixels: their count, sums of B − Y and R − Y, and of
    /// their squares and product (the colours' spread, `contrast`).
    spread: [f64; 6],
}

impl Default for ToneBands {
    fn default() -> Self {
        Self {
            count: [0; 256],
            chroma: [[0.0; 2]; 256],
            pixels: 0,
            orange: 0.0,
            teal: 0.0,
            graded_count: [0; 256],
            graded: [[0.0; 2]; 256],
            spread: [0.0; 6],
        }
    }
}

fn luma([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

impl ToneBands {
    pub(crate) fn add(&mut self, [r, g, b]: [u8; 3]) {
        self.pixels += 1;
        let rgb = [f32::from(r), f32::from(g), f32::from(b)];
        let y = luma(rgb);
        if !USABLE.contains(&y) {
            return;
        }
        let level = y as usize;
        self.count[level] += 1;
        self.chroma[level][0] += f64::from(rgb[2] - y);
        self.chroma[level][1] += f64::from(rgb[0] - y);
        let (cb, cr) = (rgb[2] - y, rgb[0] - y);
        let (b, r) = (f64::from(cb), f64::from(cr));
        for (sum, v) in self.spread.iter_mut().zip([1.0, b, r, b * b, r * r, b * r]) {
            *sum += v;
        }
        let length = cb.hypot(cr);
        if length > GRADED_CHROMA {
            return;
        }
        self.graded_count[level] += 1;
        self.graded[level][0] += f64::from(cb);
        self.graded[level][1] += f64::from(cr);
        if length <= PIXEL_NOISE {
            return;
        }
        for (direction, sum) in [(ORANGE, &mut self.orange), (TEAL, &mut self.teal)] {
            let near = (cb * direction[0] + cr * direction[1]) / length;
            if near > HUE_NEAR {
                *sum += f64::from((length - PIXEL_NOISE) * near.powi(HUE_POWER));
            }
        }
    }

    /// The mean (B − Y, R − Y) of the levels in `levels`, if enough of the
    /// frame is there.
    fn mean_of(&self, levels: std::ops::Range<usize>) -> Option<[f32; 2]> {
        let n: u64 = self.count[levels.clone()].iter().sum();
        let (cb, cr) = self.chroma[levels].iter().fold((0.0, 0.0), |(b, r), [cb, cr]| (b + cb, r + cr));
        (n > 0 && n as f64 >= self.pixels as f64 * MIN_SHARE)
            .then(|| without_noise([(cb / n as f64) as f32, (cr / n as f64) as f32]))
    }

    /// A band's mean, cut at the fixed levels.
    fn mean(&self, band: usize) -> Option<[f32; 2]> {
        let edges = [0, SPLITS[0] as usize, SPLITS[1] as usize, 256];
        self.mean_of(edges[band]..edges[band + 1])
    }

    /// The colour shown for a band: grey at a lightness of its own, tinted
    /// by its mean colour strengthened (`None`: too little of the frame).
    pub(crate) fn band_color(&self, band: usize) -> Option<[u8; 3]> {
        let lightness = [64.0, 128.0, 192.0][band];
        self.mean(band).map(|c| tinted(lightness, c))
    }

    /// Rows top to bottom (highlights at the top) for a column `height` high.
    pub(crate) fn rows(&self, height: usize) -> Vec<Option<[u8; 3]>> {
        let colors: Vec<_> = (0..BANDS).rev().map(|band| self.band_color(band)).collect();
        (0..height).map(|y| colors[(y * BANDS / height.max(1)).min(BANDS - 1)]).collect()
    }

    /// How strongly the frame has the orange and teal look, 0–255: the more
    /// of two measures. Orange and teal side by side at any brightness (warm
    /// faces and walls next to teal walls and clothes): how orange and how
    /// teal the frame is on average, their geometric mean, so a frame needs
    /// both (all warm or all cool is 0). And split toning: its usable pixels
    /// cut into thirds by their own luma, a lighter third orange over a
    /// darker one teal (the weaker of the two), so a dark frame with warm
    /// midtones over teal shadows counts too.
    pub(crate) fn orange_teal(&self) -> u8 {
        let usable: u64 = self.count.iter().sum();
        let side_by_side =
            if usable == 0 { 0.0 } else { (self.orange * self.teal).sqrt() as f32 / usable as f32 * 45.0 };
        side_by_side.max(self.toned_orange_teal()).clamp(0.0, 255.0).round() as u8
    }

    fn toned_orange_teal(&self) -> f32 {
        let total: u64 = self.count.iter().sum();
        if total == 0 {
            return 0.0;
        }
        let mut edges = vec![0usize];
        let mut seen = 0;
        for (level, n) in self.count.iter().enumerate() {
            seen += n;
            if edges.len() < BANDS && seen * BANDS as u64 >= total * edges.len() as u64 {
                edges.push(level + 1);
            }
        }
        edges.push(256);
        // The mean tint of each third's pixels near grey.
        let tints: Vec<_> = edges
            .windows(2)
            .map(|w| {
                let n: u64 = self.graded_count[w[0]..w[1]].iter().sum();
                let (cb, cr) = self.graded[w[0]..w[1]].iter().fold((0.0, 0.0), |(b, r), [cb, cr]| (b + cb, r + cr));
                (n > 0 && n as f64 >= self.pixels as f64 * MIN_SHARE)
                    .then(|| without_noise([(cb / n as f64) as f32, (cr / n as f64) as f32]))
            })
            .collect();
        let toward = |[cb, cr]: [f32; 2], d: [f32; 2]| cb * d[0] + cr * d[1];
        let mut split = 0.0_f32;
        for (i, dark) in tints.iter().enumerate() {
            for light in &tints[i + 1..] {
                if let (Some(dark), Some(light)) = (dark, light) {
                    // Both ends must lean their way: warm over neutral is no
                    // orange and teal.
                    split = split.max(2.0 * toward(*light, ORANGE).min(toward(*dark, TEAL)));
                }
            }
        }
        split * 5.0
    }

    /// The colour the midtones lean to, strengthened, on a mid grey.
    pub(crate) fn cast(&self) -> [u8; 3] {
        tinted(128.0, self.mean(1).unwrap_or_default())
    }

    /// The frame's colour contrast: the direction its colours differ most
    /// in (the main axis of their spread, by area), and the colours a
    /// standard deviation either side of their mean along it, warmer first,
    /// strengthened on a mid grey. How far apart the two are is how strong
    /// the contrast is: a frame of one colour gives that colour twice, of
    /// red next to green a red and a green. Noise is taken off the spread.
    pub(crate) fn contrast(&self) -> [[u8; 3]; 2] {
        let [n, b, r, bb, rr, br] = self.spread;
        if n < 1.0 || n < self.pixels as f64 * MIN_SHARE {
            return [[128; 3]; 2];
        }
        let (mb, mr) = (b / n, r / n);
        let (vbb, vrr, vbr) = (bb / n - mb * mb, rr / n - mr * mr, br / n - mb * mr);
        let half = (vbb - vrr) / 2.0;
        let largest = (vbb + vrr) / 2.0 + (half * half + vbr * vbr).sqrt();
        let axis = if vbr.abs() > 1e-9 {
            [largest - vrr, vbr]
        } else if vbb >= vrr {
            [1.0, 0.0]
        } else {
            [0.0, 1.0]
        };
        let length = axis[0].hypot(axis[1]).max(1e-9);
        let noise = f64::from(PIXEL_NOISE * PIXEL_NOISE);
        let deviation = (largest - noise).max(0.0).sqrt();
        let end = |sign: f64| {
            [(mb + sign * deviation * axis[0] / length) as f32, (mr + sign * deviation * axis[1] / length) as f32]
        };
        let (mut warm, mut cool) = (end(1.0), end(-1.0));
        let warmth = |[cb, cr]: [f32; 2]| cr - cb;
        if warmth(warm) < warmth(cool) {
            std::mem::swap(&mut warm, &mut cool);
        }
        let shown = |[cb, cr]: [f32; 2]| tinted(128.0, [cb * CONTRAST_GAIN / GAIN, cr * CONTRAST_GAIN / GAIN]);
        [shown(warm), shown(cool)]
    }
}

/// A tint shortened by `DEAD_ZONE`.
fn without_noise([cb, cr]: [f32; 2]) -> [f32; 2] {
    let length = cb.hypot(cr);
    if length <= DEAD_ZONE {
        return [0.0, 0.0];
    }
    let keep = (length - DEAD_ZONE) / length;
    [cb * keep, cr * keep]
}

/// Grey `y` tinted by (B − Y, R − Y) × GAIN, the tint shortened to stay in
/// range (keeping its hue).
fn tinted(y: f32, [cb, cr]: [f32; 2]) -> [u8; 3] {
    let (db, dr) = (cb * GAIN, cr * GAIN);
    let dg = -(0.2126 * dr + 0.0722 * db) / 0.7152;
    let mut scale = 1.0_f32;
    for d in [dr, dg, db] {
        if d > 0.0 {
            scale = scale.min((255.0 - y) / d);
        } else if d < 0.0 {
            scale = scale.min(y / -d);
        }
    }
    let channel = |d: f32| (y + d * scale).clamp(0.0, 255.0).round() as u8;
    [channel(dr), channel(dg), channel(db)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(pixels: &[([u8; 3], usize)]) -> ToneBands {
        let mut bands = ToneBands::default();
        for &(p, n) in pixels {
            for _ in 0..n {
                bands.add(p);
            }
        }
        bands
    }

    fn apart([a, b]: [[u8; 3]; 2]) -> u8 {
        (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap()
    }

    #[test]
    fn colour_contrast_is_how_far_apart_the_colours_are() {
        // Grey, and one colour all over: no contrast (that colour twice).
        assert_eq!(frame(&[([128, 128, 128], 20)]).contrast(), [[128; 3]; 2]);
        let orange = frame(&[([200, 130, 80], 20)]).contrast();
        assert_eq!(apart(orange), 0);
        assert!(orange[0][0] > orange[0][2], "{orange:?}");
        // Red next to green: the warm one on top, far apart.
        let red_green = frame(&[([180, 60, 60], 10), ([60, 150, 60], 10)]).contrast();
        assert!(red_green[0][0] > red_green[0][1] && red_green[1][1] > red_green[1][0], "{red_green:?}");
        // Orange next to teal, the same way round.
        let orange_teal = frame(&[([200, 130, 80], 10), ([60, 120, 130], 10)]).contrast();
        assert!(orange_teal[0][0] > orange_teal[1][0] && orange_teal[1][2] > orange_teal[0][2], "{orange_teal:?}");
        // Faint colours apart are a weaker contrast; a small patch weaker too.
        let faint = frame(&[([140, 120, 115], 10), ([115, 125, 135], 10)]).contrast();
        let patch = frame(&[([180, 60, 60], 1), ([60, 150, 60], 1), ([128, 128, 128], 18)]).contrast();
        assert!(apart(faint) < apart(red_green) && apart(patch) < apart(red_green));
        assert!(apart(faint) > 0 && apart(patch) > 0);
        // Noise on grey is no contrast.
        let noise = frame(&[([129, 127, 128], 10), ([127, 129, 128], 10)]).contrast();
        assert_eq!(apart(noise), 0);
    }

    #[test]
    fn grey_frames_show_grey_bands_and_no_split() {
        let bands = frame(&[([40, 40, 40], 10), ([128, 128, 128], 10), ([220, 220, 220], 10)]);
        assert_eq!(bands.band_color(0), Some([64, 64, 64]));
        assert_eq!(bands.band_color(2), Some([192, 192, 192]));
        assert_eq!(bands.orange_teal(), 0);
        assert_eq!(bands.cast(), [128, 128, 128]);
        // A trace of colour on grey (compression) is still grey.
        let nearly = frame(&[([129, 128, 130], 10)]);
        assert_eq!(nearly.cast(), [128, 128, 128]);
    }

    #[test]
    fn orange_highlights_over_teal_shadows_are_found() {
        // Warm highlights, cool shadows: a typical orange and teal grade.
        let graded = frame(&[([30, 60, 70], 10), ([128, 128, 128], 10), ([225, 200, 180], 10)]);
        let [r, _, b] = graded.band_color(2).unwrap();
        assert!(r > b, "highlights warm");
        let [r, _, b] = graded.band_color(0).unwrap();
        assert!(b > r, "shadows cool");
        assert!(graded.orange_teal() > 100, "{}", graded.orange_teal());
        // The other way round is no orange and teal.
        let reversed = frame(&[([70, 60, 30], 10), ([235, 210, 240], 10)]);
        assert_eq!(reversed.orange_teal(), 0);
        // A dark frame: warm faces in the midtones, teal shadows, no highlights.
        let dark = frame(&[([15, 35, 40], 20), ([30, 55, 62], 20), ([115, 88, 68], 20)]);
        assert!(dark.orange_teal() > 100, "{}", dark.orange_teal());
        // Orange and teal side by side at the same brightness.
        let side = frame(&[([170, 140, 115], 30), ([110, 150, 150], 15), ([140, 140, 140], 55)]);
        assert!(side.orange_teal() > 100, "{}", side.orange_teal());
        // All warm: no teal, no orange and teal.
        let warm = frame(&[([170, 140, 115], 30), ([140, 140, 140], 70)]);
        assert_eq!(warm.orange_teal(), 0);
    }

    /// Real frames, when given: NAVP_TONE_GRADED and NAVP_TONE_NEUTRAL name
    /// pictures (a graded orange and teal frame, a neutral one).
    #[test]
    fn real_frames_tell_a_grade_from_coloured_things() {
        let (Some(graded), Some(neutral)) =
            (std::env::var_os("NAVP_TONE_GRADED"), std::env::var_os("NAVP_TONE_NEUTRAL"))
        else {
            return;
        };
        let score = |path: std::ffi::OsString| {
            let image = image::open(path).unwrap().to_rgb8();
            let mut bands = ToneBands::default();
            // Leave out the player's bars under the picture.
            for y in 0..image.height() * 85 / 100 {
                for x in 0..image.width() {
                    bands.add(image.get_pixel(x, y).0);
                }
            }
            (bands.orange_teal(), bands.toned_orange_teal())
        };
        let (graded, neutral) = (score(graded), score(neutral));
        eprintln!("graded {graded:?}, neutral {neutral:?}");
        assert!(graded.0 > 150 && neutral.0 < 90);
    }

    #[test]
    fn a_band_without_pixels_shows_nothing_and_rows_put_highlights_on_top() {
        let bands = frame(&[([220, 200, 200], 10)]);
        assert_eq!(bands.band_color(0), None);
        let rows = bands.rows(6);
        assert!(rows[0].is_some() && rows[1].is_some());
        assert!(rows[4].is_none() && rows[5].is_none());
    }

    #[test]
    fn strong_tints_keep_their_hue_in_range() {
        let [r, g, b] = tinted(192.0, [-60.0, 60.0]);
        assert!(r >= g && g >= b, "{r} {g} {b}");
    }
}
