//! NAVP's own creative looks: computed from a few lines of maths each (no
//! tables bundled), written as .cube files the first time they are used.
//! They take Rec.709 pictures (gamma 2.4, after the color transform) like
//! any creative LUT, so they also go to Resolve as LUTs.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Look {
    Warm,
    Cool,
    TealOrange,
    Film,
    Faded,
    Vintage,
    BleachBypass,
    Vivid,
    BlackAndWhite,
}

/// Bumped when a look's maths changes, so old files aren't used.
const VERSION: u32 = 3;
/// How strong a look is at 100%: its parameters this many times as far
/// from no change as in the look first made (version 1).
const FULL: f64 = 2.5;
/// The intensity (percent) at which a look is as it was first made
/// (version 1's looks, subtle), and the one new looks start at.
pub const DEFAULT_AMOUNT: u8 = 40;
/// Points per side.
const SIZE: usize = 33;

impl Look {
    pub const ALL: [Look; 9] = [
        Look::Warm,
        Look::Cool,
        Look::TealOrange,
        Look::Film,
        Look::Faded,
        Look::Vintage,
        Look::BleachBypass,
        Look::Vivid,
        Look::BlackAndWhite,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Look::Warm => "Warm",
            Look::Cool => "Cool",
            Look::TealOrange => "Teal & Orange",
            Look::Film => "Film",
            Look::Faded => "Faded",
            Look::Vintage => "Vintage",
            Look::BleachBypass => "Bleach Bypass",
            Look::Vivid => "Vivid",
            Look::BlackAndWhite => "Black & White",
        }
    }

    fn id(self) -> String {
        super::color::id(&self)
    }

    /// A display color (gamma 2.4, 0..1) through the look as first made.
    #[cfg(test)]
    pub fn apply(self, d: [f64; 3]) -> [f64; 3] {
        self.apply_at(d, 1.0)
    }

    /// The look at intensity `amount` (percent; [`DEFAULT_AMOUNT`] is
    /// [`Look::apply`]).
    pub fn strength(amount: u8) -> f64 {
        f64::from(amount.min(100)) / 100.0 * FULL
    }

    /// A display color (gamma 2.4, 0..1) through the look at strength `k`
    /// (0: unchanged, 1: as first made): every parameter `k` times as far
    /// from leaving the picture alone.
    pub fn apply_at(self, d: [f64; 3], k: f64) -> [f64; 3] {
        // A parameter whose "no change" is 1 (gains, saturation).
        let x = |v: f64| (1.0 + (v - 1.0) * k).max(0.0);
        // One whose "no change" is 0 (tints, curves), curves at most a full S.
        let c = |v: f64| (v * k).min(1.0);
        let gains = |g: [f64; 3]| g.map(x);
        let out = match self {
            Look::Warm => balance(d, gains([1.07, 1.0, 0.88])),
            Look::Cool => balance(d, gains([0.92, 1.0, 1.10])),
            Look::TealOrange => {
                // Shadows to teal, light (skin) to orange, a little more
                // color and contrast.
                let y = luma(d);
                let (ws, wh) = ((1.0 - y).powi(2) * k, y * y * k);
                let tinted = add(add(d, scale([-0.05, 0.01, 0.045], ws)), scale([0.045, 0.008, -0.05], wh));
                s_curve(saturate(tinted, x(1.12)), c(0.3))
            }
            Look::Film => {
                // A soft S, blacks a little lifted, highlights rolled off and
                // a touch warm, colors a little quieter.
                let s = s_curve(d, c(0.35));
                let s = saturate(s, x(0.9));
                let y = luma(s);
                lift_gain(add(s, scale([0.012, 0.004, -0.014], y * y * k)), 0.025 * k, x(0.97))
            }
            Look::Faded => lift_gain(s_curve(saturate(d, x(0.8)), c(0.1)), 0.07 * k, x(0.93)),
            Look::Vintage => {
                let s = balance(d, gains([1.05, 1.0, 0.86]));
                let s = saturate(s, x(0.72));
                let y = luma(s);
                let s = add(s, scale([-0.01, 0.015, 0.02], (1.0 - y).powi(2) * k));
                lift_gain(s_curve(s, c(0.15)), 0.05 * k, x(0.95))
            }
            Look::BleachBypass => {
                // Color washed out towards a floor, never quite gone: 55% of
                // it left at strength 1 (40%), 38% at 70%, 28% at 100%.
                let left = 0.15 + 0.85 * (-0.755 * k).exp();
                s_curve(saturate(d, left), c(0.6))
            }
            Look::Vivid => s_curve(saturate(d, x(1.3)), c(0.25)),
            Look::BlackAndWhite => {
                // A panchromatic film's response (red a little stronger
                // than the eye's), then contrast; below strength 1 some
                // color is left.
                let l = d.map(to_linear);
                let y = from_linear(0.30 * l[0] + 0.59 * l[1] + 0.11 * l[2]);
                let m = k.min(1.0);
                let grey = [0, 1, 2].map(|i| y * m + d[i] * (1.0 - m));
                s_curve(grey, c(0.3))
            }
        };
        out.map(|c| c.clamp(0.0, 1.0))
    }

    /// The .cube text at intensity `amount`.
    fn cube(self, amount: u8) -> String {
        let k = Self::strength(amount);
        let mut out = String::with_capacity(SIZE * SIZE * SIZE * 26 + 200);
        out.push_str(&format!(
            "TITLE \"NAVP look: {} {amount}%\"\n# Generated by NAVP; for Rec.709 pictures (gamma 2.4).\nLUT_3D_SIZE {SIZE}\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n",
            self.name()
        ));
        let last = (SIZE - 1) as f64;
        for b in 0..SIZE {
            for g in 0..SIZE {
                for r in 0..SIZE {
                    let o = self.apply_at([r as f64 / last, g as f64 / last, b as f64 / last], k);
                    out.push_str(&format!("{:.6} {:.6} {:.6}\n", o[0], o[1], o[2]));
                }
            }
        }
        out
    }

    /// The look's .cube at intensity `amount` in `dir` (NAVP's LUT folder),
    /// written if it isn't there.
    pub fn file(self, dir: &Path, amount: u8) -> anyhow::Result<PathBuf> {
        let amount = amount.min(100);
        let path = dir.join("looks").join(format!("NAVP look {} v{VERSION} {amount}.cube", self.id()));
        if !path.is_file() {
            std::fs::create_dir_all(path.parent().unwrap_or(dir))?;
            let tmp = path.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, self.cube(amount))?;
            std::fs::rename(&tmp, &path)?;
        }
        Ok(path)
    }
}

fn to_linear(c: f64) -> f64 {
    c.max(0.0).powf(2.4)
}

fn from_linear(l: f64) -> f64 {
    l.max(0.0).powf(1.0 / 2.4)
}

/// Rec.709 luminance of a display color, as a display value.
fn luma(d: [f64; 3]) -> f64 {
    let l = d.map(to_linear);
    from_linear(0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2])
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: [f64; 3], k: f64) -> [f64; 3] {
    a.map(|c| c * k)
}

/// White balance in light, keeping the luminance.
fn balance(d: [f64; 3], gains: [f64; 3]) -> [f64; 3] {
    let l = d.map(to_linear);
    let y = 0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2];
    let m = [l[0] * gains[0], l[1] * gains[1], l[2] * gains[2]];
    let ym = 0.2126 * m[0] + 0.7152 * m[1] + 0.0722 * m[2];
    let k = if ym > 0.0 { y / ym } else { 1.0 };
    m.map(|c| from_linear(c * k))
}

/// Saturation in light around the luminance (`s` 1: unchanged, 0: grey).
fn saturate(d: [f64; 3], s: f64) -> [f64; 3] {
    let l = d.map(to_linear);
    let y = 0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2];
    l.map(|c| from_linear(y + (c - y) * s))
}

/// An S-curve keeping black and white: `a` of the way to smoothstep.
fn s_curve(d: [f64; 3], a: f64) -> [f64; 3] {
    d.map(|x| {
        let x = x.clamp(0.0, 1.0);
        x + a * (x * x * (3.0 - 2.0 * x) - x)
    })
}

/// Black to `lift`, white to `gain`.
fn lift_gain(d: [f64; 3], lift: f64, gain: f64) -> [f64; 3] {
    d.map(|x| lift + x * (gain - lift))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_keep_grey_near_grey_and_stay_in_range() {
        for look in Look::ALL {
            for v in [0.0, 0.18, 0.5, 0.8, 1.0] {
                let o = look.apply([v, v, v]);
                assert!(o.iter().all(|c| (0.0..=1.0).contains(c)), "{look:?} {v}: {o:?}");
                // Tinted looks move grey a little; none wildly.
                assert!(o.iter().all(|c| (c - v).abs() < 0.16), "{look:?} {v}: {o:?}");
            }
            // Monotone in brightness.
            let mut last = -1.0;
            for i in 0..=20 {
                let v = f64::from(i) / 20.0;
                let y = luma(look.apply([v, v, v]));
                assert!(y >= last - 1e-9, "{look:?} at {v}");
                last = y;
            }
        }
        let bw = Look::BlackAndWhite.apply([0.8, 0.3, 0.2]);
        assert!((bw[0] - bw[1]).abs() < 1e-9 && (bw[1] - bw[2]).abs() < 1e-9);
        let warm = Look::Warm.apply([0.5, 0.5, 0.5]);
        assert!(warm[0] > warm[2]);
        let cool = Look::Cool.apply([0.5, 0.5, 0.5]);
        assert!(cool[2] > cool[0]);
        let text = Look::Film.cube(DEFAULT_AMOUNT);
        assert!(super::super::color::CpuLut::parse(&text).is_some());
    }

    #[test]
    fn intensity_goes_from_nothing_to_strong() {
        let d = [0.7, 0.45, 0.3];
        for look in Look::ALL {
            let none = look.apply_at(d, Look::strength(0));
            assert!(none.iter().zip(d).all(|(a, b)| (a - b).abs() < 1e-9), "{look:?}: {none:?}");
            // The default is the look as first made.
            let first = look.apply(d);
            let default = look.apply_at(d, Look::strength(DEFAULT_AMOUNT));
            assert!(first.iter().zip(default).all(|(a, b)| (a - b).abs() < 1e-9), "{look:?}");
            // Full is further from the picture than the default, and stays
            // monotone in brightness.
            let full = look.apply_at(d, Look::strength(100));
            let dist = |o: [f64; 3]| o.iter().zip(d).map(|(a, b)| (a - b).abs()).sum::<f64>();
            assert!(dist(full) > dist(default), "{look:?}");
            let mut last = -1.0;
            for i in 0..=20 {
                let v = f64::from(i) / 20.0;
                let y = luma(look.apply_at([v, v, v], Look::strength(100)));
                assert!(y >= last - 1e-9, "{look:?} at {v}");
                last = y;
            }
        }
    }

    /// Writes every look into NAVP_LOOKS_DIR, to compare them on pictures.
    #[test]
    #[ignore]
    fn write_every_look() {
        let dir = PathBuf::from(std::env::var("NAVP_LOOKS_DIR").unwrap());
        for look in Look::ALL {
            for amount in [DEFAULT_AMOUNT, 100] {
                println!("{}", look.file(&dir, amount).unwrap().display());
            }
        }
    }
}
