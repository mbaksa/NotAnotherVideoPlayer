//! Colour transforms for log footage: a camera's log curve and gamut to
//! Rec.709, as a 3D LUT that `video.rs` applies with FFmpeg's `lut3d` (and
//! NAVP's Resolve script puts on a node).
//!
//! The LUTs are computed here from the manufacturers' published formulas
//! (nothing third-party is bundled): the log curve to scene light, the
//! camera's gamut to Rec.709 primaries, ITU-R BT.2390's tone mapping on
//! max(R, G, B) (highlights roll off, every channel scaled alike, so hues
//! keep; below its knee nothing changes and 18% grey stays 18%), a soft
//! compression of colours outside Rec.709 (after ACES' reference gamut
//! compression), and the Rec.709 display gamma 2.4. This follows FilmCraft's
//! `filmcraft-color` (MIT/Apache-2.0), as do the curves of Canon Log 2/3 (v1.2),
//! ARRI LogC4 and Apple Log. Any other .cube file (Resolve's, a
//! manufacturer's, one's own) can be chosen instead.
//!
//! What to apply: [`ColorTransform`], automatic from the camera's metadata
//! (Sony's `CaptureGammaEquation`/`CaptureColorPrimaries`), set for a file,
//! folder, camera, sequence or playlist (`crate::media_overrides`), or
//! Preferences.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A camera log curve.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LogCurve {
    SLog3,
    SLog2,
    VLog,
    FLog,
    FLog2,
    LogC3,
    LogC4,
    CanonLog2,
    CanonLog3,
    AppleLog,
    NLog,
    DLog,
}

/// A camera's colour primaries (all with the D65 white).
#[allow(clippy::enum_variant_names)] // The makers' names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Gamut {
    SGamut3Cine,
    SGamut3,
    VGamut,
    Rec2020,
    AlexaWideGamut,
    AlexaWideGamut4,
    CinemaGamut,
    DGamut,
    FGamutC,
    Rec709,
}

/// What to do with a file's colours.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum ColorTransform {
    /// As recorded.
    Off,
    /// From the camera's metadata, when it says the file is log.
    #[default]
    Auto,
    /// A log curve and gamut, to Rec.709.
    Log { curve: LogCurve, gamut: Gamut },
    /// A .cube LUT file.
    Lut { path: PathBuf },
}

impl LogCurve {
    pub const ALL: [LogCurve; 12] = [
        LogCurve::SLog3,
        LogCurve::SLog2,
        LogCurve::VLog,
        LogCurve::FLog,
        LogCurve::FLog2,
        LogCurve::LogC3,
        LogCurve::LogC4,
        LogCurve::CanonLog2,
        LogCurve::CanonLog3,
        LogCurve::AppleLog,
        LogCurve::NLog,
        LogCurve::DLog,
    ];

    /// The usual pairs, for a flat list: each curve with its camera's gamut,
    /// plus the other gamut a maker records the curve with.
    pub const PAIRS: [(LogCurve, Gamut); 15] = [
        (LogCurve::SLog3, Gamut::SGamut3Cine),
        (LogCurve::SLog3, Gamut::SGamut3),
        (LogCurve::SLog2, Gamut::SGamut3),
        (LogCurve::VLog, Gamut::VGamut),
        (LogCurve::CanonLog2, Gamut::CinemaGamut),
        (LogCurve::CanonLog3, Gamut::CinemaGamut),
        (LogCurve::LogC3, Gamut::AlexaWideGamut),
        (LogCurve::LogC4, Gamut::AlexaWideGamut4),
        (LogCurve::FLog, Gamut::Rec2020),
        (LogCurve::FLog2, Gamut::Rec2020),
        (LogCurve::FLog2, Gamut::FGamutC),
        (LogCurve::NLog, Gamut::Rec2020),
        (LogCurve::AppleLog, Gamut::Rec2020),
        (LogCurve::DLog, Gamut::DGamut),
        (LogCurve::DLog, Gamut::Rec709),
    ];

    pub fn label(self) -> &'static str {
        match self {
            LogCurve::SLog3 => "Sony S-Log3",
            LogCurve::SLog2 => "Sony S-Log2",
            LogCurve::VLog => "Panasonic V-Log",
            LogCurve::FLog => "Fujifilm F-Log",
            LogCurve::FLog2 => "Fujifilm F-Log2",
            LogCurve::LogC3 => "ARRI LogC3 (EI 800)",
            LogCurve::LogC4 => "ARRI LogC4",
            LogCurve::CanonLog2 => "Canon Log 2",
            LogCurve::CanonLog3 => "Canon Log 3",
            LogCurve::AppleLog => "Apple Log",
            LogCurve::NLog => "Nikon N-Log",
            LogCurve::DLog => "DJI D-Log",
        }
    }

    /// The gamut the camera records with it.
    pub fn usual_gamut(self) -> Gamut {
        match self {
            LogCurve::SLog3 => Gamut::SGamut3Cine,
            LogCurve::SLog2 => Gamut::SGamut3,
            LogCurve::VLog => Gamut::VGamut,
            LogCurve::FLog | LogCurve::FLog2 | LogCurve::NLog | LogCurve::AppleLog => Gamut::Rec2020,
            LogCurve::LogC3 => Gamut::AlexaWideGamut,
            LogCurve::LogC4 => Gamut::AlexaWideGamut4,
            LogCurve::CanonLog2 | LogCurve::CanonLog3 => Gamut::CinemaGamut,
            LogCurve::DLog => Gamut::DGamut,
        }
    }

    /// Scene light (0.18 = grey card) from a code value: `cv` is the stored
    /// 10-bit code value / 1023.
    fn to_linear(self, cv: f64) -> f64 {
        // Curves defined on the video-range signal ("IRE": 64 → 0, 940 → 1).
        let ire = (cv * 1023.0 - 64.0) / 876.0;
        match self {
            LogCurve::SLog3 => {
                let c = cv * 1023.0;
                if c >= 171.210_294_692_9 {
                    10f64.powf((c - 420.0) / 261.5) * 0.19 - 0.01
                } else {
                    (c - 95.0) * 0.011_25 / (171.210_294_692_9 - 95.0)
                }
            }
            LogCurve::SLog2 => {
                let x = if ire >= 0.030_001_222_851_889_303 {
                    10f64.powf((ire - 0.616_596 - 0.03) / 0.432_699) - 0.037_584
                } else {
                    (ire - 0.030_001_222_851_889_303) / 5.0
                };
                x * 0.9 * 219.0 / 155.0
            }
            LogCurve::VLog => {
                if cv < 0.181 {
                    (cv - 0.125) / 5.6
                } else {
                    10f64.powf((cv - 0.598_206) / 0.241_514) - 0.008_73
                }
            }
            LogCurve::FLog => {
                if cv >= 0.100_537_775_223_865 {
                    (10f64.powf((cv - 0.790_453) / 0.344_676) - 0.009_468) / 0.555_556
                } else {
                    (cv - 0.092_864) / 8.735_631
                }
            }
            LogCurve::FLog2 => {
                if cv >= 0.100_686_685_370_811 {
                    (10f64.powf((cv - 0.384_316) / 0.245_281) - 0.064_829) / 5.555_556
                } else {
                    (cv - 0.092_864) / 8.799_461
                }
            }
            LogCurve::LogC3 => {
                if cv > 5.367_655 * 0.010_591 + 0.092_809 {
                    (10f64.powf((cv - 0.385_537) / 0.247_190) - 0.052_272) / 5.555_556
                } else {
                    (cv - 0.092_809) / 5.367_655
                }
            }
            LogCurve::LogC4 => {
                // ARRI, "ARRI LogC4 Logarithmic Color Space — Specification" (2022).
                let a = (2f64.powi(18) - 16.0) / 117.45;
                let b = (1023.0 - 95.0) / 1023.0;
                let c = 95.0 / 1023.0;
                if cv >= 0.0 {
                    (2f64.powf(14.0 * (cv - c) / b + 6.0) - 64.0) / a
                } else {
                    let s = (7.0 * std::f64::consts::LN_2 * 2f64.powf(7.0 - 14.0 * c / b)) / (a * b);
                    let t = (2f64.powf(14.0 * (-c / b) + 6.0) - 64.0) / a;
                    cv * s + t
                }
            }
            // Canon, "Canon Log Gamma Curves" white paper (2018, Canon Log 3
            // v1.2): x is reflectance / 0.9.
            LogCurve::CanonLog2 => {
                let x = if ire < 0.092_864_125 {
                    -(10f64.powf((0.092_864_125 - ire) / 0.241_360_77) - 1.0) / 87.099_375_46
                } else {
                    (10f64.powf((ire - 0.092_864_125) / 0.241_360_77) - 1.0) / 87.099_375_46
                };
                x * 0.9
            }
            LogCurve::CanonLog3 => {
                let x = if ire < 0.097_465_473 {
                    -(10f64.powf((0.127_839_01 - ire) / 0.367_268_45) - 1.0) / 14.983_25
                } else if ire <= 0.152_778_91 {
                    (ire - 0.125_122_19) / 1.975_479_8
                } else {
                    (10f64.powf((ire - 0.122_405_37) / 0.367_268_45) - 1.0) / 14.983_25
                };
                x * 0.9
            }
            LogCurve::AppleLog => {
                // Apple, "Apple Log Profile" white paper (2023), on IRE.
                let (r0, rt, c, beta, gamma, delta) =
                    (-0.056_410_88, 0.01, 47.287_112_36, 0.009_640_52, 0.085_504_79, 0.693_369_45);
                if ire >= c * (rt - r0) * (rt - r0) {
                    2f64.powf((ire - delta) / gamma) - beta
                } else if ire >= 0.0 {
                    (ire / c).sqrt() + r0
                } else {
                    r0
                }
            }
            LogCurve::NLog => {
                let c = cv * 1023.0;
                if c < 452.0 { (c / 650.0).powi(3) - 0.0075 } else { ((c - 619.0) / 150.0).exp() }
            }
            LogCurve::DLog => {
                if cv <= 0.14 {
                    (cv - 0.0929) / 6.025
                } else {
                    (10f64.powf(3.896_16 * cv - 2.277_52) - 0.0108) / 0.9892
                }
            }
        }
    }
}

impl Gamut {
    pub const ALL: [Gamut; 10] = [
        Gamut::SGamut3Cine,
        Gamut::SGamut3,
        Gamut::VGamut,
        Gamut::Rec2020,
        Gamut::AlexaWideGamut,
        Gamut::AlexaWideGamut4,
        Gamut::CinemaGamut,
        Gamut::DGamut,
        Gamut::FGamutC,
        Gamut::Rec709,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Gamut::SGamut3Cine => "S-Gamut3.Cine",
            Gamut::SGamut3 => "S-Gamut3 / S-Gamut",
            Gamut::VGamut => "V-Gamut",
            Gamut::Rec2020 => "Rec.2020 (F-Gamut, N-Gamut)",
            Gamut::AlexaWideGamut => "ARRI Wide Gamut 3",
            Gamut::AlexaWideGamut4 => "ARRI Wide Gamut 4",
            Gamut::CinemaGamut => "Canon Cinema Gamut",
            Gamut::DGamut => "DJI D-Gamut",
            Gamut::FGamutC => "F-Gamut C",
            Gamut::Rec709 => "Rec.709",
        }
    }

    /// The red, green and blue primaries (CIE xy).
    fn primaries(self) -> [[f64; 2]; 3] {
        match self {
            Gamut::SGamut3Cine => [[0.766, 0.275], [0.225, 0.800], [0.089, -0.087]],
            Gamut::SGamut3 => [[0.730, 0.280], [0.140, 0.855], [0.100, -0.050]],
            Gamut::VGamut => [[0.730, 0.280], [0.165, 0.840], [0.100, -0.030]],
            Gamut::Rec2020 => [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]],
            Gamut::AlexaWideGamut => [[0.6840, 0.3130], [0.2210, 0.8480], [0.0861, -0.1020]],
            Gamut::AlexaWideGamut4 => [[0.7347, 0.2653], [0.1424, 0.8576], [0.0991, -0.0308]],
            Gamut::CinemaGamut => [[0.740, 0.270], [0.170, 1.140], [0.080, -0.100]],
            Gamut::DGamut => [[0.71, 0.31], [0.21, 0.88], [0.09, -0.08]],
            Gamut::FGamutC => [[0.7347, 0.2653], [0.0263, 0.9737], [0.1173, -0.0224]],
            Gamut::Rec709 => [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]],
        }
    }
}

impl ColorTransform {
    /// For menus: "S-Log3 / S-Gamut3.Cine", "LUT “name.cube”".
    pub fn label(&self) -> String {
        match self {
            ColorTransform::Off => "Off".into(),
            ColorTransform::Auto => "Automatic".into(),
            ColorTransform::Log { curve, gamut } => format!("{} / {}", curve.label(), gamut.label()),
            ColorTransform::Lut { path } => {
                format!("LUT “{}”", path.file_name().unwrap_or_default().to_string_lossy())
            }
        }
    }
}

/// The log curve and gamut a camera's metadata reports (Sony's
/// `CaptureGammaEquation` and `CaptureColorPrimaries`); `None` when it isn't log.
pub fn from_camera(gamma: Option<&str>, gamut: Option<&str>) -> Option<(LogCurve, Gamut)> {
    let gamma = gamma?.trim().to_ascii_lowercase();
    let curve = match gamma.as_str() {
        g if g.starts_with("s-log3") => LogCurve::SLog3,
        g if g.starts_with("s-log2") => LogCurve::SLog2,
        g if g.starts_with("v-log") => LogCurve::VLog,
        g if g.starts_with("f-log2") => LogCurve::FLog2,
        g if g.starts_with("f-log") => LogCurve::FLog,
        g if g.starts_with("n-log") => LogCurve::NLog,
        g if g.contains("canon") && g.contains("log") && g.contains('3') => LogCurve::CanonLog3,
        g if g.contains("canon") && g.contains("log") && g.contains('2') => LogCurve::CanonLog2,
        g if g.starts_with("logc4") || g.starts_with("log-c4") => LogCurve::LogC4,
        g if g.starts_with("logc3") || g.starts_with("log-c3") || g == "logc" => LogCurve::LogC3,
        g if g.starts_with("apple") && g.contains("log") => LogCurve::AppleLog,
        _ => return None,
    };
    let gamut = match gamut.map(|g| g.trim().to_ascii_lowercase()).as_deref() {
        Some("s-gamut3-cine" | "s-gamut3.cine" | "sgamut3cine") => Gamut::SGamut3Cine,
        Some("s-gamut3" | "s-gamut" | "sgamut3") => Gamut::SGamut3,
        Some("v-gamut") => Gamut::VGamut,
        Some("f-gamut-c" | "f-gamutc") => Gamut::FGamutC,
        Some("rec2020" | "bt2020" | "rec.2020" | "itur2020" | "f-gamut" | "n-gamut") => Gamut::Rec2020,
        Some("rec709" | "bt709" | "rec.709" | "itur709") => Gamut::Rec709,
        _ => curve.usual_gamut(),
    };
    Some((curve, gamut))
}

/// What a file gets: the LUT and what it does.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub lut: PathBuf,
    pub label: String,
    /// The log curve and gamut, when NAVP made the LUT.
    pub log: Option<(LogCurve, Gamut)>,
}

/// The transform for a file: `choice` (automatic from `camera`'s metadata),
/// with NAVP's LUTs kept in `dir` (written once). `full_range`: the file's
/// video is flagged full range (the LUT then reads code values as they are).
/// `exposure`: compensation in stops for NAVP's own LUTs (log footage is
/// often shot over, e.g. +1.7 EV on Sony S-Log3; −1.7 undoes it).
pub fn resolve(
    choice: &ColorTransform,
    camera: Option<&super::CameraMetadata>,
    full_range: bool,
    exposure: f32,
    dir: &Path,
) -> Option<Resolved> {
    let (curve, gamut) = match choice {
        ColorTransform::Off => return None,
        ColorTransform::Lut { path } => {
            return path.is_file().then(|| Resolved { lut: path.clone(), label: choice.label(), log: None });
        }
        ColorTransform::Log { curve, gamut } => (*curve, *gamut),
        ColorTransform::Auto => {
            let camera = camera?;
            from_camera(camera.capture_gamma.as_deref(), camera.capture_gamut.as_deref())?
        }
    };
    let ev = stops(exposure);
    let lut = lut_file(curve, gamut, full_range, ev, dir).map_err(|e| log::warn!("colour LUT: {e:#}")).ok()?;
    let mut label = ColorTransform::Log { curve, gamut }.label();
    if ev != 0.0 {
        label.push_str(&format!(", {} EV", format_stops(ev)));
    }
    Some(Resolved { lut, label, log: Some((curve, gamut)) })
}

/// Exposure compensation rounded to a tenth of a stop (so LUT files and
/// labels don't differ by float noise), within ±4.
pub fn stops(ev: f32) -> f32 {
    if ev.is_finite() { ((ev.clamp(-4.0, 4.0) * 10.0).round() / 10.0) + 0.0 } else { 0.0 }
}

/// "+1.7", "−0.3", "0".
pub fn format_stops(ev: f32) -> String {
    let ev = stops(ev);
    if ev == 0.0 {
        "0".into()
    } else if ev > 0.0 {
        format!("+{ev:.1}")
    } else {
        format!("−{:.1}", -ev)
    }
}

/// LUT points per side.
const SIZE: usize = 33;
/// Bumped when the LUTs' maths changes, so old files aren't used.
const VERSION: u32 = 2;

/// NAVP's LUT for `curve` and `gamut` in `dir`, written if it isn't there.
pub fn lut_file(curve: LogCurve, gamut: Gamut, full_range: bool, exposure: f32, dir: &Path) -> anyhow::Result<PathBuf> {
    let range = if full_range { "-full" } else { "" };
    let ev = stops(exposure);
    let ev_part = if ev == 0.0 { String::new() } else { format!(" {ev:+.1}EV") };
    let file = format!("NAVP {} {} to Rec709{range}{ev_part} v{VERSION}.cube", id(&curve), id(&gamut));
    let path = dir.join(file);
    if !path.is_file() {
        std::fs::create_dir_all(dir)?;
        let text = cube(curve, gamut, full_range, ev);
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(path)
}

/// The name serde gives a curve or gamut: `s-log3`, `s-gamut3-cine`.
pub fn id(v: &impl Serialize) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

/// The .cube text: input is RGB as FFmpeg (and Resolve) hand it over,
/// video range already expanded to 0..1 unless `full_range`.
/// `exposure`: stops added in scene light, before the tone curve.
pub fn cube(curve: LogCurve, gamut: Gamut, full_range: bool, exposure: f32) -> String {
    let m = to_rec709(gamut);
    let gain = 2f64.powf(f64::from(stops(exposure)));
    let mut out = String::with_capacity(SIZE * SIZE * SIZE * 26 + 200);
    out.push_str(&format!(
        "TITLE \"NAVP {} / {} to Rec.709\"\n# Generated by NAVP from the published curve and primaries; BT.2390 tone mapping on max(R,G,B), gamut compression, gamma 2.4; exposure {} EV.\nLUT_3D_SIZE {SIZE}\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n",
        curve.label(),
        gamut.label(),
        format_stops(exposure)
    ));
    let step = 1.0 / (SIZE - 1) as f64;
    let lin = |v: f64| gain * curve.to_linear(if full_range { v } else { (v * 876.0 + 64.0) / 1023.0 });
    let table: Vec<f64> = (0..SIZE).map(|i| lin(i as f64 * step)).collect();
    let tone = ToneMap::new(lin(1.0));
    let compress = gamut != Gamut::Rec709;
    for b in 0..SIZE {
        for g in 0..SIZE {
            for r in 0..SIZE {
                let o = display(mul(&m, [table[r], table[g], table[b]]), &tone, compress);
                out.push_str(&format!("{:.6} {:.6} {:.6}\n", o[0], o[1], o[2]));
            }
        }
    }
    out
}

/// Scene light in Rec.709 primaries (1.0 = reference white) to Rec.709
/// display code values: tone mapping, gamut compression, gamma 2.4.
fn display(c: [f64; 3], tone: &ToneMap, compress: bool) -> [f64; 3] {
    let c = tone.apply(c);
    let c = if compress { gamut_compress(c) } else { c };
    c.map(|v| v.clamp(0.0, 1.0).powf(1.0 / 2.4))
}

/// Reference white in cd/m² (ITU-R BT.2408): scene light 1.0.
const WHITE_NITS: f64 = 203.0;
/// The most a log curve's peak is taken to be, so BT.2390's knee starts
/// above mid grey.
const LOG_PEAK_NITS: f64 = 4000.0;

/// SMPTE ST 2084: cd/m² / 10 000 to the PQ signal, and back.
fn pq_encode(y: f64) -> f64 {
    let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
    let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
    let p = y.clamp(0.0, 1.0).powf(m1);
    ((c1 + c2 * p) / (1.0 + c3 * p)).powf(m2)
}

fn pq_decode(e: f64) -> f64 {
    let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
    let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
    let p = e.clamp(0.0, 1.0).powf(1.0 / m2);
    ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
}

/// ITU-R BT.2390's EETF: `nits` from a display peaking at `src` to one
/// peaking at `dst`, a Hermite knee in the PQ domain.
fn bt2390(nits: f64, src: f64, dst: f64) -> f64 {
    if dst >= src || nits <= 0.0 {
        return nits.max(0.0).min(src.max(dst));
    }
    let pq = |n: f64| pq_encode(n / 10_000.0);
    let smax = pq(src);
    let e1 = (pq(nits) / smax).min(1.0);
    let max_lum = pq(dst) / smax;
    let ks = 1.5 * max_lum - 0.5;
    let e2 = if e1 < ks {
        e1
    } else {
        let t = (e1 - ks) / (1.0 - ks);
        let (t2, t3) = (t * t, t * t * t);
        (2.0 * t3 - 3.0 * t2 + 1.0) * ks + (t3 - 2.0 * t2 + t) * (1.0 - ks) + (-2.0 * t3 + 3.0 * t2) * max_lum
    };
    pq_decode(e2 * smax) * 10_000.0
}

/// BT.2390 on max(R, G, B), applied to all three alike (hue and saturation
/// keep): scene light up to the curve's peak onto reference white.
struct ToneMap {
    src_nits: f64,
}

impl ToneMap {
    /// `peak`: the scene light of the highest code value.
    fn new(peak: f64) -> Self {
        ToneMap { src_nits: (peak * WHITE_NITS).clamp(WHITE_NITS, LOG_PEAK_NITS) }
    }

    fn apply(&self, c: [f64; 3]) -> [f64; 3] {
        let m = c[0].max(c[1]).max(c[2]);
        if m <= 0.0 {
            return c;
        }
        let nits = m * WHITE_NITS;
        let k = if nits >= self.src_nits { 1.0 / m } else { bt2390(nits, self.src_nits, WHITE_NITS) / nits };
        c.map(|v| v * k)
    }
}

/// Colours outside the target gamut (a negative channel after the matrix)
/// drawn softly towards grey, after ACES' reference gamut compression: each
/// channel's distance from the largest, (max − c) / max, is kept below 0.8
/// and compressed from 0.8–1.25 into 0.8–1.0 with a power-1.2 curve.
fn gamut_compress(c: [f64; 3]) -> [f64; 3] {
    const TH: f64 = 0.8;
    const LIM: f64 = 1.25;
    const P: f64 = 1.2;
    let ach = c[0].max(c[1]).max(c[2]);
    if ach <= 1e-9 {
        return c.map(|v| v.max(0.0));
    }
    // Scaled so that LIM lands on exactly 1.0.
    let s = (LIM - TH) / (((LIM - TH) / (1.0 - TH)).powf(P) - 1.0).powf(1.0 / P);
    c.map(|v| {
        let d = (ach - v) / ach;
        if d < TH {
            return v;
        }
        let x = (d - TH) / s;
        let dc = TH + s * x / (1.0 + x.powf(P)).powf(1.0 / P);
        ach - dc * ach
    })
}

type M3 = [[f64; 3]; 3];

fn mul(m: &M3, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

fn mat(a: &M3, b: &M3) -> M3 {
    let mut o = [[0.0; 3]; 3];
    for (i, row) in o.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    o
}

fn inverse(m: &M3) -> M3 {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    [
        [(e * i - f * h) / det, (c * h - b * i) / det, (b * f - c * e) / det],
        [(f * g - d * i) / det, (a * i - c * g) / det, (c * d - a * f) / det],
        [(d * h - e * g) / det, (b * g - a * h) / det, (a * e - b * d) / det],
    ]
}

/// RGB in `p` primaries (D65) to XYZ.
fn rgb_to_xyz(p: [[f64; 2]; 3]) -> M3 {
    let xyz = |[x, y]: [f64; 2]| [x / y, 1.0, (1.0 - x - y) / y];
    let (r, g, b) = (xyz(p[0]), xyz(p[1]), xyz(p[2]));
    let m = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    let s = mul(&inverse(&m), xyz([0.3127, 0.3290]));
    [0, 1, 2].map(|i| [m[i][0] * s[0], m[i][1] * s[1], m[i][2] * s[2]])
}

fn to_rec709(gamut: Gamut) -> M3 {
    mat(&inverse(&rgb_to_xyz(Gamut::Rec709.primaries())), &rgb_to_xyz(gamut.primaries()))
}

/// `path` for a libavfilter option value (quoted, `:` and `'` escaped).
pub fn filter_path(path: &Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    format!("'{}'", p.replace(':', "\\:").replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grey_cards_decode_to_eighteen_percent() {
        // Each maker's 18% grey code value (10-bit, as stored).
        for (curve, cv) in [
            (LogCurve::SLog3, 420.0),
            (LogCurve::VLog, 433.0),
            (LogCurve::FLog, 470.0),
            (LogCurve::FLog2, 400.0),
            (LogCurve::LogC3, 400.0),
            (LogCurve::SLog2, 347.0),
            (LogCurve::LogC4, 0.2784 * 1023.0),
            // Canon and Apple give grey as video-range IRE.
            (LogCurve::CanonLog2, 0.398 * 876.0 + 64.0),
            (LogCurve::CanonLog3, 0.343 * 876.0 + 64.0),
            (LogCurve::AppleLog, 0.488 * 876.0 + 64.0),
        ] {
            let lin = curve.to_linear(cv / 1023.0);
            assert!((lin - 0.18).abs() < 0.01, "{curve:?}: {lin}");
        }
    }

    #[test]
    fn gamut_matrices_keep_white_and_rec709_is_identity() {
        for gamut in Gamut::ALL {
            let w = mul(&to_rec709(gamut), [1.0, 1.0, 1.0]);
            assert!(w.iter().all(|c| (c - 1.0).abs() < 1e-6), "{gamut:?}: {w:?}");
        }
        let id = to_rec709(Gamut::Rec709);
        assert!((id[0][0] - 1.0).abs() < 1e-9 && id[0][1].abs() < 1e-9);
    }

    #[test]
    fn sony_metadata_and_a_grey_that_looks_grey() {
        assert_eq!(
            from_camera(Some("s-log3-cine"), Some("s-gamut3-cine")),
            Some((LogCurve::SLog3, Gamut::SGamut3Cine))
        );
        assert_eq!(from_camera(Some("s-log3"), Some("s-gamut3")), Some((LogCurve::SLog3, Gamut::SGamut3)));
        assert_eq!(from_camera(Some("rec709"), None), None);
        assert_eq!(from_camera(None, Some("s-gamut3")), None);
        // Below the knee grey stays 18%: 0.18^(1/2.4) on the display.
        let tone = ToneMap::new(LogCurve::SLog3.to_linear(1.0));
        let v = display([0.18; 3], &tone, true);
        assert!(v.iter().all(|v| (v - 0.18f64.powf(1.0 / 2.4)).abs() < 0.005), "{v:?}");
        assert!(display([40.0; 3], &tone, true)[0] <= 1.0 && display([-1.0; 3], &tone, true)[0] == 0.0);
        // A bright orange keeps its hue: the ratio of its channels.
        let o = tone.apply([8.0, 4.0, 0.5]);
        assert!(o[0] < 1.0 && (o[1] / o[0] - 0.5).abs() < 1e-9 && (o[2] / o[0] - 0.0625).abs() < 1e-9, "{o:?}");
        let text = cube(LogCurve::SLog3, Gamut::SGamut3Cine, false, 0.0);
        assert_eq!(text.lines().filter(|l| l.starts_with(|c: char| c.is_ascii_digit())).count(), SIZE * SIZE * SIZE);
    }

    #[test]
    fn filter_paths_are_escaped() {
        assert_eq!(filter_path(Path::new("C:\\a b\\x.cube")), "'C\\:/a b/x.cube'");
    }
}

/// The transform for `path` without playing it (for timelines handed to an
/// editor): its camera metadata when `choice` is automatic, and whether its
/// video is flagged full range (read from the container, nothing decoded).
pub fn for_file(path: &Path, choice: &ColorTransform, exposure: f32, dir: &Path) -> Option<Resolved> {
    if *choice == ColorTransform::Off {
        return None;
    }
    // Automatic reads Sony's metadata, which only MP4 files carry.
    let mp4 = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
    if matches!(choice, ColorTransform::Auto) && !mp4 {
        return None;
    }
    // The probe cache holds both (read when the file was added to a
    // playlist); only a file missing from it is read here.
    if let Some((camera, full_range)) = super::probe::cached_colour(path) {
        return resolve(choice, camera.as_ref(), full_range, exposure, dir);
    }
    let camera = matches!(choice, ColorTransform::Auto)
        .then(|| super::camera_metadata::read_for_media(path, &super::camera_metadata::candidates(path)))
        .flatten();
    if matches!(choice, ColorTransform::Auto) && camera.is_none() {
        return None;
    }
    let full_range = super::demux::open_packet_input(path).ok().is_some_and(|ic| {
        (0..ic.nb_streams()).any(|i| unsafe {
            let par = &*(*ic.stream(i)).codecpar;
            par.codec_type == ffmpeg_sys_next::AVMediaType::AVMEDIA_TYPE_VIDEO
                && par.color_range == ffmpeg_sys_next::AVColorRange::AVCOL_RANGE_JPEG
        })
    });
    resolve(choice, camera.as_ref(), full_range, exposure, dir)
}

/// The player's own choice, for pictures made without a player (thumbnails):
/// set with each engine configuration (`Player::set_config`).
static DEFAULTS: parking_lot::Mutex<Option<(ColorTransform, f32, PathBuf)>> = parking_lot::Mutex::new(None);

pub fn set_defaults(choice: &ColorTransform, exposure: f32, dir: &Path) {
    *DEFAULTS.lock() = Some((choice.clone(), exposure, dir.to_path_buf()));
}

/// A .cube LUT applied on the CPU, for small pictures (thumbnails).
#[derive(Debug)]
pub struct CpuLut {
    size: usize,
    /// Red fastest, as in the file.
    data: Vec<[f32; 3]>,
}

impl CpuLut {
    /// Reads a .cube file's 3D table (inputs over 0..1).
    pub fn parse(text: &str) -> Option<Self> {
        let mut size = 0;
        let mut data = Vec::new();
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(n) = line.strip_prefix("LUT_3D_SIZE") {
                size = n.trim().parse().ok()?;
                data.reserve(size * size * size);
                continue;
            }
            let first = line.as_bytes()[0];
            if !(first.is_ascii_digit() || first == b'-' || first == b'.') {
                continue; // TITLE, DOMAIN_*, LUT_1D_SIZE…
            }
            let mut v = line.split_whitespace().map(|x| x.parse::<f32>());
            match (v.next(), v.next(), v.next()) {
                (Some(Ok(r)), Some(Ok(g)), Some(Ok(b))) => data.push([r, g, b]),
                _ => return None,
            }
        }
        ((2..=256).contains(&size) && data.len() == size * size * size).then_some(Self { size, data })
    }

    /// Applies the table to 8-bit RGBA pixels (trilinear).
    pub fn apply_rgba(&self, pixels: &mut [u8]) {
        let n = self.size;
        let last = (n - 1) as f32;
        // Per input level: the lower table index and the weight of the next.
        let steps: Vec<(usize, f32)> = (0..256)
            .map(|v| {
                let x = v as f32 / 255.0 * last;
                let i = (x.floor() as usize).min(n - 2);
                (i, x - i as f32)
            })
            .collect();
        let at = |r: usize, g: usize, b: usize| self.data[(b * n + g) * n + r];
        for p in pixels.as_chunks_mut::<4>().0 {
            let (r, fr) = steps[p[0] as usize];
            let (g, fg) = steps[p[1] as usize];
            let (b, fb) = steps[p[2] as usize];
            let mut out = [0f32; 3];
            for (db, wb) in [(0, 1.0 - fb), (1, fb)] {
                for (dg, wg) in [(0, 1.0 - fg), (1, fg)] {
                    for (dr, wr) in [(0, 1.0 - fr), (1, fr)] {
                        let w = wb * wg * wr;
                        if w > 0.0 {
                            let c = at(r + dr, g + dg, b + db);
                            for k in 0..3 {
                                out[k] += w * c[k];
                            }
                        }
                    }
                }
            }
            for k in 0..3 {
                p[k] = (out[k].clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
    }
}

/// The LUT the player would apply to `path` (its own settings, then the
/// player's), for its thumbnails; looked up once per file and setting.
/// The .cube file a file's thumbnails go through, if any (its name tells
/// the transform and exposure apart, so it names how they look).
pub fn thumbnail_lut_file(path: &Path) -> Option<PathBuf> {
    use std::collections::HashMap;
    type Key = (PathBuf, String);
    static FILES: parking_lot::Mutex<Option<HashMap<Key, Option<PathBuf>>>> = parking_lot::Mutex::new(None);
    let (mut choice, mut exposure, dir) = DEFAULTS.lock().clone()?;
    let own = super::media_settings::resolve(path);
    if let Some(c) = own.color {
        choice = c;
    }
    if let Some(ev) = own.exposure {
        exposure = ev;
    }
    if choice == ColorTransform::Off {
        return None;
    }
    let key =
        (path.to_path_buf(), format!("{} {}", serde_json::to_string(&choice).unwrap_or_default(), stops(exposure)));
    let cached = FILES.lock().get_or_insert_with(HashMap::new).get(&key).cloned();
    match cached {
        Some(lut) => lut,
        None => {
            let lut = for_file(path, &choice, exposure, &dir).map(|r| r.lut);
            FILES.lock().get_or_insert_with(HashMap::new).insert(key, lut.clone());
            lut
        }
    }
}

pub fn thumbnail_lut(path: &Path) -> Option<std::sync::Arc<CpuLut>> {
    use std::collections::HashMap;
    use std::sync::Arc;
    static TABLES: parking_lot::Mutex<Option<HashMap<PathBuf, Option<Arc<CpuLut>>>>> = parking_lot::Mutex::new(None);
    let lut = thumbnail_lut_file(path)?;
    if let Some(t) = TABLES.lock().get_or_insert_with(HashMap::new).get(&lut) {
        return t.clone();
    }
    let table = std::fs::read_to_string(&lut).ok().and_then(|text| CpuLut::parse(&text)).map(Arc::new);
    if table.is_none() {
        log::warn!("could not read LUT {}", lut.display());
    }
    TABLES.lock().get_or_insert_with(HashMap::new).insert(lut, table.clone());
    table
}

/// RGBA thumbnail pixels of `path` to BGRA (as pictures are drawn), with
/// the file's colour transform applied.
pub fn thumbnail_to_bgra(path: &Path, pixels: &mut [u8]) {
    if let Some(lut) = thumbnail_lut(path) {
        lut.apply_rgba(pixels);
    }
    for p in pixels.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
}

#[cfg(test)]
mod cpu_tests {
    use super::*;

    #[test]
    fn cpu_lut_matches_the_table_at_its_points() {
        let lut = CpuLut::parse(&cube(LogCurve::SLog3, Gamut::SGamut3Cine, true, 0.0)).unwrap();
        // Corners are table points: black stays near black, white near white.
        let mut px = [0u8, 0, 0, 255, 255, 255, 255, 255];
        lut.apply_rgba(&mut px);
        assert!(px[0] < 10 && px[4] > 240, "{px:?}");
        assert_eq!(px[3], 255);
        // S-Log3 grey (CV 420 full range) lands near display grey.
        let g = (420.0f32 / 1023.0 * 255.0).round() as u8;
        let mut px = [g, g, g, 255];
        lut.apply_rgba(&mut px);
        assert!((100..130).contains(&px[1]), "{px:?}");
        // Less exposure, darker.
        let dark = CpuLut::parse(&cube(LogCurve::SLog3, Gamut::SGamut3Cine, true, -1.7)).unwrap();
        let mut d = [g, g, g, 255];
        dark.apply_rgba(&mut d);
        assert!(d[1] + 15 < px[1], "{d:?} vs {px:?}");
    }
}
