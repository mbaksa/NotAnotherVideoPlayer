//! Color transforms for log footage: a camera's log curve and gamut to
//! Rec.709, as a 3D LUT that `video.rs` applies with FFmpeg's `lut3d` (and
//! NAVP's Resolve script puts on a node).
//!
//! The LUTs are computed here from the manufacturers' published formulas
//! (nothing third-party is bundled): the log curve to scene light, the
//! tone curve on each channel while still in the camera's gamut, the
//! camera's gamut to Rec.709 primaries, a few color corrections, and the
//! Rec.709 display gamma 2.4. The tone curve and the corrections are
//! measured from Resolve's Color Space Transform (highlights roll off
//! instead of clipping, 18% grey lands at 39%), so the picture looks as it
//! does in Resolve.
//! The curves of Canon Log 2/3 (v1.2), ARRI LogC4 and Apple Log were
//! checked against FilmCraft's `filmcraft-color` (MIT/Apache-2.0). Any other
//! .cube file (Resolve's, a manufacturer's, one's own) can be chosen instead.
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

/// A camera's color primaries (all with the D65 white).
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

/// A creative look over the picture after the color transform: a .cube
/// LUT made for Rec.709 pictures (the free "film look" packs).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum Style {
    #[default]
    Off,
    Lut {
        path: PathBuf,
        /// Intensity, percent: mixed with the picture as it comes.
        #[serde(default = "full_amount")]
        amount: u8,
    },
    /// One of NAVP's own looks.
    Builtin {
        look: super::looks::Look,
        /// Intensity, percent: its parameters scaled (see `Look::strength`).
        #[serde(default = "look_amount")]
        amount: u8,
    },
}

fn full_amount() -> u8 {
    100
}

fn look_amount() -> u8 {
    super::looks::DEFAULT_AMOUNT
}

impl Style {
    /// For menus: "Off", "Film" (NAVP's), "“name”" (a file's name without .cube).
    pub fn label(&self) -> String {
        match self {
            Style::Builtin { amount, .. } => format!("{} {amount}%", self.name()),
            Style::Lut { amount, .. } if *amount < 100 => format!("{} {amount}%", self.name()),
            _ => self.name(),
        }
    }

    /// The look's name alone: "Off", "Film", "“name”".
    pub fn name(&self) -> String {
        match self {
            Style::Off => "Off".into(),
            Style::Lut { path, .. } => format!("“{}”", lut_title(path)),
            Style::Builtin { look, .. } => look.name().into(),
        }
    }

    pub fn amount(&self) -> Option<u8> {
        match self {
            Style::Off => None,
            Style::Lut { amount, .. } | Style::Builtin { amount, .. } => Some(*amount),
        }
    }

    pub fn with_amount(&self, a: u8) -> Style {
        let mut s = self.clone();
        if let Style::Lut { amount, .. } | Style::Builtin { amount, .. } = &mut s {
            *amount = a.min(100);
        }
        s
    }

    /// The same look whatever its intensity.
    pub fn same_look(&self, other: &Style) -> bool {
        self.with_amount(100) == other.with_amount(100)
    }

    /// The look's .cube file (NAVP's written into `dir` if need be; a LUT
    /// below 100% mixed with the picture into one there).
    pub fn file(&self, dir: &Path) -> Option<PathBuf> {
        match self {
            Style::Off => None,
            Style::Lut { path, amount } if *amount >= 100 => path.is_file().then(|| path.clone()),
            Style::Lut { path, amount } => {
                mixed(path, *amount, dir).map_err(|e| log::warn!("look {}: {e:#}", path.display())).ok()
            }
            Style::Builtin { look, amount } => {
                look.file(dir, *amount).map_err(|e| log::warn!("look {}: {e:#}", look.name())).ok()
            }
        }
    }

    /// The look as a table, for previews.
    pub fn table(&self, dir: &Path) -> Option<CpuLut> {
        let path = self.file(dir)?;
        CpuLut::parse(&std::fs::read_to_string(path).ok()?)
    }
}

/// A creative look in memory: its table and how much of it (0..1). The
/// player lays it over each picture as it is drawn (`present.rs`), and
/// thumbnails through theirs; no file is written for it.
/// A .cube file's name for people: its `TITLE` line when it has one (read
/// once per file and change), else the file's name.
pub fn lut_title(path: &Path) -> String {
    use std::collections::HashMap;
    type Titles = HashMap<PathBuf, (u128, Option<String>)>;
    static TITLES: parking_lot::Mutex<Option<Titles>> = parking_lot::Mutex::new(None);
    let stem = || path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let time = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |t| t.as_nanos());
    if let Some((t, title)) = TITLES.lock().get_or_insert_with(HashMap::new).get(path)
        && *t == time
    {
        return title.clone().unwrap_or_else(stem);
    }
    // TITLE comes before the numbers: the first few lines are enough.
    let title = std::fs::File::open(path).ok().and_then(|f| {
        use std::io::BufRead;
        std::io::BufReader::new(f).lines().take(40).map_while(Result::ok).find_map(|line| {
            let rest = line.trim().strip_prefix("TITLE")?;
            let t = rest.trim().trim_matches('"').trim();
            (!t.is_empty()).then(|| t.to_owned())
        })
    });
    TITLES.lock().get_or_insert_with(HashMap::new).insert(path.to_path_buf(), (time, title.clone()));
    title.unwrap_or_else(stem)
}

/// Looks' tables kept in memory for reuse beyond those in use.
const TABLES_KEPT: usize = 8;

pub struct LookTable {
    pub table: std::sync::Arc<CpuLut>,
    pub mix: f32,
}

impl LookTable {
    pub fn sample(&self, c: [f32; 3]) -> [f32; 3] {
        let o = self.table.sample(c);
        [0, 1, 2].map(|i| c[i] + (o[i] - c[i]) * self.mix)
    }

    /// Over 8-bit BGRA (or BGRX) pixels, on several threads when many.
    pub fn apply_bgra(&self, pixels: &mut [u8]) {
        let px = pixels.len() / 4;
        let threads = if px < 200_000 { 1 } else { std::thread::available_parallelism().map_or(4, |n| n.get().min(8)) };
        let per = px.div_ceil(threads) * 4;
        std::thread::scope(|s| {
            for part in pixels.chunks_mut(per.max(4)) {
                s.spawn(move || self.table.apply_bgra_part(part, self.mix));
            }
        });
    }
}

impl Style {
    /// The look as a table in memory (NAVP's computed, a file read once
    /// while it is unchanged), none when off or unreadable.
    pub fn in_memory(&self) -> Option<LookTable> {
        use std::collections::HashMap;
        use std::sync::Arc;
        type Files = HashMap<PathBuf, (u64, u128, Arc<CpuLut>)>;
        type Navp = HashMap<(super::looks::Look, u8), Arc<CpuLut>>;
        static FILES: parking_lot::Mutex<Option<Files>> = parking_lot::Mutex::new(None);
        static NAVP: parking_lot::Mutex<Option<Navp>> = parking_lot::Mutex::new(None);
        match self {
            Style::Off => None,
            Style::Builtin { look, amount } => {
                let key = (*look, *amount);
                let table = NAVP.lock().get_or_insert_with(HashMap::new).get(&key).cloned();
                let table = table.unwrap_or_else(|| {
                    let k = super::looks::Look::strength(*amount);
                    let look = *look;
                    let t = Arc::new(CpuLut::from_fn(33, |d| look.apply_at(d.map(f64::from), k).map(|c| c as f32)));
                    let mut kept = NAVP.lock();
                    let kept = kept.get_or_insert_with(HashMap::new);
                    // A table per intensity (dragged a percent at a time):
                    // those no longer in use go once there are a few.
                    if kept.len() >= TABLES_KEPT {
                        kept.retain(|_, t| Arc::strong_count(t) > 1);
                    }
                    kept.insert(key, t.clone());
                    t
                });
                Some(LookTable { table, mix: 1.0 })
            }
            Style::Lut { path, amount } => {
                let m = std::fs::metadata(path).ok()?;
                let time = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |t| t.as_nanos());
                let known = FILES.lock().get_or_insert_with(HashMap::new).get(path).cloned();
                let table = match known {
                    Some((len, t, table)) if len == m.len() && t == time => table,
                    _ => {
                        let text = std::fs::read_to_string(path).ok()?;
                        let Some(table) = CpuLut::parse(&text).map(Arc::new) else {
                            log::warn!("look {}: not a 3D .cube LUT", path.display());
                            return None;
                        };
                        let mut kept = FILES.lock();
                        let kept = kept.get_or_insert_with(HashMap::new);
                        // (A folder of LUTs gone through: up to 3 MB each.)
                        if kept.len() >= TABLES_KEPT {
                            kept.retain(|_, (_, _, t)| Arc::strong_count(t) > 1);
                        }
                        kept.insert(path.clone(), (m.len(), time, table.clone()));
                        table
                    }
                };
                Some(LookTable { table, mix: f32::from(*amount) / 100.0 })
            }
        }
    }
}

/// `path`'s LUT `amount`% of the way from the picture as it comes, written
/// once into `dir`'s looks (named by the file, its size and time).
fn mixed(path: &Path, amount: u8, dir: &Path) -> anyhow::Result<PathBuf> {
    let m = std::fs::metadata(path)?;
    let time = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_nanos());
    let key = format!("{}\u{1f}{}\u{1f}{time}", path.display(), m.len());
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    let out_path = dir.join("looks").join(format!("NAVP mix {hash:016x} {amount}.cube"));
    if out_path.is_file() {
        return Ok(out_path);
    }
    let lut = CpuLut::parse(&std::fs::read_to_string(path)?).ok_or_else(|| anyhow::anyhow!("not a 3D .cube LUT"))?;
    let n = lut.size.clamp(17, 65);
    let k = f32::from(amount) / 100.0;
    let mut out = String::with_capacity(n * n * n * 26 + 200);
    out.push_str(&format!(
        "TITLE \"NAVP: {} at {amount}%\"\nLUT_3D_SIZE {n}\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let last = (n - 1) as f32;
    for bi in 0..n {
        for gi in 0..n {
            for ri in 0..n {
                let i = [ri as f32 / last, gi as f32 / last, bi as f32 / last];
                let o = lut.sample(i);
                let v = [0, 1, 2].map(|c| i[c] + (o[c] - i[c]) * k);
                out.push_str(&format!("{:.6} {:.6} {:.6}\n", v[0], v[1], v[2]));
            }
        }
    }
    std::fs::create_dir_all(out_path.parent().unwrap_or(dir))?;
    let tmp = out_path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &out_path)?;
    Ok(out_path)
}

/// What to do with a file's colors.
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
            // v1.2): x is reflectance / 0.9, and the formulas give the full
            // scale code value (not IRE: 18% grey is 39.2% IRE in Canon Log 2,
            // as colour-science has it).
            LogCurve::CanonLog2 => {
                let x = if cv < 0.092_864_125 {
                    -(10f64.powf((0.092_864_125 - cv) / 0.241_360_77) - 1.0) / 87.099_375_46
                } else {
                    (10f64.powf((cv - 0.092_864_125) / 0.241_360_77) - 1.0) / 87.099_375_46
                };
                x * 0.9
            }
            LogCurve::CanonLog3 => {
                let x = if cv < 0.097_465_473 {
                    -(10f64.powf((0.127_839_01 - cv) / 0.367_268_45) - 1.0) / 14.983_25
                } else if cv <= 0.152_778_91 {
                    (cv - 0.125_122_19) / 1.975_479_8
                } else {
                    (10f64.powf((cv - 0.122_405_37) / 0.367_268_45) - 1.0) / 14.983_25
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

/// What the "LUT" badge tells: the transform, with the look after it.
pub fn shown(transform: Option<Resolved>, look: Option<&Style>) -> Option<Resolved> {
    match (transform, look) {
        (Some(r), Some(l)) => Some(Resolved { label: format!("{} + look {}", r.label, l.label()), ..r }),
        (None, Some(l)) => Some(Resolved { lut: Default::default(), label: format!("look {}", l.label()), log: None }),
        (r, None) => r,
    }
}

/// The transform for a file: `choice` (automatic from `camera`'s metadata),
/// with NAVP's LUTs kept in `dir` (written once). `full_range`: the file's
/// video is flagged full range (the LUT then reads code values as they are).
/// `exposure`: compensation in stops for NAVP's own LUTs (log footage is
/// often shot over, e.g. +1.7 EV on Sony S-Log3; −1.7 undoes it).
/// `style`: a creative look after it (see [`with_style`]).
pub fn resolve(
    choice: &ColorTransform,
    style: &Style,
    camera: Option<&super::CameraMetadata>,
    full_range: bool,
    exposure: f32,
    dir: &Path,
) -> Option<Resolved> {
    with_style(resolve_transform(choice, camera, full_range, exposure, dir), style, dir)
}

/// `base` with a creative look after it: the look's LUT alone without a
/// transform, else one LUT made of both (`composed`), so it costs no more
/// than the transform and goes wherever the transform goes (GPU or CPU,
/// thumbnails, exports). A look that can't be read leaves `base`.
pub fn with_style(base: Option<Resolved>, style: &Style, dir: &Path) -> Option<Resolved> {
    let Some(path) = style.file(dir) else { return base };
    let look = format!("look {}", style.label());
    match base {
        None => Some(Resolved { lut: path, label: look, log: None }),
        Some(b) => match composed(&b.lut, &path, dir) {
            Ok(lut) => Some(Resolved { lut, label: format!("{} + {look}", b.label), log: b.log }),
            Err(e) => {
                log::warn!("creative look {}: {e:#}", path.display());
                Some(b)
            }
        },
    }
}

/// One LUT doing `first` then `then`, written once into `dir` (named by
/// both files, their sizes and times).
fn composed(first: &Path, then: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    let stamp = |p: &Path| -> String {
        let m = std::fs::metadata(p).ok();
        let time =
            m.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        format!("{}\u{1f}{}\u{1f}{}", p.display(), m.map_or(0, |m| m.len()), time.map_or(0, |t| t.as_nanos()))
    };
    let key = format!("{}\u{1e}{}", stamp(first), stamp(then));
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    let path = dir.join("looks").join(format!("NAVP look {hash:016x}.cube"));
    if path.is_file() {
        return Ok(path);
    }
    let read = |p: &Path| -> anyhow::Result<CpuLut> {
        let text = std::fs::read_to_string(p)?;
        CpuLut::parse(&text).ok_or_else(|| anyhow::anyhow!("not a 3D .cube LUT"))
    };
    let (a, b) = (read(first)?, read(then)?);
    let n = a.size.max(b.size).clamp(17, 65);
    let mut out = String::with_capacity(n * n * n * 26 + 200);
    out.push_str(&format!(
        "TITLE \"NAVP: {} then {}\"\nLUT_3D_SIZE {n}\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n",
        first.file_name().unwrap_or_default().to_string_lossy(),
        then.file_name().unwrap_or_default().to_string_lossy()
    ));
    let last = (n - 1) as f32;
    for bi in 0..n {
        for gi in 0..n {
            for ri in 0..n {
                let v = a.sample([ri as f32 / last, gi as f32 / last, bi as f32 / last]);
                let o = b.sample(v.map(|c| c.clamp(0.0, 1.0)));
                out.push_str(&format!("{:.6} {:.6} {:.6}\n", o[0], o[1], o[2]));
            }
        }
    }
    std::fs::create_dir_all(path.parent().unwrap_or(dir))?;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// The transform alone.
fn resolve_transform(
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
    let lut = lut_file(curve, gamut, full_range, ev, dir).map_err(|e| log::warn!("color LUT: {e:#}")).ok()?;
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
const VERSION: u32 = 1;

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
    let m = mat(&RESOLVE_TOUCH, &to_rec709(gamut));
    let gain = 2f64.powf(f64::from(stops(exposure)));
    let mut out = String::with_capacity(SIZE * SIZE * SIZE * 26 + 200);
    out.push_str(&format!(
        "TITLE \"NAVP {} / {} to Rec.709\"\n# Generated by NAVP from the published curve and primaries; tone curve per channel in the camera's gamut, then to Rec.709 with color corrections, all matched to Resolve's CST; gamma 2.4; exposure {} EV.\nLUT_3D_SIZE {SIZE}\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n",
        curve.label(),
        gamut.label(),
        format_stops(exposure)
    ));
    let step = 1.0 / (SIZE - 1) as f64;
    let lin = |v: f64| gain * curve.to_linear(if full_range { v } else { (v * 876.0 + 64.0) / 1023.0 });
    let table: Vec<f64> = (0..SIZE).map(|i| tone(lin(i as f64 * step))).collect();
    for b in 0..SIZE {
        for g in 0..SIZE {
            for r in 0..SIZE {
                let o = shadows(soften(compress(mul(&m, [table[r], table[g], table[b]])))).map(encode);
                out.push_str(&format!("{:.6} {:.6} {:.6}\n", o[0], o[1], o[2]));
            }
        }
    }
    out
}

/// Scene light to display light, one channel. The display code value
/// (gamma 2.4) follows a smooth monotone curve through eight points spaced
/// evenly in stops from grey (−5.25 to +7.75). The points, `compress`,
/// `RESOLVE_TOUCH` and `soften` were fitted together to Resolve's Color
/// Space Transform (S-Gamut3 / S-Log3 to Rec.709 Gamma 2.4): its grey axis
/// held within 0.6/255 (grey that is off shows most), real frames (Kmeti 1,
/// every other one held back to check, sampled evenly across brightness,
/// since concert frames are mostly dark) and the colors of the LUT Resolve
/// generates from it below 60% chroma; `shadows` was fitted after them.
/// Held-back frames are 0.9/255 from Resolve on average, the whole LUT 2.2.
/// Fitting the whole LUT alone traded grey for extreme colors and looked
/// lighter; fitting frames alone fitted one scene and made the rest of the
/// LUT worse; lifting grey to help colored shadows looked lighter.
///
/// Applied to each channel in the camera's own gamut, before the matrix to
/// Rec.709, as Resolve does (the other places measured 4 to 10 times further
/// from it): a bright saturated light's strongest channel is pressed most,
/// so an orange LED stays orange. Pressed after the matrix, its green went
/// below zero and was cut, and it turned red.
fn tone(x: f64) -> f64 {
    tone_code(x).powf(2.4)
}

/// Stops from 18% grey of the first and last points, and the curve's
/// display code values there.
const TONE_FIRST: f64 = -5.25;
const TONE_LAST: f64 = 7.75;
const TONE_POINTS: [f64; 8] = [0.022367, 0.084101, 0.220159, 0.431708, 0.688822, 0.883573, 0.971042, 0.998875];

/// The display code value of scene light `x`: straight to black below the
/// first point, level above the last, and between them a monotone cubic
/// (Fritsch–Carlson slopes, the ends from three points, as SciPy's PCHIP).
fn tone_code(x: f64) -> f64 {
    let p = &TONE_POINTS;
    let last = p.len() - 1;
    let h = (TONE_LAST - TONE_FIRST) / last as f64;
    if x <= 0.0 {
        return 0.0;
    }
    let s = (x / 0.18).log2();
    if s <= TONE_FIRST {
        return p[0] * x / (0.18 * TONE_FIRST.exp2());
    }
    if s >= TONE_LAST {
        return p[last];
    }
    let delta: Vec<f64> = p.windows(2).map(|w| (w[1] - w[0]) / h).collect();
    let slope = |k: usize| -> f64 {
        if k == 0 || k == last {
            // Three-point end slope, kept monotone.
            let (d0, d1) = if k == 0 { (delta[0], delta[1]) } else { (delta[last - 1], delta[last - 2]) };
            let d = (3.0 * d0 - d1) / 2.0;
            if d.signum() != d0.signum() {
                0.0
            } else if d0.signum() != d1.signum() && d.abs() > 3.0 * d0.abs() {
                3.0 * d0
            } else {
                d
            }
        } else {
            let (a, b) = (delta[k - 1], delta[k]);
            if a * b <= 0.0 { 0.0 } else { 2.0 / (1.0 / a + 1.0 / b) }
        }
    };
    let k = (((s - TONE_FIRST) / h) as usize).min(last - 1);
    let t = (s - TONE_FIRST) / h - k as f64;
    let (y0, y1, m0, m1) = (p[k], p[k + 1], slope(k) * h, slope(k + 1) * h);
    let (t2, t3) = (t * t, t * t * t);
    (2.0 * t3 - 3.0 * t2 + 1.0) * y0 + (t3 - 2.0 * t2 + t) * m0 + (-2.0 * t3 + 3.0 * t2) * y1 + (t3 - t2) * m1
}

/// Colors at and past Rec.709's edge (a channel near or below zero after
/// the matrix) eased in: each channel's distance from the brightest, as a
/// fraction of it, is kept up to `TH` and compressed so that `LIM` lands on
/// the edge (ACES' gamut compression, power 1.2). Resolve keeps such
/// channels a little above zero, where cutting them made saturated dark
/// colors 5/255 darker than Resolve on Kmeti 1 frames.
/// `TH` and `LIM` were fitted with the tone curve (see `tone`).
fn compress(o: [f64; 3]) -> [f64; 3] {
    const TH: f64 = 0.729620;
    const LIM: f64 = 1.026520;
    const P: f64 = 1.2;
    let top = o[0].max(o[1]).max(o[2]);
    if top <= 1e-9 {
        return o;
    }
    let scale = (LIM - TH) / (((LIM - TH) / (1.0 - TH)).powf(P) - 1.0).powf(1.0 / P);
    o.map(|c| {
        let d = (top - c) / top;
        if d < TH {
            return c;
        }
        let x = (d - TH) / scale;
        top - (TH + scale * x / (1.0 + x.powf(P)).powf(1.0 / P)) * top
    })
}

/// A small correction in Rec.709 light after the matrix (each row sums to
/// 1, so grey stays grey), fitted with the tone curve (see `tone`): the
/// colors Resolve's transform gives differ from the colorimetric matrix by
/// 1–3%. Fitted on S-Gamut3 only, and applied to every gamut.
const RESOLVE_TOUCH: M3 =
    [[1.000702, 0.000645, -0.001348], [-0.012044, 1.009968, 0.002076], [-0.034054, 0.002444, 1.031610]];

/// Every color eased a little toward its brightest channel (about 2.7%,
/// slightly more the brighter it is; grey untouched), fitted with the tone
/// curve (see `tone`): Resolve's colors are that much less saturated than
/// the per-channel curve gives, most visibly in bright colors.
fn soften(o: [f64; 3]) -> [f64; 3] {
    const AMOUNT: f64 = 0.027241;
    const POWER: f64 = 0.132687;
    let top = o[0].max(o[1]).max(o[2]).clamp(0.0, 1.0);
    let s = AMOUNT * top.powf(POWER);
    o.map(|c| c + (top - c) * s)
}

/// Colored shadows as Resolve gives them: a color correction (each row of
/// `SHADOWS` sums to 0, so grey is untouched) whose weight is 1 at black and
/// falls off with Rec.709 luminance (to 1/e at 0.0233, about 53/255 on the
/// display). Fitted after the rest on Kmeti 1's dark frames and the LUT
/// Resolve generates: without it dark reds and magentas were 2–3/255
/// darker in red than Resolve.
fn shadows(o: [f64; 3]) -> [f64; 3] {
    const SHADOWS: M3 =
        [[0.380474, -0.364888, -0.015586], [0.030593, -0.050432, 0.019838], [-0.009600, -0.001543, 0.011143]];
    const FALL: f64 = 0.023298;
    let y = (0.2126 * o[0] + 0.7152 * o[1] + 0.0722 * o[2]).max(0.0);
    let w = (-y / FALL).exp();
    let d = mul(&SHADOWS, o);
    [0, 1, 2].map(|i| o[i] + w * d[i])
}

fn encode(x: f64) -> f64 {
    x.clamp(0.0, 1.0).powf(1.0 / 2.4)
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
    fn a_transform_table_is_undone_for_a_preview() {
        // Log-like: shadows lifted, channels mixed a little.
        let t = super::CpuLut::from_fn(33, |c| {
            let l = c.map(|v| (v * 0.9 + 0.05).powf(0.6));
            [0.9 * l[0] + 0.1 * l[1], 0.05 * l[0] + 0.9 * l[1] + 0.05 * l[2], 0.1 * l[1] + 0.9 * l[2]]
        });
        let mut worst = 0f32;
        let mut guess = [0f32; 3];
        for i in 0..1000 {
            let x = [(i % 10) as f32 / 9.0, ((i / 10) % 10) as f32 / 9.0, (i / 100) as f32 / 9.0];
            let y = t.sample(x);
            let back = t.invert(y, guess);
            guess = back;
            let again = t.sample(back);
            worst = worst.max((0..3).map(|k| (again[k] - y[k]).abs()).fold(0.0, f32::max));
        }
        assert!(worst < 1.0 / 512.0, "worst {worst}");
    }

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
            // Canon and Apple give grey as video-range IRE (Canon Log 2:
            // 39.2%, Canon Log 3: 32.8%).
            (LogCurve::CanonLog2, 0.392 * 876.0 + 64.0),
            (LogCurve::CanonLog3, 0.328 * 876.0 + 64.0),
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
        // The curve's points agree with SciPy's PCHIP through them.
        for (stop, code) in
            [(-4.0, 0.057810), (-1.0, 0.273255), (0.0, 0.391522), (0.5, 0.454764), (3.0, 0.786737), (6.0, 0.973472)]
        {
            let v = tone_code(0.18 * f64::exp2(stop));
            assert!((v - code).abs() < 1e-5, "{stop}: {v} vs {code}");
        }
        // Grey on the display: 39%, as in Resolve.
        let v = encode(tone(0.18));
        assert!((0.38..0.40).contains(&v), "{v}");
        assert!(shadows([0.01, 0.01, 0.01]).iter().all(|c| (c - 0.01).abs() < 1e-8));
        for row in RESOLVE_TOUCH {
            assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-5);
        }
        assert!(encode(tone(40.0)) <= 1.0 && encode(tone(-1.0)) == 0.0);
        // Kmeti 1's orange LED frame (S-Log3 code values 890, 597, 0 in
        // S-Gamut3) stays orange: green well above zero next to red.
        let lin = |c: f64| tone(LogCurve::SLog3.to_linear(c / 1023.0));
        let o = compress(mul(&to_rec709(Gamut::SGamut3), [lin(890.0), lin(597.0), lin(0.0)])).map(encode);
        assert!(o[0] > 0.9 && (0.3..0.9).contains(&(o[1] / o[0])), "{o:?}");
        // Grey and in-gamut colors pass the compression untouched; a channel
        // a little below zero is lifted into the gamut, one near zero up.
        assert_eq!(compress([0.2, 0.2, 0.2]), [0.2, 0.2, 0.2]);
        assert_eq!(compress([0.5, 0.2, 0.3]), [0.5, 0.2, 0.3]);
        let c = compress([0.5, -0.01, 0.01]);
        assert!(c[0] == 0.5 && c[1] > 0.0 && c[1] < c[2] && c[2] > 0.01, "{c:?}");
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
    if let Some((camera, full_range)) = super::probe::cached_color(path) {
        return resolve_transform(choice, camera.as_ref(), full_range, exposure, dir);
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
    resolve_transform(choice, camera.as_ref(), full_range, exposure, dir)
}

/// The player's own choice, for pictures made without a player (thumbnails):
/// set with each engine configuration (`Player::set_config`).
type Defaults = (ColorTransform, Style, f32, PathBuf);
static DEFAULTS: parking_lot::Mutex<Option<Defaults>> = parking_lot::Mutex::new(None);

pub fn set_defaults(choice: &ColorTransform, style: &Style, exposure: f32, dir: &Path) {
    *DEFAULTS.lock() = Some((choice.clone(), style.clone(), exposure, dir.to_path_buf()));
}

/// A .cube LUT applied on the CPU, for small pictures (thumbnails).
#[derive(Debug)]
pub struct CpuLut {
    size: usize,
    /// Red fastest, as in the file.
    data: Vec<[f32; 3]>,
}

impl CpuLut {
    /// A table of `n` points a side made by `f` (inputs 0..1).
    pub fn from_fn(n: usize, f: impl Fn([f32; 3]) -> [f32; 3]) -> Self {
        let last = (n - 1) as f32;
        let mut data = Vec::with_capacity(n * n * n);
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    data.push(f([r as f32 / last, g as f32 / last, b as f32 / last]));
                }
            }
        }
        Self { size: n, data }
    }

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

    /// The table at `rgb` (0..1, trilinear).
    pub fn sample(&self, rgb: [f32; 3]) -> [f32; 3] {
        let n = self.size;
        let last = (n - 1) as f32;
        let split = |v: f32| {
            let x = v.clamp(0.0, 1.0) * last;
            let i = (x.floor() as usize).min(n - 2);
            (i, x - i as f32)
        };
        let ((r, fr), (g, fg), (b, fb)) = (split(rgb[0]), split(rgb[1]), split(rgb[2]));
        let at = |r: usize, g: usize, b: usize| self.data[(b * n + g) * n + r];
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
        out
    }

    /// The input this table turns into `y`, about (Newton's method from
    /// `guess`, on the table as sampled); outputs it never gives (clipped)
    /// come out near the nearest it does.
    pub fn invert(&self, y: [f32; 3], guess: [f32; 3]) -> [f32; 3] {
        let h = 0.5 / (self.size - 1) as f32;
        let mut x = guess;
        for _ in 0..12 {
            let t = self.sample(x);
            let e = [y[0] - t[0], y[1] - t[1], y[2] - t[2]];
            if e.iter().all(|v| v.abs() < 1e-4) {
                break;
            }
            // The Jacobian, column by column.
            let mut j = [[0f32; 3]; 3];
            for (i, col) in j.iter_mut().enumerate() {
                let (mut lo, mut hi) = (x, x);
                lo[i] = (x[i] - h).max(0.0);
                hi[i] = (x[i] + h).min(1.0);
                let (a, b) = (self.sample(lo), self.sample(hi));
                let d = (hi[i] - lo[i]).max(1e-6);
                *col = [0, 1, 2].map(|k| (b[k] - a[k]) / d);
            }
            // Solve J·dx = e (columns j[i]) by Cramer's rule.
            let m = |r: usize, c: usize| j[c][r];
            let det3 = |a: [[f32; 3]; 3]| {
                a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
                    + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
            };
            let rows = [[m(0, 0), m(0, 1), m(0, 2)], [m(1, 0), m(1, 1), m(1, 2)], [m(2, 0), m(2, 1), m(2, 2)]];
            let det = det3(rows);
            let dx = if det.abs() > 1e-6 {
                [0, 1, 2].map(|c| {
                    let mut a = rows;
                    for (r, row) in a.iter_mut().enumerate() {
                        row[c] = e[r];
                    }
                    det3(a) / det
                })
            } else {
                e.map(|v| v * 0.5)
            };
            x = [0, 1, 2].map(|k| (x[k] + dx[k].clamp(-0.25, 0.25)).clamp(0.0, 1.0));
        }
        x
    }

    /// The table as RGBA8 (red fastest), for the GPU, and its size.
    pub fn rgba8(&self) -> (u32, Vec<u8>) {
        let mut out = Vec::with_capacity(self.data.len() * 4);
        for c in &self.data {
            out.extend(c.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
            out.push(255);
        }
        (self.size as u32, out)
    }

    /// `mix` of the table over 8-bit BGRA pixels (trilinear).
    fn apply_bgra_part(&self, pixels: &mut [u8], mix: f32) {
        let n = self.size;
        let last = (n - 1) as f32;
        let steps: Vec<(usize, f32)> = (0..256)
            .map(|v| {
                let x = v as f32 / 255.0 * last;
                let i = (x.floor() as usize).min(n - 2);
                (i, x - i as f32)
            })
            .collect();
        let at = |r: usize, g: usize, b: usize| self.data[(b * n + g) * n + r];
        for p in pixels.as_chunks_mut::<4>().0 {
            let (b, fb) = steps[p[0] as usize];
            let (g, fg) = steps[p[1] as usize];
            let (r, fr) = steps[p[2] as usize];
            let mut out = [0f32; 3];
            for (db, wb) in [(0, 1.0 - fb), (1, fb)] {
                for (dg, wg) in [(0, 1.0 - fg), (1, fg)] {
                    let w0 = wb * wg;
                    let c0 = at(r, g + dg, b + db);
                    let c1 = at(r + 1, g + dg, b + db);
                    for k in 0..3 {
                        out[k] += w0 * (c0[k] * (1.0 - fr) + c1[k] * fr);
                    }
                }
            }
            // RGB out into BGR.
            for (k, i) in [(0, 2), (1, 1), (2, 0)] {
                let v = f32::from(p[i]) / 255.0;
                let v = v + (out[k] - v) * mix;
                p[i] = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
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
    let (mut choice, mut style, mut exposure, dir) = DEFAULTS.lock().clone()?;
    let own = super::media_settings::resolve(path);
    if let Some(c) = own.color {
        choice = c;
    }
    if let Some(s) = own.style {
        style = s;
    }
    if let Some(ev) = own.exposure {
        exposure = ev;
    }
    if choice == ColorTransform::Off && style == Style::Off {
        return None;
    }
    let key = (
        path.to_path_buf(),
        format!(
            "{} {} {}",
            serde_json::to_string(&choice).unwrap_or_default(),
            serde_json::to_string(&style).unwrap_or_default(),
            stops(exposure)
        ),
    );
    let cached = FILES.lock().get_or_insert_with(HashMap::new).get(&key).cloned();
    match cached {
        Some(lut) => lut,
        None => {
            let base = if choice == ColorTransform::Off { None } else { for_file(path, &choice, exposure, &dir) };
            // A file (Export Video's graphs read one): made in the cache.
            let lut = with_style(base, &style, &looks_cache()).map(|r| r.lut);
            FILES.lock().get_or_insert_with(HashMap::new).insert(key, lut.clone());
            lut
        }
    }
}

/// The color transform alone the player would apply to `path` (no
/// creative look), as a table: the looks window lays each look over it.
pub fn transform_table(path: &Path) -> Option<CpuLut> {
    let (mut choice, _, mut exposure, dir) = DEFAULTS.lock().clone()?;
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
    let lut = for_file(path, &choice, exposure, &dir)?.lut;
    CpuLut::parse(&std::fs::read_to_string(lut).ok()?)
}

/// Where LUTs made only for a while go (an export's transform and look in
/// one): NAVP's cache, files unused for a week removed.
fn looks_cache() -> PathBuf {
    static CLEANED: std::sync::Once = std::sync::Once::new();
    let dir = crate::settings::cache_root().join("luts");
    CLEANED.call_once(|| {
        let looks = dir.join("looks");
        let _ = std::thread::Builder::new().name("lut-cache".into()).spawn(move || {
            let week = std::time::Duration::from_secs(7 * 24 * 3600);
            for e in std::fs::read_dir(&looks).into_iter().flatten().flatten() {
                let old =
                    e.metadata().ok().and_then(|m| m.accessed().or(m.modified()).ok()).and_then(|t| t.elapsed().ok());
                if old.is_some_and(|d| d > week) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        });
    });
    dir
}

/// The transform and look a file's thumbnails go through, as one table in
/// memory (no file written).
pub fn thumbnail_lut(path: &Path) -> Option<std::sync::Arc<CpuLut>> {
    use std::collections::HashMap;
    use std::sync::Arc;
    type Key = (PathBuf, String);
    static TABLES: parking_lot::Mutex<Option<HashMap<Key, Option<Arc<CpuLut>>>>> = parking_lot::Mutex::new(None);
    let (mut choice, mut style, mut exposure, dir) = DEFAULTS.lock().clone()?;
    let own = super::media_settings::resolve(path);
    if let Some(c) = own.color {
        choice = c;
    }
    if let Some(s) = own.style {
        style = s;
    }
    if let Some(ev) = own.exposure {
        exposure = ev;
    }
    if choice == ColorTransform::Off && style == Style::Off {
        return None;
    }
    let key = (
        path.to_path_buf(),
        format!(
            "{} {} {}",
            serde_json::to_string(&choice).unwrap_or_default(),
            serde_json::to_string(&style).unwrap_or_default(),
            stops(exposure)
        ),
    );
    if let Some(t) = TABLES.lock().get_or_insert_with(HashMap::new).get(&key) {
        return t.clone();
    }
    let transform = thumbnail_transform(path, &choice, exposure, &dir, true).flatten();
    let look = style.in_memory();
    let table = match (transform, look) {
        (None, None) => None,
        (Some(t), None) => Some(t),
        (t, Some(l)) => {
            let n = t.as_ref().map_or(33, |t| t.size.max(33));
            Some(Arc::new(CpuLut::from_fn(n, |c| {
                let c = t.as_ref().map_or(c, |t| t.sample(c).map(|v| v.clamp(0.0, 1.0)));
                l.sample(c)
            })))
        }
    };
    let mut kept = TABLES.lock();
    let kept = kept.get_or_insert_with(HashMap::new);
    // One per file and look: those no longer in use go once there are many.
    if kept.len() >= 64 {
        kept.retain(|_, t| t.as_ref().is_some_and(|t| Arc::strong_count(t) > 1));
    }
    kept.insert(key, table.clone());
    table
}

/// `path`'s color transform as a table, kept (per file, transform and
/// exposure). `None` when it isn't made yet and `make` is false (making it
/// may write a .cube file: not on the UI's thread); `Some(None)`: none.
fn thumbnail_transform(
    path: &Path,
    choice: &ColorTransform,
    exposure: f32,
    dir: &Path,
    make: bool,
) -> Option<Option<std::sync::Arc<CpuLut>>> {
    use std::collections::HashMap;
    use std::sync::Arc;
    type Kept = HashMap<(PathBuf, String), Option<Arc<CpuLut>>>;
    static KEPT: parking_lot::Mutex<Option<Kept>> = parking_lot::Mutex::new(None);
    if *choice == ColorTransform::Off {
        return Some(None);
    }
    let key =
        (path.to_path_buf(), format!("{} {}", serde_json::to_string(choice).unwrap_or_default(), stops(exposure)));
    if let Some(t) = KEPT.lock().get_or_insert_with(HashMap::new).get(&key) {
        return Some(t.clone());
    }
    if !make {
        return None;
    }
    let table = for_file(path, choice, exposure, dir).and_then(|r| {
        let t = std::fs::read_to_string(&r.lut).ok().and_then(|text| CpuLut::parse(&text));
        if t.is_none() {
            log::warn!("could not read LUT {}", r.lut.display());
        }
        t.map(Arc::new)
    });
    let mut kept = KEPT.lock();
    let kept = kept.get_or_insert_with(HashMap::new);
    if kept.len() >= 64 {
        kept.retain(|_, t| t.as_ref().is_some_and(|t| Arc::strong_count(t) > 1));
    }
    kept.insert(key, table.clone());
    Some(table)
}

/// What `path`'s timeline pictures are drawn through now: its transform
/// and look as one table (the look's intensity as its mix when there is no
/// transform). Made at once (a look over a transform already made is
/// about a millisecond), so it changes with the video's picture; `None`
/// while the transform isn't made yet ([`thumbnail_lut`] makes it, off the
/// UI's thread), `Some(None)` when nothing applies.
pub fn thumbnail_table_now(path: &Path, look: Option<&Style>) -> Option<Option<std::sync::Arc<LookTable>>> {
    use std::collections::HashMap;
    use std::sync::Arc;
    // The parts are held with it, so their addresses stay theirs.
    type Both = HashMap<(usize, usize, u32), (Arc<LookTable>, Arc<CpuLut>, Arc<CpuLut>)>;
    static BOTH: parking_lot::Mutex<Option<Both>> = parking_lot::Mutex::new(None);
    let Some((mut choice, mut style, mut exposure, dir)) = DEFAULTS.lock().clone() else { return Some(None) };
    let own = super::media_settings::resolve(path);
    if let Some(c) = own.color {
        choice = c;
    }
    if let Some(s) = own.style {
        style = s;
    }
    if let Some(ev) = own.exposure {
        exposure = ev;
    }
    if let Some(look) = look {
        style = look.clone();
    }
    let transform = thumbnail_transform(path, &choice, exposure, &dir, false)?;
    let look = style.in_memory();
    Some(match (transform, look) {
        (None, None) => None,
        (Some(t), None) => Some(Arc::new(LookTable { table: t, mix: 1.0 })),
        (None, Some(l)) => Some(Arc::new(l)),
        (Some(t), Some(l)) => {
            let key = (Arc::as_ptr(&t) as usize, Arc::as_ptr(&l.table) as usize, l.mix.to_bits());
            if let Some((both, ..)) = BOTH.lock().get_or_insert_with(HashMap::new).get(&key) {
                return Some(Some(both.clone()));
            }
            let n = t.size.max(33);
            let table = Arc::new(CpuLut::from_fn(n, |c| l.sample(t.sample(c).map(|v| v.clamp(0.0, 1.0)))));
            let both = Arc::new(LookTable { table, mix: 1.0 });
            let mut kept = BOTH.lock();
            let kept = kept.get_or_insert_with(HashMap::new);
            // Those no picture is drawn through any more go.
            kept.retain(|_, (b, ..)| Arc::strong_count(b) > 1);
            kept.insert(key, (both.clone(), t, l.table));
            Some(both)
        }
    })
}

/// What `path`'s thumbnails are colored with now (transform, look,
/// exposure) as a number: pictures made with another are made again.
pub fn thumbnail_look_key(path: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let Some((mut choice, mut style, mut exposure, _)) = DEFAULTS.lock().clone() else { return 0 };
    let own = super::media_settings::resolve(path);
    if let Some(c) = own.color {
        choice = c;
    }
    if let Some(s) = own.style {
        style = s;
    }
    if let Some(ev) = own.exposure {
        exposure = ev;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(&choice).unwrap_or_default().hash(&mut h);
    serde_json::to_string(&style).unwrap_or_default().hash(&mut h);
    stops(exposure).to_bits().hash(&mut h);
    h.finish()
}

/// RGBA thumbnail pixels to BGRA (as pictures are drawn), untouched: the
/// playlist and collection show the pictures as recorded, as a transform or
/// look set on a collection or globally would otherwise redo every row.
pub fn thumbnail_plain_bgra(pixels: &mut [u8]) {
    for p in pixels.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
}

/// A thumbnail of `path` (RGBA) to BGRA, untouched, over its backdrop
/// where it is transparent (for what draws no backdrop beneath).
pub fn thumbnail_flat_bgra(path: &Path, image: &mut image::RgbaImage) {
    let (w, h) = image.dimensions();
    super::alpha::flatten(image.as_mut(), w, h, super::alpha::backdrop_for(path));
    thumbnail_plain_bgra(image.as_mut());
}

/// A thumbnail of `path` (RGBA) to BGRA (as pictures are drawn), with the
/// file's color transform applied, then laid over its backdrop where it
/// is transparent (so the transform doesn't color the backdrop).
pub fn thumbnail_to_bgra(path: &Path, image: &mut image::RgbaImage) {
    if let Some(lut) = thumbnail_lut(path) {
        lut.apply_rgba(image.as_mut());
    }
    thumbnail_flat_bgra(path, image);
}

#[cfg(test)]
mod cpu_tests {
    use super::*;

    /// A .cube of `n` points per side doing `f`.
    fn table(n: usize, f: impl Fn([f32; 3]) -> [f32; 3]) -> String {
        let mut out = format!("TITLE \"test\"\nLUT_3D_SIZE {n}\n");
        let last = (n - 1) as f32;
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    let o = f([r as f32 / last, g as f32 / last, b as f32 / last]);
                    out.push_str(&format!("{} {} {}\n", o[0], o[1], o[2]));
                }
            }
        }
        out
    }

    #[test]
    fn a_look_after_the_transform_is_one_lut_of_both() {
        let dir = std::env::temp_dir().join(format!("navp-look-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("base.cube");
        std::fs::write(&base, cube(LogCurve::SLog3, Gamut::SGamut3Cine, false, 0.0)).unwrap();
        // A look: warmer (red up, blue down), on its own 17-point grid.
        let look = dir.join("Warm.cube");
        std::fs::write(&look, table(17, |[r, g, b]| [(r * 1.1).min(1.0), g, b * 0.9])).unwrap();
        let style = Style::Lut { path: look.clone(), amount: 100 };
        // Without a transform: the look's own file.
        // (Named by the file's TITLE, not its file name.)
        let alone = with_style(None, &style, &dir).unwrap();
        assert_eq!(alone.lut, look);
        assert_eq!(alone.label, "look “test”");
        // With one: a LUT of both, made once.
        let b = Resolved { lut: base.clone(), label: "S-Log3".into(), log: None };
        let both = with_style(Some(b.clone()), &style, &dir).unwrap();
        assert_ne!(both.lut, base);
        assert_eq!(both.label, "S-Log3 + look “test”");
        assert_eq!(with_style(Some(b.clone()), &style, &dir).unwrap().lut, both.lut);
        let (t, w, l) = (
            CpuLut::parse(&std::fs::read_to_string(&base).unwrap()).unwrap(),
            CpuLut::parse(&std::fs::read_to_string(&look).unwrap()).unwrap(),
            CpuLut::parse(&std::fs::read_to_string(&both.lut).unwrap()).unwrap(),
        );
        for rgb in [[0.4f32, 0.4, 0.4], [0.6, 0.3, 0.2], [0.2, 0.5, 0.7]] {
            let want = w.sample(t.sample(rgb).map(|c| c.clamp(0.0, 1.0)));
            let got = l.sample(rgb);
            for k in 0..3 {
                assert!((want[k] - got[k]).abs() < 0.01, "{rgb:?}: {got:?} vs {want:?}");
            }
        }
        // A look that can't be read leaves the transform.
        std::fs::write(dir.join("bad.cube"), "LUT_1D_SIZE 2\n0 0 0\n1 1 1\n").unwrap();
        let bad = Style::Lut { path: dir.join("bad.cube"), amount: 100 };
        assert_eq!(with_style(Some(b.clone()), &bad, &dir).unwrap().lut, base);
        assert_eq!(with_style(Some(b), &Style::Off, &dir).unwrap().lut, base);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
        assert!((92..110).contains(&px[1]), "{px:?}");
        // Less exposure, darker.
        let dark = CpuLut::parse(&cube(LogCurve::SLog3, Gamut::SGamut3Cine, true, -1.7)).unwrap();
        let mut d = [g, g, g, 255];
        dark.apply_rgba(&mut d);
        assert!(d[1] + 15 < px[1], "{d:?} vs {px:?}");
    }
}
