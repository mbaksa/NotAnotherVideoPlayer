//! A cut's metadata: what a camera recorded about the whole clip, made
//! true of a stretch of it. Times of day move by where the stretch starts
//! (`creation_time`, Sony's `CreationDate`), Sony's NonRealTimeMeta gets
//! the stretch's length, timecode and events, and is written back into an
//! MP4/MOV the way Sony does (a top-level `meta` box with an `nrtm`
//! handler) or beside another kind of file as `<name>M01.XML`.

use std::io::Write;
use std::path::{Path, PathBuf};

/// `text`, an ISO 8601 time (`2026-02-05T13:42:13.000000Z`,
/// `2026-02-05T14:42:13+01:00`), `secs` later; its zone and the number of
/// decimals as they were (what they can't hold dropped, as MP4 does).
pub fn shift_iso(text: &str, secs: f64) -> Option<String> {
    let text = text.trim();
    let (date, rest) = text.split_once(['T', ' '])?;
    let sep = &text[date.len()..date.len() + 1];
    let mut d = date.split('-');
    let (y, mo, da): (i64, i64, i64) = (d.next()?.parse().ok()?, d.next()?.parse().ok()?, d.next()?.parse().ok()?);
    // The clock, then whatever zone follows it.
    let zone_at = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(zone_at);
    let mut c = clock.split(':');
    let (h, mi): (i64, i64) = (c.next()?.parse().ok()?, c.next()?.parse().ok()?);
    let sec_text = c.next()?;
    let decimals = sec_text.split_once('.').map_or(0, |(_, f)| f.len());
    let sec: f64 = sec_text.parse().ok()?;
    let scale = 10f64.powi(decimals as i32);
    // To the millisecond (times computed from frame rates are a hair off),
    // then down to the precision it was written in, as MP4 keeps whole
    // seconds.
    let ms = (((days_from_civil(y, mo, da) * 86_400 + h * 3600 + mi * 60) as f64 + sec + secs) * 1000.0).round();
    let units = (ms * scale / 1000.0 + 1e-6).floor() as i64;
    let whole = units.div_euclid(scale as i64);
    let fraction = units.rem_euclid(scale as i64);
    let (day, of_day) = (whole.div_euclid(86_400), whole.rem_euclid(86_400));
    let (y, mo, da) = civil_from_days(day);
    let (h, mi, s) = (of_day / 3600, of_day / 60 % 60, of_day % 60);
    let fraction = if decimals > 0 { format!(".{fraction:0decimals$}") } else { String::new() };
    Some(format!("{y:04}-{mo:02}-{da:02}{sep}{h:02}:{mi:02}:{s:02}{fraction}{zone}"))
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

/// A timecode in Sony's `LtcChange value`: BCD bytes, frames first; flag
/// bits (drop frame 0x40 of the frames byte, others) kept as they were.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Ltc {
    /// Frames counted from 00:00:00:00 (drop frame: the frames there are).
    count: i64,
    flags: [u8; 4],
}

impl Ltc {
    fn parse(value: &str, rate: i64) -> Option<Ltc> {
        let value = value.trim();
        if value.len() != 8 || !value.is_ascii() {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(&value[2 * i..2 * i + 2], 16).ok();
        let bcd = |b: u8| -> Option<i64> {
            let (tens, ones) = (i64::from(b >> 4), i64::from(b & 0xf));
            (ones < 10).then_some(tens * 10 + ones)
        };
        let b = [byte(0)?, byte(1)?, byte(2)?, byte(3)?];
        let flags = [b[0] & 0xc0, b[1] & 0x80, b[2] & 0x80, b[3] & 0xc0];
        let (f, s, m, h) = (bcd(b[0] & 0x3f)?, bcd(b[1] & 0x7f)?, bcd(b[2] & 0x7f)?, bcd(b[3] & 0x3f)?);
        let drop = flags[0] & 0x40 != 0;
        let minutes = h * 60 + m;
        let mut count = (minutes * 60 + s) * rate + f;
        if drop {
            // Two frame numbers (four at 60) skipped each minute but every tenth.
            let skip = rate / 15;
            count -= skip * (minutes - minutes / 10);
        }
        Some(Ltc { count, flags })
    }

    fn plus(self, frames: i64) -> Ltc {
        Ltc { count: self.count + frames, ..self }
    }

    fn value(self, rate: i64) -> String {
        let drop = self.flags[0] & 0x40 != 0;
        let day = rate * 86_400 - if drop { rate / 15 * (24 * 60 - 24 * 6) } else { 0 };
        let mut n = self.count.rem_euclid(day);
        if drop {
            let skip = rate / 15;
            let per_ten = rate * 600 - skip * 9;
            let per_minute = rate * 60 - skip;
            let (tens, rest) = (n / per_ten, n % per_ten);
            n += skip * 9 * tens + if rest > skip { skip * ((rest - skip) / per_minute) } else { 0 };
        }
        let (f, s, m, h) = (n % rate, n / rate % 60, n / rate / 60 % 60, n / rate / 3600);
        let bcd = |v: i64| (((v / 10) << 4) | (v % 10)) as u8;
        format!(
            "{:02X}{:02X}{:02X}{:02X}",
            bcd(f) | self.flags[0],
            bcd(s) | self.flags[1],
            bcd(m) | self.flags[2],
            bcd(h) | self.flags[3]
        )
    }
}

/// Sony's NonRealTimeMeta of a clip, made true of the stretch of `frames`
/// pictures from picture `start`, which begins `start_secs` into it:
/// `Duration`, the `LtcChangeTable` (its first timecode moved on), the
/// `CreationDate` and every `frameCount` (events before the stretch held at
/// its start, single ones and those after it left out).
pub fn cut_sony_xml(xml: &str, start: i64, frames: i64, start_secs: f64) -> Option<String> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let attr_range =
        |node: roxmltree::Node, name: &str| node.attributes().find(|a| a.name() == name).map(|a| a.range_value());
    let last = (frames - 1).max(0);
    for node in doc.descendants().filter(|n| n.is_element()) {
        match node.tag_name().name() {
            "Duration" => {
                if let Some(r) = attr_range(node, "value") {
                    edits.push((r, frames.to_string()));
                }
            }
            "CreationDate" => {
                if let (Some(r), Some(v)) = (attr_range(node, "value"), node.attribute("value"))
                    && let Some(shifted) = shift_iso(v, start_secs)
                {
                    edits.push((r, shifted));
                }
            }
            "LtcChangeTable" => {
                let half = node.attribute("halfStep") == Some("true");
                let rate: i64 = node.attribute("tcFps")?.trim().parse().ok()?;
                // Timecode frames per picture: one, or one every other at half step.
                let tc = |pictures: i64| if half { pictures / 2 } else { pictures };
                let changes: Vec<(i64, Ltc, String)> = node
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "LtcChange")
                    .filter_map(|n| {
                        Some((
                            n.attribute("frameCount")?.parse().ok()?,
                            Ltc::parse(n.attribute("value")?, rate)?,
                            n.attribute("status").unwrap_or("increment").to_owned(),
                        ))
                    })
                    .collect();
                let at = |picture: i64| -> Option<Ltc> {
                    let (fc, ltc, status) = changes.iter().rev().find(|(fc, _, _)| *fc <= picture)?;
                    Some(if status == "increment" || status == "end" { ltc.plus(tc(picture) - tc(*fc)) } else { *ltc })
                };
                let first = at(start)?;
                let mut rows = vec![(0, first, "increment".to_owned())];
                for (fc, ltc, status) in &changes {
                    if *fc > start && *fc < start + last && status != "end" {
                        rows.push((fc - start, *ltc, status.clone()));
                    }
                }
                rows.push((last, at(start + last)?, "end".to_owned()));
                // The table's children rewritten, indented as the first was.
                let kids: Vec<_> = node.children().filter(|n| n.is_element()).collect();
                let (Some(a), Some(b)) = (kids.first(), kids.last()) else { continue };
                let indent = xml[..a.range().start].rsplit('\n').next().unwrap_or("").to_owned();
                let text = rows
                    .iter()
                    .map(|(fc, ltc, status)| {
                        format!(r#"<LtcChange frameCount="{fc}" value="{}" status="{status}"/>"#, ltc.value(rate))
                    })
                    .collect::<Vec<_>>()
                    .join(&format!("\n{indent}"));
                edits.push((a.range().start..b.range().end, text));
            }
            _ => {
                let Some(fc) = node.attribute("frameCount").and_then(|v| v.parse::<i64>().ok()) else { continue };
                if node.parent().is_some_and(|p| p.tag_name().name() == "LtcChangeTable") {
                    continue;
                }
                let moved = fc - start;
                let single = node.attribute("status") == Some("spot");
                if moved > last || (moved < 0 && single) {
                    // Gone, with the line it stood on.
                    let r = node.range();
                    let line_start = xml[..r.start].rfind('\n').unwrap_or(r.start);
                    edits.push((line_start..r.end, String::new()));
                } else if let Some(r) = attr_range(node, "frameCount") {
                    edits.push((r, moved.max(0).to_string()));
                }
            }
        }
    }
    edits.sort_by_key(|(r, _)| r.start);
    let mut out = String::with_capacity(xml.len());
    let mut at = 0;
    for (r, text) in edits {
        if r.start < at {
            continue;
        }
        out.push_str(&xml[at..r.start]);
        out.push_str(&text);
        at = r.end;
    }
    out.push_str(&xml[at..]);
    Some(out)
}

/// Sony's way of carrying the XML in an MP4/MOV: a `meta` box with an
/// `nrtm` handler and an `xml ` box, appended to the file's top level.
pub fn append_sony_box(path: &Path, xml: &str) -> std::io::Result<()> {
    fn atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut bytes = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        bytes.extend(kind);
        bytes.extend(payload);
        bytes
    }
    let mut hdlr = vec![0; 8];
    hdlr.extend(b"nrtm");
    hdlr.extend([0; 12]);
    hdlr.extend(b"Non-Real Time Metadata\0");
    let mut x = vec![0; 4];
    x.extend(xml.as_bytes());
    let mut meta = vec![0; 4];
    meta.extend(atom(b"hdlr", &hdlr));
    meta.extend(atom(b"xml ", &x));
    let mut file = std::fs::OpenOptions::new().append(true).open(path)?;
    file.write_all(&atom(b"meta", &meta))
}

/// Where a cut's Sony XML goes beside it: `<stem>M01.XML`.
pub fn sidecar_path(out: &Path) -> PathBuf {
    let stem = out.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    out.with_file_name(format!("{stem}M01.XML"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_times_move_keeping_their_zone() {
        assert_eq!(shift_iso("2026-02-05T13:42:13.000000Z", 12.5).unwrap(), "2026-02-05T13:42:25.500000Z");
        assert_eq!(shift_iso("2026-02-05T14:42:13+01:00", 3600.0).unwrap(), "2026-02-05T15:42:13+01:00");
        assert_eq!(shift_iso("2026-12-31T23:59:50Z", 15.0).unwrap(), "2027-01-01T00:00:05Z");
        assert_eq!(shift_iso("2024-02-28 23:00:00", 3600.0).unwrap(), "2024-02-29 00:00:00");
        assert_eq!(shift_iso("2026-07-10T11:05:59.000000Z", -60.0).unwrap(), "2026-07-10T11:04:59.000000Z");
        assert_eq!(shift_iso("2026-02-05T14:42:13+01:00", 8.72).unwrap(), "2026-02-05T14:42:21+01:00");
        assert_eq!(shift_iso("2026-07-05T12:08:08.000000Z", -48.00004).unwrap(), "2026-07-05T12:07:20.000000Z");
    }

    #[test]
    fn timecodes_round_trip_and_count_on() {
        // 02:14:32:04 at 25.
        let t = Ltc::parse("04321402", 25).unwrap();
        assert_eq!(t.value(25), "04321402");
        assert_eq!(t.plus(21).value(25), "00331402");
        // Drop frame at 30: 00:00:59;29 + 1 = 00:01:00;02.
        let d = Ltc::parse("69590000", 30).unwrap();
        assert_eq!(d.plus(1).value(30), "42000100");
        // 00:09:59;29 + 1 = 00:10:00;00 (every tenth minute keeps them).
        let d = Ltc::parse("69590900", 30).unwrap();
        assert_eq!(d.plus(1).value(30), "40001000");
    }

    #[test]
    fn a_sony_clip_cut_in_the_middle() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<NonRealTimeMeta>
	<Duration value="1152"/>
	<LtcChangeTable tcFps="25" halfStep="false">
		<LtcChange frameCount="0" value="04321402" status="increment"/>
		<LtcChange frameCount="1151" value="05181502" status="end"/>
	</LtcChangeTable>
	<CreationDate value="2026-02-05T14:42:13+01:00"/>
	<KlvPacketTable>
		<KlvPacket key="060E" frameCount="0" lengthValue="09" status="spot"/>
	</KlvPacketTable>
	<AcquisitionRecord>
		<Group name="CameraUnitMetadataSet">
			<Item name="CaptureGammaEquation" value="s-log3"/>
		</Group>
		<ChangeTable name="Gyroscope">
			<Event frameCount="0" status="start"/>
		</ChangeTable>
	</AcquisitionRecord>
</NonRealTimeMeta>
"#;
        let cut = cut_sony_xml(xml, 250, 500, 10.0).unwrap();
        assert!(cut.contains(r#"<Duration value="500"/>"#), "{cut}");
        // 02:14:32:04 + 250 frames = 02:14:42:04; last 02:15:02:03.
        assert!(cut.contains(r#"<LtcChange frameCount="0" value="04421402" status="increment"/>"#), "{cut}");
        assert!(cut.contains(r#"<LtcChange frameCount="499" value="03021502" status="end"/>"#), "{cut}");
        assert!(cut.contains(r#"<CreationDate value="2026-02-05T14:42:23+01:00"/>"#), "{cut}");
        assert!(!cut.contains("KlvPacket key"), "{cut}");
        assert!(cut.contains(r#"<Event frameCount="0" status="start"/>"#), "{cut}");
        assert!(cut.contains("s-log3"));
        roxmltree::Document::parse(&cut).unwrap();
    }
}
