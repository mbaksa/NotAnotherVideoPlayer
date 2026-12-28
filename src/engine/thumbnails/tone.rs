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
/// BT.709 (B − Y, R − Y), normalised; teal is roughly its opposite.
const ORANGE: [f32; 2] = [-0.77, 0.64];

/// Sums per band of a frame's colour away from grey.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ToneBands {
    count: [u64; BANDS],
    /// Sums of B − Y and R − Y.
    chroma: [[f64; 2]; BANDS],
    pixels: u64,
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
        let band = SPLITS.iter().filter(|split| y >= **split).count();
        self.count[band] += 1;
        self.chroma[band][0] += f64::from(rgb[2] - y);
        self.chroma[band][1] += f64::from(rgb[0] - y);
    }

    /// A band's mean (B − Y, R − Y), if enough of the frame is in it.
    fn mean(&self, band: usize) -> Option<[f32; 2]> {
        let n = self.count[band];
        (n > 0 && n as f64 >= self.pixels as f64 * MIN_SHARE).then(|| {
            without_noise([(self.chroma[band][0] / n as f64) as f32, (self.chroma[band][1] / n as f64) as f32])
        })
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

    /// How much warmer (more orange) the highlights are than the shadows,
    /// 0–255; 0 also when they are cooler.
    pub(crate) fn orange_teal(&self) -> u8 {
        let along = |band| self.mean(band).map_or(0.0, |[cb, cr]| cb * ORANGE[0] + cr * ORANGE[1]);
        let split = along(2) - along(0);
        (split * 5.0).clamp(0.0, 255.0).round() as u8
    }

    /// The colour the midtones lean to, strengthened, on a mid grey.
    pub(crate) fn cast(&self) -> [u8; 3] {
        tinted(128.0, self.mean(1).unwrap_or_default())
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
        let graded = frame(&[([30, 60, 70], 10), ([128, 128, 128], 10), ([235, 200, 165], 10)]);
        let [r, _, b] = graded.band_color(2).unwrap();
        assert!(r > b, "highlights warm");
        let [r, _, b] = graded.band_color(0).unwrap();
        assert!(b > r, "shadows cool");
        assert!(graded.orange_teal() > 100, "{}", graded.orange_teal());
        // The other way round is no orange and teal.
        let reversed = frame(&[([70, 60, 30], 10), ([235, 210, 240], 10)]);
        assert_eq!(reversed.orange_teal(), 0);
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
