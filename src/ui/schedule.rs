//! Markers from an event's schedule: the user pastes its lines
//! (`14.00 - 14.10 Smart Garden Systems | EduGarden`), NAVP reads the
//! times of day, shows the markers to be in a table, and adds them once
//! the user is satisfied. Times of day reach the timeline through the
//! time of day at its start (the sequence's clock, or a recording's,
//! which the user may correct).

use super::player::PlayerView;
use crate::sequence::Marker;
use gpui::{Context, Window};

/// One line of a schedule as read.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Event {
    /// Seconds into the day.
    pub start: i64,
    /// Its end, if the line gives one, else the next line's start.
    pub end: Option<i64>,
    pub name: String,
    pub note: String,
    /// The line's end came from the next line (shown dimmer).
    pub end_guessed: bool,
}

/// A schedule being turned into markers (the dialog's state).
#[derive(Clone, Debug, Default)]
pub(super) struct ScheduleDraft {
    pub text: String,
    /// Seconds read too (`14.00.30`), else minutes only.
    pub seconds: bool,
    pub color: String,
    /// Every other marker in this color instead (zebra), so markers end to
    /// end are told apart.
    pub zebra: Option<String>,
    /// The location the markers are for (a sequence synchronized by
    /// locations; each has its own program), or none: the whole sequence.
    pub location: Option<String>,
    /// Lines left out by the user, by their place among those read.
    pub left_out: std::collections::HashSet<usize>,
}

/// A time of day at the start of `s`: `14.00`, `14:00`, `9.05.30`, spaces
/// inside ignored. Returns its seconds and the rest of the line.
fn time_at(s: &str, seconds: bool) -> Option<(i64, &str)> {
    let mut parts: Vec<i64> = Vec::new();
    let mut digits = String::new();
    let mut end = 0;
    let chars = s.char_indices();
    for (i, c) in chars {
        match c {
            '0'..='9' if digits.len() < 2 => {
                digits.push(c);
                end = i + 1;
            }
            ' ' if !digits.is_empty() || !parts.is_empty() => {
                // Spaces inside a time: only before a separator or after one.
                let rest = &s[i..];
                let next = rest.trim_start().chars().next();
                let after_sep = digits.is_empty();
                if !(matches!(next, Some('.' | ':')) || after_sep && next.is_some_and(|c| c.is_ascii_digit())) {
                    break;
                }
            }
            '.' | ':' if !digits.is_empty() && parts.len() < 2 => {
                parts.push(digits.parse().ok()?);
                digits.clear();
                // A separator must be followed by digits to belong to the time.
                if !s[i + 1..].trim_start().starts_with(|c: char| c.is_ascii_digit()) {
                    break;
                }
            }
            _ => break,
        }
    }
    if !digits.is_empty() {
        parts.push(digits.parse().ok()?);
    }
    if parts.len() < 2 {
        return None;
    }
    let (h, m) = (parts[0], parts[1]);
    let sec = if seconds { parts.get(2).copied().unwrap_or(0) } else { 0 };
    (h <= 24 && m < 60 && sec < 60).then_some((h * 3600 + m * 60 + sec, &s[end..]))
}

/// The events of `text`, one a line; lines without a time first are left
/// out. `separator` splits name from note (empty: no note).
pub(super) fn parse(text: &str, separator: &str, seconds: bool) -> Vec<Event> {
    let mut events: Vec<Event> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some((start, rest)) = time_at(line, seconds) else { continue };
        // A range: a dash, then a second time.
        let after_dash = rest.trim_start().strip_prefix(['-', '–', '—']).map(str::trim_start);
        let (end, rest) = match after_dash.and_then(|r| time_at(r, seconds)) {
            Some((end, rest)) => (Some(end), rest),
            None => (None, rest),
        };
        // Between the times and the name: a dash, colon or bar, often.
        let text = rest.trim_start().trim_start_matches(['-', '–', '—', ':', '|']).trim();
        let (name, note) = match separator.trim() {
            "" => (text, ""),
            sep => text.split_once(sep).map_or((text, ""), |(a, b)| (a.trim(), b.trim())),
        };
        let end = end.map(|e| if e < start { e + 86_400 } else { e });
        events.push(Event { start, end, name: name.to_owned(), note: note.to_owned(), end_guessed: false });
    }
    // Without an end: until the next one starts.
    for i in 0..events.len() {
        if events[i].end.is_none()
            && let Some(next) = events.get(i + 1).map(|e| e.start)
        {
            let start = events[i].start;
            events[i].end = Some(if next < start { next + 86_400 } else { next });
            events[i].end_guessed = true;
        }
    }
    events
}

/// `hh:mm:ss` (or `hh:mm`, `.` as well) as seconds into the day.
pub(super) fn parse_clock(text: &str) -> Option<i64> {
    let (at, rest) = time_at(text.trim(), true)?;
    rest.trim().is_empty().then_some(at)
}

pub(super) fn format_clock(seconds: i64, with_seconds: bool) -> String {
    let s = seconds.rem_euclid(86_400);
    if with_seconds {
        format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 3600, s / 60 % 60)
    }
}

/// Where a time of day lies on a timeline whose start is `clock` (seconds
/// into the day): the nearer way round midnight.
pub(super) fn timeline_time(at: i64, clock: f64) -> f64 {
    let t = (at as f64 - clock).rem_euclid(86_400.);
    if t > 43_200. { t - 86_400. } else { t }
}

impl PlayerView {
    /// The time of day at the timeline's start, as NAVP knows it: the
    /// sequence's clock, else a recording's own (the reference first,
    /// sound recorders before cameras, whose clocks are more often off).
    pub(super) fn timeline_clock(&self) -> Option<f64> {
        let day = |s: f64| s.rem_euclid(86_400.);
        if let Some(seq) = self.sequence.as_ref() {
            if let Some(w) = seq.model.wall_clock {
                return Some(day(w as f64));
            }
            let clock = |clip: &crate::sequence::Clip| {
                let info = crate::engine::probe::cached_info(&clip.path)?;
                let at = crate::engine::audio_alignment::clock_start(&clip.path, &info)?;
                Some((at as f64 - (clip.start - clip.source_start), info.has_video()))
            };
            let clips: Vec<_> = seq.model.tracks.iter().flat_map(|t| &t.clips).collect();
            let reference = seq.model.reference.as_ref();
            return clips
                .iter()
                .filter(|c| Some(&c.path) == reference)
                .find_map(|c| clock(c))
                .or_else(|| clips.iter().filter_map(|c| clock(c)).min_by_key(|(_, video)| *video))
                .map(|(at, _)| day(at));
        }
        let file = self.marked_file()?;
        let info = crate::engine::probe::cached_info(&file)?;
        crate::engine::audio_alignment::clock_start(&file, &info).map(|at| day(at as f64))
    }

    /// The timeline's length (a sequence's or the file's).
    pub(super) fn marked_length(&self) -> f64 {
        match self.sequence.as_ref() {
            Some(seq) => seq.model.duration(),
            None => self.player.duration(),
        }
    }

    pub(super) fn open_schedule_markers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.markers_here().is_none() {
            return self.osd("Open a sequence or a file first", cx);
        }
        let location = self.marker_location();
        let mut draft = self.schedule.take().unwrap_or_else(|| ScheduleDraft {
            color: "Blue".into(),
            location: location.clone(),
            ..Default::default()
        });
        // The location shown, when a draft is taken up again elsewhere.
        if location.is_some() {
            draft.location = location;
        }
        self.schedule = Some(draft);
        self.show_dialog(super::dialogs::Dialog::ScheduleMarkers, window, cx);
    }

    /// The schedule's text from the clipboard.
    pub(super) fn paste_schedule(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            return self.osd("The clipboard holds no text", cx);
        };
        self.set_schedule_text(text, cx);
    }

    pub(super) fn open_schedule_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose a schedule (a text file)".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = rx.await else { return };
            let Some(path) = paths.pop() else { return };
            let _ = this.update(cx, |v, cx| match std::fs::read_to_string(&path) {
                Ok(text) => v.set_schedule_text(text, cx),
                Err(err) => v.osd(format!("Could not read the schedule - {err}"), cx),
            });
        })
        .detach();
    }

    fn set_schedule_text(&mut self, text: String, cx: &mut Context<Self>) {
        if let Some(draft) = self.schedule.as_mut() {
            draft.text = text;
            draft.left_out.clear();
        }
        cx.notify();
    }

    /// The separator and clock typed in the dialog.
    pub(super) fn schedule_fields(&self, cx: &gpui::App) -> (String, Option<f64>) {
        let text = |key| self.inputs.get(key).map(|i| i.read(cx).text()).unwrap_or_default();
        (text("schedule_separator"), parse_clock(&text("schedule_clock")).map(|s| s as f64))
    }

    /// The events read and where each goes on the timeline: its start and
    /// length there, cut to the timeline (an event begun before the
    /// recording starts at its start), `None` when it misses it or the
    /// clock isn't known.
    pub(super) fn schedule_rows(&self, cx: &gpui::App) -> Vec<(Event, Option<(f64, f64)>)> {
        let Some(draft) = self.schedule.as_ref() else { return Vec::new() };
        let (separator, clock) = self.schedule_fields(cx);
        let length = self.marked_length();
        parse(&draft.text, &separator, draft.seconds)
            .into_iter()
            .map(|e| {
                let placed = clock.and_then(|c| {
                    let start = timeline_time(e.start, c);
                    let end = e.end.map_or(start, |end| start + (end - e.start) as f64);
                    let (a, b) = (start.max(0.), end.min(length));
                    (start <= length && end >= 0. && (a < b || e.end.is_none() && start >= 0.))
                        .then_some((a, (b - a).max(0.)))
                });
                (e, placed)
            })
            .collect()
    }

    /// Adds the markers the table shows (those left in and on the timeline).
    pub(super) fn apply_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.schedule_rows(cx);
        let Some(draft) = self.schedule.as_ref() else { return };
        let Some((mut markers, _)) = self.markers_here() else { return };
        let mut added = 0;
        for (i, (event, placed)) in rows.into_iter().enumerate() {
            let Some((start, duration)) = placed else { continue };
            if draft.left_out.contains(&i) {
                continue;
            }
            let color = match &draft.zebra {
                Some(other) if added % 2 == 1 => other.clone(),
                _ => draft.color.clone(),
            };
            markers.push(Marker {
                start,
                duration,
                name: event.name,
                color,
                note: event.note,
                location: draft.location.clone(),
            });
            added += 1;
        }
        if added == 0 {
            return self.osd("No line of the schedule falls on the timeline", cx);
        }
        self.set_markers(markers, cx);
        self.schedule = None;
        self.close_dialog(window, cx);
        self.osd(format!("Added {added} marker{}", if added == 1 { "" } else { "s" }), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_with_dots_or_colons_and_spaces_read_alike() {
        assert_eq!(time_at("14.00 x", false), Some((14 * 3600, " x")));
        assert_eq!(time_at("14:00", false), Some((14 * 3600, "")));
        assert_eq!(time_at("14 . 05 Talk", false), Some((14 * 3600 + 300, " Talk")));
        assert_eq!(time_at("9.05.30 x", true), Some((9 * 3600 + 330, " x")));
        // Without seconds they are read and left out.
        assert_eq!(time_at("9.05.30 x", false), Some((9 * 3600 + 300, " x")));
        assert_eq!(time_at("Lunch", false), None);
        assert_eq!(time_at("14.", false), None);
        assert_eq!(time_at("25.00", false), None);
    }

    #[test]
    fn a_schedule_reads_ranges_names_and_notes() {
        let text = "Programme\n14.00 - 14.10 Smart Garden Systems | EduGarden\n14:10–14:25 - Panel: food\n14.30 Break\n15.00 Close";
        let events = parse(text, "", false);
        assert_eq!(events.len(), 4);
        assert_eq!(events[0].start, 14 * 3600);
        assert_eq!(events[0].end, Some(14 * 3600 + 600));
        assert_eq!(events[0].name, "Smart Garden Systems | EduGarden");
        assert_eq!(events[1].name, "Panel: food");
        assert_eq!(events[1].end, Some(14 * 3600 + 1500));
        // One time: until the next starts.
        assert_eq!(events[2].end, Some(15 * 3600));
        assert!(events[2].end_guessed);
        assert_eq!(events[3].end, None);
        let with_note = parse(text, "|", false);
        assert_eq!((with_note[0].name.as_str(), with_note[0].note.as_str()), ("Smart Garden Systems", "EduGarden"));
        let by_dash = parse("10.00 Talk - Speaker", "-", false);
        assert_eq!((by_dash[0].name.as_str(), by_dash[0].note.as_str()), ("Talk", "Speaker"));
    }

    #[test]
    fn times_of_day_land_on_the_timeline_round_midnight() {
        let clock = 23. * 3600.;
        assert_eq!(timeline_time(23 * 3600 + 60, clock), 60.);
        assert_eq!(timeline_time(30 * 60, clock), 5400.);
        assert_eq!(timeline_time(22 * 3600, clock), -3600.);
        assert_eq!(parse_clock("14:02:31"), Some(14 * 3600 + 151));
        assert_eq!(parse_clock("14.02"), Some(14 * 3600 + 120));
        assert_eq!(parse_clock("noon"), None);
        assert_eq!(format_clock(14 * 3600 + 151, true), "14:02:31");
    }
}
