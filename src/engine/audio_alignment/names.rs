//! Recording times from file names, as surveillance cameras and recorders
//! write them, and the detection events some of them log beside the video.
//!
//! Times are wall-clock times of the recorder, kept as seconds counted as if
//! they were UTC. Clips of one recorder then line up with each other and
//! with its event log, whatever its time zone.
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NameTime {
    pub start: i64,
    pub end: Option<i64>,
    pub camera: Camera,
    /// The file name, for messages.
    pub file: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Camera {
    /// Clips with the same key come from the same camera and stream.
    pub key: String,
    pub label: String,
    /// A lower-quality copy of another stream of the same camera (Reolink's "S" files).
    pub sub_stream_of: Option<String>,
    /// Where the recorder keeps its files, for finding its event log.
    pub root: PathBuf,
    /// Lenses of one camera (Reolink's dual-lens and hybrid-zoom models):
    /// an event records on all of them, and their files end together.
    pub lens_of: Option<String>,
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Days since 1970 of `2026-10-06` (or `2026:10:06`, `2026/10/06`).
pub(super) fn parse_date(text: &str) -> Option<i64> {
    let mut parts = text.split(['-', ':', '/']).map(|p| p.trim().parse::<i64>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    ((1..=12).contains(&month) && (1..=31).contains(&day)).then(|| days_from_civil(year, month, day))
}

/// `2026-07-05 14:06:58` for wall-clock seconds.
pub(super) fn format_wall_clock(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    // Inverse of days_from_civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", time / 3600, time / 60 % 60, time % 60)
}

/// `2026-07-05T12:08:08.000000Z` to seconds since 1970 (UTC).
pub(super) fn parse_iso_utc(text: &str) -> Option<f64> {
    let (date, time) = text.trim().split_once(['T', ' '])?;
    let mut d = date.split('-').map(number);
    let day = self::date(d.next()?, d.next()?, d.next()?)?;
    let time = time.trim_end_matches('Z');
    let mut t = time.split(':');
    let (h, m) = (number(t.next()?), number(t.next()?));
    let seconds: f64 = t.next()?.parse().ok()?;
    clock(h, m, seconds as i64)?;
    Some((day * 86_400 + h * 3600 + m * 60) as f64 + seconds)
}

fn date(year: i64, month: i64, day: i64) -> Option<i64> {
    ((1990..2100).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day))
        .then(|| days_from_civil(year, month, day))
}

fn clock(hours: i64, minutes: i64, seconds: i64) -> Option<i64> {
    ((0..24).contains(&hours) && (0..60).contains(&minutes) && (0..60).contains(&seconds))
        .then_some(hours * 3600 + minutes * 60 + seconds)
}

/// Digit runs of `text` with their byte offsets.
fn runs(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        match (c.is_ascii_digit(), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, &text[s..i]));
                start = None;
            }
            _ => {}
        }
    }
    out
}

fn number(text: &str) -> i64 {
    text.parse().unwrap_or(-1)
}

fn ymd(text: &str) -> Option<i64> {
    (text.len() == 8).then(|| date(number(&text[..4]), number(&text[4..6]), number(&text[6..])))?
}

fn hms(text: &str) -> Option<i64> {
    (text.len() == 6).then(|| clock(number(&text[..2]), number(&text[2..4]), number(&text[4..])))?
}

/// A date in a folder name: `2026-07-05`, `20260705`.
fn folder_date(path: &Path) -> Option<i64> {
    path.ancestors().skip(1).filter_map(|dir| dir.file_name()?.to_str()).find_map(|name| {
        let runs = runs(name);
        match runs.as_slice() {
            [(_, d)] => ymd(d),
            [(_, y), (_, m), (_, d)] if y.len() == 4 => date(number(y), number(m), number(d)),
            _ => None,
        }
    })
}

/// Start (and end, if named) in the file name, and where the time stamp begins.
fn stamp(stem: &str, path: &Path) -> Option<(i64, Option<i64>, usize)> {
    let runs = runs(stem);
    let day = 86_400;
    for (i, &(at, text)) in runs.iter().enumerate() {
        let next = |k: usize| runs.get(i + k).map(|r| r.1);
        // 20260705140658, optionally followed by an end time stamp.
        if text.len() == 14
            && let (Some(d), Some(t)) = (ymd(&text[..8]), hms(&text[8..]))
        {
            let end = next(1).filter(|n| n.len() == 14).and_then(|n| Some(ymd(&n[..8])? * day + hms(&n[8..])?));
            return Some((d * day + t, end, at));
        }
        // 20260705_140658, optionally _140806 (Reolink, many NVRs).
        if let (Some(d), Some(t)) = (ymd(text), next(1).and_then(hms)) {
            let end = next(2).and_then(hms).map(|e| d * day + e + if e < t { day } else { 0 });
            return Some((d * day + t, end, at));
        }
        // 2026-07-05_14-06-58
        if text.len() == 4
            && let [Some(m), Some(d), Some(h), Some(mi), Some(s)] = [1, 2, 3, 4, 5].map(next)
            && [m, d, h, mi, s].iter().all(|x| x.len() == 2)
            && let (Some(d), Some(t)) =
                (date(number(text), number(m), number(d)), clock(number(h), number(mi), number(s)))
        {
            return Some((d * day + t, None, at));
        }
        // 18.30.05-18.40.05 with the date in a folder (Dahua).
        if i == 0
            && text.len() == 2
            && let [Some(m), Some(s)] = [1, 2].map(next)
            && let Some(t) = clock(number(text), number(m), number(s))
            && let Some(d) = folder_date(path)
        {
            let end = match [3, 4, 5].map(next) {
                [Some(h), Some(m), Some(s)] => clock(number(h), number(m), number(s)),
                _ => None,
            };
            return Some((d * day + t, end.map(|e| d * day + e + if e < t { day } else { 0 }), at));
        }
    }
    None
}

/// The recorder's folder: above date folders and Reolink's `Mp4Record`.
fn recorder_root(path: &Path) -> PathBuf {
    let mut dir = path.parent().unwrap_or(Path::new("."));
    while let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
        let dated = runs(name).iter().map(|r| r.1.len()).sum::<usize>() >= 6 && name.len() <= 10;
        let numbered = name.chars().all(|c| c.is_ascii_digit());
        let storage = ["Mp4Record", "record", "dav"].iter().any(|s| name.eq_ignore_ascii_case(s));
        if !(dated || numbered || storage) {
            break;
        }
        let Some(parent) = dir.parent() else { break };
        dir = parent;
    }
    dir.to_path_buf()
}

/// Which of a surveillance camera's streams `path` is, by its name: the
/// smaller (`true`, Reolink's `RecS…`) or the main one (`RecM…`).
pub(super) fn is_low_stream(path: &Path) -> Option<bool> {
    let name = path.file_name()?.to_str()?;
    let bytes = name.as_bytes();
    if !name.starts_with("Rec") || bytes.len() < 30 || bytes[6] != b'_' {
        return None;
    }
    match bytes[3] {
        b'S' => Some(true),
        b'M' => Some(false),
        _ => None,
    }
}

/// See `audio_alignment::stream_variant`. Reolink names both streams of a
/// moment alike but for M/S and what follows the start time (end time,
/// flags, size): `Rec{M|S}{lens}A_DST20260705_140658_…`. A stream may start
/// a second or two before or after the other (a lens of the Duo 3): the
/// nearest start within `STREAM_SLACK` counts.
pub(super) fn stream_variant(path: &Path, low: bool) -> Option<PathBuf> {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    /// Folder listings, read once (recordings don't change under a player).
    static LISTINGS: LazyLock<Mutex<HashMap<PathBuf, std::sync::Arc<Vec<String>>>>> = LazyLock::new(Default::default);
    let name = path.file_name()?.to_str()?;
    let bytes = name.as_bytes();
    if !name.starts_with("Rec") || bytes.len() < 30 || !matches!(bytes[3], b'M' | b'S') || bytes[6] != b'_' {
        return None;
    }
    let want = if low { b'S' } else { b'M' };
    if bytes[3] == want {
        return None;
    }
    // Up to and including the date: Rec?1A_DST20260705_, then the start time.
    let mut parts = name[7..].split('_');
    let date = parts.next()?;
    let start = clock_seconds(parts.next()?)?;
    let prefix = format!("Rec{}{}{date}_", want as char, name.get(4..7)?);
    let dir = path.parent()?.to_path_buf();
    let listing = {
        let mut cache = LISTINGS.lock().ok()?;
        cache
            .entry(dir.clone())
            .or_insert_with(|| {
                let names = std::fs::read_dir(&dir)
                    .map(|entries| {
                        entries.flatten().filter_map(|e| e.file_name().to_str().map(str::to_owned)).collect()
                    })
                    .unwrap_or_default();
                std::sync::Arc::new(names)
            })
            .clone()
    };
    let ext = path.extension()?.to_str()?;
    listing
        .iter()
        .filter(|n| n.starts_with(&prefix) && Path::new(n).extension().and_then(|e| e.to_str()) == Some(ext))
        .filter_map(|n| {
            let off = clock_seconds(n[prefix.len()..].split('_').next()?)? - start;
            (off.abs() <= STREAM_SLACK).then_some((off.abs(), n))
        })
        .min_by_key(|(off, _)| *off)
        .map(|(_, n)| dir.join(n))
}

/// How far apart the two streams' files of one recording may start.
const STREAM_SLACK: i64 = 5;

/// `HHMMSS` as seconds of the day.
fn clock_seconds(hms: &str) -> Option<i64> {
    if hms.len() != 6 || !hms.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |i: usize| hms[i..i + 2].parse::<i64>().ok();
    Some(n(0)? * 3600 + n(2)? * 60 + n(4)?)
}

/// Seconds `other` (the same recording's other stream) starts before
/// `path`, by their names: added to a time in `path` it gives the same
/// moment in `other`.
pub(super) fn stream_offset(path: &Path, other: &Path) -> f64 {
    let start = |p: &Path| {
        let name = p.file_name()?.to_str()?;
        clock_seconds(name.get(7..)?.split('_').nth(1)?)
    };
    match (start(path), start(other)) {
        (Some(a), Some(b)) if (a - b).abs() <= STREAM_SLACK => (a - b) as f64,
        _ => 0.0,
    }
}

pub(super) fn parse(path: &Path) -> Option<NameTime> {
    let stem = path.file_stem()?.to_str()?;
    let (start, end, at) = stamp(stem, path)?;
    let root = recorder_root(path);
    let recorder = root.file_name().and_then(|n| n.to_str()).unwrap_or("Camera").to_owned();
    // Reolink: Rec{M|S}{lens}{A}_DST20260705_140658_140806_…; M is the main
    // stream, S its smaller copy.
    let bytes = stem.as_bytes();
    let camera = if stem.starts_with("Rec")
        && bytes.len() > 6
        && matches!(bytes[3], b'M' | b'S')
        && bytes[4].is_ascii_digit()
        && bytes[6] == b'_'
    {
        let lens = (bytes[4] - b'0') as usize + 1;
        let main = format!("reolink:{}:{}", root.display(), lens);
        let sub = bytes[3] == b'S';
        Camera {
            key: if sub { format!("{main}:sub") } else { main.clone() },
            label: if sub {
                format!("{recorder} · lens {lens} · sub-stream")
            } else {
                format!("{recorder} · lens {lens}")
            },
            sub_stream_of: sub.then_some(main),
            lens_of: (!sub).then(|| format!("reolink:{}", root.display())),
            root,
        }
    } else {
        // Whatever precedes the time stamp names the camera or channel.
        let prefix = stem[..at].trim_matches(|c: char| !c.is_alphanumeric());
        let label = if prefix.is_empty() { recorder.clone() } else { format!("{recorder} · {prefix}") };
        Camera {
            key: format!("named:{}:{prefix}", path.parent().unwrap_or(Path::new("")).display()),
            label,
            sub_stream_of: None,
            lens_of: None,
            root,
        }
    };
    Some(NameTime { start, end, camera, file: path.file_name()?.to_string_lossy().into_owned() })
}

/// A detection the camera logged, in the same seconds as [`NameTime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Event {
    pub start: i64,
    pub end: i64,
    pub kind: &'static str,
}

impl Event {
    /// Resolve marker colors.
    pub(super) fn color(&self) -> &'static str {
        crate::sequence::EVENT_KINDS.iter().find(|(kind, _)| *kind == self.kind).map_or("Yellow", |(_, color)| color)
    }
}

/// Reolink logs detections in `ev_log/` next to `Mp4Record/`: a 16-byte
/// header, then 24-byte records of start, end (wall-clock seconds) and type.
pub(super) fn reolink_events(root: &Path) -> Vec<Event> {
    let Ok(entries) = std::fs::read_dir(root.join("ev_log")) else { return Vec::new() };
    let mut events = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let kind = if name.starts_with("ai_peo") {
            "Person"
        } else if name.starts_with("ai_veh") {
            "Vehicle"
        } else if name.starts_with("ai_dog") || name.starts_with("ai_ani") || name.starts_with("ai_pet") {
            "Animal"
        } else if name.starts_with("md") {
            "Motion"
        } else {
            continue;
        };
        let Ok(data) = std::fs::read(entry.path()) else { continue };
        if data.len() < 16 || u32::from_le_bytes(data[4..8].try_into().unwrap_or_default()) != 24 {
            continue;
        }
        for record in data[16..].as_chunks::<24>().0 {
            let start = i64::from_le_bytes(record[..8].try_into().unwrap_or_default());
            let end = i64::from_le_bytes(record[8..16].try_into().unwrap_or_default());
            // Seconds between 2000 and 2100; anything else is padding.
            if (946_684_800..4_102_444_800).contains(&start) && end >= start && end - start < 86_400 {
                events.push(Event { start, end, kind });
            }
        }
    }
    merge(events)
}

/// Join events of a kind that touch or come within a few seconds.
fn merge(mut events: Vec<Event>) -> Vec<Event> {
    events.sort_by_key(|e| (e.kind, e.start));
    let mut out: Vec<Event> = Vec::new();
    for event in events {
        match out.last_mut() {
            Some(last) if last.kind == event.kind && event.start <= last.end + 3 => last.end = last.end.max(event.end),
            _ => out.push(event),
        }
    }
    // Motion is logged around every detection too; keep only motion that
    // nothing more specific explains.
    let detections: Vec<(i64, i64)> = out.iter().filter(|e| e.kind != "Motion").map(|e| (e.start, e.end)).collect();
    out.retain(|e| e.kind != "Motion" || !detections.iter().any(|&(s, end)| e.start <= end + 3 && e.end + 3 >= s));
    out.sort_by_key(|e| e.start);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desk_recorders_file_names_its_start() {
        let time = parse(Path::new("/x/AUDIO MASTER/R_20260205-110659.wav")).unwrap();
        assert_eq!(time.start % 86_400, 11 * 3600 + 6 * 60 + 59);
        assert_eq!(time.start / 86_400, days_from_civil(2026, 2, 5));
    }

    #[test]
    fn reolink_streams_pair_by_start_time() {
        let dir = std::env::temp_dir().join(format!("navp-streams-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let main = dir.join("RecM1A_DST20260705_140658_140756_0_1F28D080000000_17CEBCD.mp4");
        let sub = dir.join("RecS1A_DST20260705_140658_140806_0_5528D080000000_5D7F56.mp4");
        let other = dir.join("RecS0A_DST20260705_140658_140806_0_5528D080000000_4F2B1D.mp4");
        for f in [&main, &sub, &other] {
            std::fs::write(f, b"").unwrap();
        }
        assert_eq!(stream_variant(&main, true).as_deref(), Some(sub.as_path()));
        assert_eq!(stream_variant(&sub, false).as_deref(), Some(main.as_path()));
        assert_eq!(stream_variant(&main, false), None);
        // Lens 1 of a Duo starts its smaller stream 2 s early.
        let late = dir.join("RecM1A_DST20260705_143232_143345_0_1F28D080000000_1C71B6F.mp4");
        let early = dir.join("RecS1A_DST20260705_143230_143347_0_5528D080000000_66ACD8.mp4");
        let far = dir.join("RecS1A_DST20260705_143220_143229_0_5528D080000000_66ACD9.mp4");
        for f in [&late, &early, &far] {
            std::fs::write(f, b"").unwrap();
        }
        // The folder was listed before these came: a fresh folder.
        let dir2 = dir.join("b");
        std::fs::create_dir_all(&dir2).unwrap();
        for f in [&late, &early, &far] {
            std::fs::rename(f, dir2.join(f.file_name().unwrap())).unwrap();
        }
        let (late, early) = (dir2.join(late.file_name().unwrap()), dir2.join(early.file_name().unwrap()));
        assert_eq!(stream_variant(&late, true).as_deref(), Some(early.as_path()));
        assert_eq!(stream_offset(&late, &early), 2.0);
        assert_eq!(stream_offset(&early, &late), -2.0);
        assert_eq!(stream_offset(&main, &sub), 0.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn at(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> i64 {
        days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s
    }

    #[test]
    fn names_read_times_from_common_recorders() {
        let reolink = parse(Path::new(
            "/cams/Reolink/Mp4Record/2026-07-05/RecM1A_DST20260705_235958_000106_0_1F28D080000000_17CEBCD.mp4",
        ))
        .unwrap();
        assert_eq!(reolink.start, at(2026, 7, 5, 23, 59, 58));
        assert_eq!(reolink.end, Some(at(2026, 7, 6, 0, 1, 6)));
        assert_eq!(reolink.camera.label, "Reolink · lens 2");
        assert_eq!(reolink.camera.root, Path::new("/cams/Reolink"));
        assert_eq!(reolink.camera.sub_stream_of, None);
        let sub =
            parse(Path::new("/cams/Reolink/Mp4Record/2026-07-05/RecS1A_DST20260705_140658_140806_0_55_9.mp4")).unwrap();
        assert_eq!(sub.camera.sub_stream_of.as_deref(), Some(reolink.camera.key.as_str()));
        let hik = parse(Path::new("/nvr/ch01_20261224183005.mp4")).unwrap();
        assert_eq!((hik.start, hik.camera.label.as_str()), (at(2026, 12, 24, 18, 30, 5), "nvr · ch01"));
        let ranged = parse(Path::new("/nvr/ch02_20261224183005_20261224184005.mp4")).unwrap();
        assert_eq!(ranged.end, Some(at(2026, 12, 24, 18, 40, 5)));
        let dashed = parse(Path::new("/x/Front door 2026-12-24 18-30-05.mkv")).unwrap();
        assert_eq!((dashed.start, dashed.camera.label.as_str()), (at(2026, 12, 24, 18, 30, 5), "x · Front door"));
        let dahua = parse(Path::new("/dvr/2026-12-24/001/dav/18/18.30.05-18.40.05[M][0@0][0].dav")).unwrap();
        assert_eq!((dahua.start, dahua.end), (at(2026, 12, 24, 18, 30, 5), Some(at(2026, 12, 24, 18, 40, 5))));
        assert!(parse(Path::new("/shoot/C0006.MP4")).is_none());
        assert_eq!(format_wall_clock(reolink.start), "2026-07-05 23:59:58");
        assert_eq!(parse_iso_utc("2026-07-05T12:08:08.500000Z"), Some(at(2026, 7, 5, 12, 8, 8) as f64 + 0.5));
        assert_eq!(format_wall_clock(at(2024, 2, 29, 0, 0, 1)), "2024-02-29 00:00:01");
        assert!(parse(Path::new("/shoot/MVI_2299.MP4")).is_none());
    }

    #[test]
    fn names_read_and_merge_reolink_event_logs() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-events-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("ev_log"))?;
        let log = |records: &[(i64, i64)]| {
            let mut data = Vec::new();
            for x in [3u32, 24, records.len() as u32, 0] {
                data.extend(x.to_le_bytes());
            }
            for &(start, end) in records {
                data.extend(start.to_le_bytes());
                data.extend(end.to_le_bytes());
                data.extend(5u64.to_le_bytes());
            }
            data
        };
        let t = at(2026, 7, 5, 14, 7, 6);
        std::fs::write(root.join("ev_log/ai_peo_0.log"), log(&[(t, t + 18), (t + 20, t + 30), (t + 300, t + 305)]))?;
        std::fs::write(root.join("ev_log/ai_veh_0.log"), log(&[(t + 1, t + 10)]))?;
        std::fs::write(root.join("ev_log/md_0.log"), log(&[(t + 2, t + 8), (t + 100, t + 110)]))?;
        let events = reolink_events(&root);
        std::fs::remove_dir_all(&root)?;
        assert_eq!(
            events,
            [
                Event { start: t, end: t + 30, kind: "Person" },
                Event { start: t + 1, end: t + 10, kind: "Vehicle" },
                Event { start: t + 100, end: t + 110, kind: "Motion" },
                Event { start: t + 300, end: t + 305, kind: "Person" },
            ]
        );
        Ok(())
    }
}
