//! Loudness by the time of day: the day split into periods the user names
//! (Day, Evening, Night…), each with the loudness normalized files play at
//! and how wide their range may be. A file whose loudness range is wider
//! than the period allows is ridden like a mixer's fader: its quiet
//! passages raised, its loud ones lowered, along a gain curve planned ahead
//! from the loudness measurement's 100 ms stretches (`loudness::Levels`),
//! so the gain comes down before a loud passage rather than after it, and
//! goes back slowly. The limiter then takes what peaks are left.
//!
//! Only playback: exports and a sequence's clips play as recorded (a
//! sequence sets its own level, `media_overrides`).

use super::loudness::{self, Leveling, Levels, Loudness};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A part of the day.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Period {
    pub name: String,
    /// When it starts: minutes after midnight, local time.
    pub start: u16,
    /// The loudness normalized files play at, LUFS.
    pub target: f32,
    /// How far apart quiet and loud passages may be (loudness range, LU);
    /// none: as far as they are.
    pub range: Option<f32>,
    /// Off: kept in the list, never in force (the one before it goes on).
    pub enabled: bool,
}

impl Default for Period {
    fn default() -> Self {
        Self { name: "Day".into(), start: 7 * 60, target: -14.0, range: None, enabled: true }
    }
}

/// Day, evening and night, the day's loudness `day` (LUFS).
pub fn default_periods(day: f32) -> Vec<Period> {
    vec![
        Period { name: "Day".into(), start: 7 * 60, target: day, range: None, enabled: true },
        Period { name: "Evening".into(), start: 20 * 60, target: day - 2.0, range: Some(12.0), enabled: true },
        Period { name: "Night".into(), start: 22 * 60, target: day - 6.0, range: Some(8.0), enabled: true },
    ]
}

/// Seconds since 1970 now.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// How far local time is ahead of UTC at `utc` (seconds).
pub fn local_offset(utc: i64) -> i64 {
    #[cfg(unix)]
    {
        let time = utc as libc::time_t;
        let mut local = unsafe { std::mem::zeroed::<libc::tm>() };
        if !unsafe { libc::localtime_r(&time, &mut local) }.is_null() {
            return local.tm_gmtoff;
        }
    }
    #[cfg(windows)]
    {
        // Now's offset (summer time or not), which is what periods need.
        use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        let _ = utc;
        let mut tz = TIME_ZONE_INFORMATION::default();
        let id = unsafe { GetTimeZoneInformation(&mut tz) };
        let bias = tz.Bias + if id == 2 { tz.DaylightBias } else { tz.StandardBias };
        return -i64::from(bias) * 60;
    }
    #[allow(unreachable_code)]
    {
        let _ = utc;
        0
    }
}

/// Minutes after local midnight at `utc`.
pub fn local_minutes(utc: i64) -> u16 {
    ((utc + local_offset(utc)).rem_euclid(86_400) / 60) as u16
}

/// The period of `periods` at `minutes` after midnight: the one that
/// started last (before the first one of the day, the day's last one).
/// Periods switched off don't count; with none on, the first is in force.
pub fn period_at(periods: &[Period], minutes: u16) -> Option<&Period> {
    let on = || periods.iter().filter(|p| p.enabled);
    on().filter(|p| p.start <= minutes)
        .max_by_key(|p| p.start)
        .or_else(|| on().max_by_key(|p| p.start))
        .or_else(|| periods.first())
}

/// When the next period starts after `utc` (seconds since 1970); none
/// with fewer than two periods.
pub fn next_change(periods: &[Period], utc: i64) -> Option<i64> {
    if periods.iter().filter(|p| p.enabled).count() < 2 {
        return None;
    }
    let now = i64::from(local_minutes(utc));
    let wait = periods
        .iter()
        .filter(|p| p.enabled)
        .map(|p| (i64::from(p.start) - now).rem_euclid(24 * 60))
        .filter(|&m| m > 0)
        .min()
        .unwrap_or(24 * 60);
    Some(utc - utc.rem_euclid(60) + wait * 60)
}

/// The period in force: the one chosen by hand until the next period
/// starts, else the clock's (or the first, when the clock isn't followed).
pub fn period_now(cfg: &super::EngineConfig, utc: i64) -> Option<Period> {
    period_for(&cfg.loudness_periods, cfg.loudness_by_time, cfg.loudness_period_chosen.as_ref(), utc)
}

/// [`period_now`] from its parts.
pub fn period_for(periods: &[Period], by_time: bool, chosen: Option<&(String, i64)>, utc: i64) -> Option<Period> {
    if let Some((name, until)) = chosen
        && utc < *until
        && let Some(p) = periods.iter().find(|p| &p.name == name)
    {
        return Some(p.clone());
    }
    if !by_time {
        return periods.iter().find(|p| p.enabled).or(periods.first()).cloned();
    }
    period_at(periods, local_minutes(utc)).cloned()
}

/// How a period's range is kept to: the planned ride (measured files
/// only), a compressor as it plays, or not at all (the gain and the
/// limiter alone).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Method {
    #[default]
    Ride,
    Compressor,
    LimiterOnly,
}

impl Method {
    pub const ALL: [Method; 3] = [Method::Ride, Method::Compressor, Method::LimiterOnly];

    pub fn name(self) -> &'static str {
        match self {
            Method::Ride => "Riding the level (planned, gentle)",
            Method::Compressor => "Compressor (as it plays)",
            Method::LimiterOnly => "Limiter only (range kept)",
        }
    }
}

/// How a file plays: its gain (dB), the curve riding it (dB per stretch,
/// added to the gain; none when its range fits), whether the limiter
/// presses its peaks, and the period it plays in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Leveled {
    pub gain: f32,
    pub curve: Option<Arc<Vec<f32>>>,
    pub limits: bool,
    pub period: Option<Period>,
    /// The compressor narrowing it as it plays (`Method::Compressor`).
    pub compressor: Option<super::compressor::Settings>,
}

impl Leveled {
    /// The whole gain at stretch `i` (dB).
    pub fn at(&self, i: usize) -> f32 {
        self.gain + self.curve.as_ref().and_then(|c| c.get(i)).copied().unwrap_or(0.0)
    }
}

/// How `leveling` plays a file measured as `l` with stretches `levels`
/// (the ride needs them; without, only the gain) in `period`.
pub fn level(
    leveling: Leveling,
    l: Option<Loudness>,
    levels: Option<&Levels>,
    period: Option<&Period>,
    most: f32,
    method: Method,
) -> Leveled {
    let (target, range) = period.map_or((-14.0, None), |p| (p.target, p.range));
    let range = if method == Method::LimiterOnly { None } else { range };
    match leveling {
        Leveling::AsRecorded => Leveled { period: period.cloned(), ..Leveled::default() },
        Leveling::Gain { db } => {
            Leveled { gain: db.clamp(-40.0, 24.0), limits: true, period: period.cloned(), ..Leveled::default() }
        }
        Leveling::Normalized | Leveling::NormalizedFull => {
            let range = if leveling == Leveling::Normalized { range } else { None };
            // The compressor needs no measurement (streams, discs).
            let compressor = match (method, range) {
                (Method::Compressor, Some(r)) => {
                    super::compressor::Settings::for_range(target, r, levels.and_then(|lv| lv.range()))
                }
                _ => None,
            };
            let Some(l) = l else {
                return Leveled { limits: true, period: period.cloned(), compressor, ..Leveled::default() };
            };
            let planned = match method {
                Method::Ride => range.and_then(|r| levels.and_then(|lv| plan(lv, l, r))),
                _ => None,
            };
            let gain = match &planned {
                Some((curve, integrated)) => {
                    // The peaks as ridden decide how far the limiter presses.
                    let lifted = levels.map_or(l.peak_db, |lv| {
                        (0..lv.len()).filter(|&i| lv.heard(i)).map(|i| lv.peak_db(i) + curve[i]).fold(-120.0, f32::max)
                    });
                    (target - integrated).min(loudness::CEILING_DB - lifted + most.max(0.0)).clamp(-24.0, 24.0)
                }
                None => loudness::gain_db(l, target, most),
            };
            Leveled {
                gain,
                curve: planned.map(|(c, _)| Arc::new(c)),
                limits: true,
                period: period.cloned(),
                compressor,
            }
        }
    }
}

/// Far quieter than the file (LU below its loudness): silence and room
/// noise, never raised.
const FLOOR: f32 = 30.0;
/// The most a quiet passage is raised, and a loud one lowered (dB).
const MOST_LIFT: f32 = 8.0;
const MOST_CUT: f32 = 20.0;
/// How fast the gain falls before a loud passage, and rises after it (dB a
/// second).
const FALL: f32 = 8.0;
const RISE: f32 = 2.0;

/// The curve bringing `levels`' range within `range` LU (dB per stretch),
/// and the file's loudness once ridden; none when it is within already.
fn plan(levels: &Levels, l: Loudness, range: f32) -> Option<(Vec<f32>, f32)> {
    let wide = levels.range()?;
    if wide <= range || l.lufs <= -70.0 {
        return None;
    }
    let n = levels.len();
    let k = (range / wide).clamp(0.05, 1.0);
    let center = l.lufs;
    // Short-term loudness (3 s around each stretch).
    let mut sums = vec![0.0f64; n + 1];
    for i in 0..n {
        sums[i + 1] = sums[i] + levels.energy(i);
    }
    const HALF: usize = 15;
    let mut curve: Vec<f32> = (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(HALF), (i + HALF + 1).min(n));
            let e = (sums[b] - sums[a]) / (b - a) as f64;
            if e <= 0.0 {
                return 0.0;
            }
            let s = (-0.691 + 10.0 * e.log10()) as f32;
            let d = s - center;
            let mut g = d * (k - 1.0);
            // Quiet passages are raised, less as they near room noise.
            if d < 0.0 {
                let fade = ((d + FLOOR) / (FLOOR * 0.5)).clamp(0.0, 1.0);
                g = (g * fade).min(MOST_LIFT);
            }
            g.max(-MOST_CUT)
        })
        .collect();
    // Back slowly after a loud passage (forward), and down before it
    // (backward), as a hand on a fader that knows what comes.
    let (rise, fall) = (RISE * Levels::STRETCH as f32, FALL * Levels::STRETCH as f32);
    for i in 1..n {
        curve[i] = curve[i].min(curve[i - 1] + rise);
    }
    for i in (0..n.saturating_sub(1)).rev() {
        curve[i] = curve[i].min(curve[i + 1] + fall);
    }
    let ridden: Vec<f64> = (0..n).map(|i| levels.energy(i) * 10f64.powf(f64::from(curve[i]) / 10.0)).collect();
    Some((curve, loudness::integrated(&ridden) as f32))
}

/// The curve being ridden in a session, as its decoder thread applies it:
/// the one before it fading out over a transition (a new period comes in
/// gradually).
pub struct Riding {
    now: Option<Arc<Vec<f32>>>,
    before: Option<Arc<Vec<f32>>>,
    since: Instant,
    over: Duration,
}

impl Default for Riding {
    fn default() -> Self {
        Self { now: None, before: None, since: Instant::now(), over: Duration::ZERO }
    }
}

impl Riding {
    /// Rides `curve` from now, taking `over` to come in fully.
    pub fn set(&mut self, curve: Option<Arc<Vec<f32>>>, over: Duration) {
        if self.now == curve {
            return;
        }
        self.before = if over.is_zero() { None } else { self.now.take() };
        self.now = curve;
        self.since = Instant::now();
        self.over = over;
    }

    /// The ride's gain at `t` seconds into the file (dB).
    pub fn gain_db(&self, t: f64) -> f32 {
        let at = |c: &Option<Arc<Vec<f32>>>| c.as_ref().map_or(0.0, |c| sample(c, t));
        let now = at(&self.now);
        let w = if self.over.is_zero() {
            1.0
        } else {
            (self.since.elapsed().as_secs_f32() / self.over.as_secs_f32()).min(1.0)
        };
        if w >= 1.0 || self.before.is_none() { now } else { at(&self.before) * (1.0 - w) + now * w }
    }

    /// Nothing to ride.
    pub fn idle(&self) -> bool {
        self.now.is_none() && self.before.is_none()
    }
}

/// A curve's value at `t` seconds (between its stretches' middles).
fn sample(c: &[f32], t: f64) -> f32 {
    if c.is_empty() {
        return 0.0;
    }
    let x = (t / Levels::STRETCH - 0.5).max(0.0);
    let i = (x as usize).min(c.len() - 1);
    let j = (i + 1).min(c.len() - 1);
    let f = (x - i as f64).clamp(0.0, 1.0) as f32;
    c[i] * (1.0 - f) + c[j] * f
}

/// The stretches of `path`'s stream kept in memory for the session riding
/// it (read once).
#[derive(Default)]
pub struct LevelsCache {
    key: Option<(std::path::PathBuf, usize)>,
    levels: Option<Arc<Levels>>,
}

impl LevelsCache {
    pub fn get(&mut self, path: &Path, stream: usize, dir: &Path) -> Option<Arc<Levels>> {
        let key = (path.to_path_buf(), stream);
        if self.key.as_ref() != Some(&key) || self.levels.is_none() {
            self.levels = loudness::levels_or_measure(path, stream, dir).map(Arc::new);
            self.key = Some(key);
        }
        self.levels.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_period_is_the_one_that_started_last() {
        let p = default_periods(-14.0);
        assert_eq!(period_at(&p, 12 * 60).unwrap().name, "Day");
        assert_eq!(period_at(&p, 21 * 60).unwrap().name, "Evening");
        assert_eq!(period_at(&p, 23 * 60).unwrap().name, "Night");
        // After midnight, before the day starts: still the night.
        assert_eq!(period_at(&p, 3 * 60).unwrap().name, "Night");
        assert!(period_at(&[], 0).is_none());
        // The evening switched off: the day goes on until the night.
        let mut q = p.clone();
        q[1].enabled = false;
        assert_eq!(period_at(&q, 21 * 60).unwrap().name, "Day");
    }

    /// 100 ms stretches: a minute of quiet talk at −35, then a minute of
    /// loud music at −12, then talk again.
    fn film() -> Levels {
        let mut l = Levels::default();
        for (lufs, secs) in [(-35.0, 60), (-12.0, 60), (-35.0, 60)] {
            for _ in 0..secs * 10 {
                l.push_for_test(lufs, lufs as f32 + 10.0);
            }
        }
        l
    }

    #[test]
    fn a_wide_range_is_narrowed_at_night_and_kept_by_day() {
        let levels = film();
        let wide = levels.range().unwrap();
        assert!(wide > 20.0, "{wide}");
        let l = Loudness {
            lufs: loudness::integrated(&(0..levels.len()).map(|i| levels.energy(i)).collect::<Vec<_>>()) as f32,
            peak_db: -2.0,
        };
        let day =
            level(Leveling::Normalized, Some(l), Some(&levels), Some(&default_periods(-14.0)[0]), 6.0, Method::Ride);
        assert!(day.curve.is_none());
        let night_period = &default_periods(-14.0)[2];
        let night = level(Leveling::Normalized, Some(l), Some(&levels), Some(night_period), 6.0, Method::Ride);
        let curve = night.curve.as_ref().expect("ridden at night");
        // Talk raised against the music, the music lowered.
        let talk = night.at(300);
        let music = night.at(900);
        assert!(music - talk < wide - 8.0, "talk {talk} music {music}");
        assert!(curve[900] < curve[300]);
        // The gain comes down before the music starts.
        assert!(curve[595] < curve[300] - 1.0, "{} {}", curve[595], curve[300]);
        // Full dynamics: no ride, whatever the period.
        let full = level(Leveling::NormalizedFull, Some(l), Some(&levels), Some(night_period), 6.0, Method::Ride);
        assert!(full.curve.is_none());
    }

    #[test]
    fn a_new_curve_comes_in_gradually() {
        let mut r = Riding::default();
        r.set(Some(Arc::new(vec![0.0; 10])), Duration::ZERO);
        assert_eq!(r.gain_db(0.3), 0.0);
        r.set(Some(Arc::new(vec![-6.0; 10])), Duration::from_secs(120));
        let g = r.gain_db(0.3);
        assert!(g > -0.1 && g <= 0.0, "{g}");
        r.set(Some(Arc::new(vec![-3.0; 10])), Duration::ZERO);
        assert_eq!(r.gain_db(0.3), -3.0);
    }

    #[test]
    fn the_next_change_is_the_next_start() {
        let p = default_periods(-14.0);
        let now = unix_now();
        let next = next_change(&p, now).unwrap();
        assert!(next > now && next <= now + 24 * 3600);
        let m = local_minutes(next);
        assert!(p.iter().any(|q| q.start == m), "{m}");
    }
}
