//! The control bar's time: where playback is and how long the media is
//! (`mm:ss`, or `(hh:)mm:ss:ff [frame]` with Precise time). A view of its
//! own, like the picture, so a new frame redraws only it, not the whole bar.

use super::theme::Theme;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

/// What the readout shows: two lines, with precise time the frame numbers
/// beside them, and their tooltip.
pub struct TimeReadout {
    pub now: String,
    pub total: String,
    pub frames: Option<(String, String)>,
    /// With Frame rate on: the rate playing, the rate due, and how far
    /// below it playback is.
    pub fps: Option<(String, String, FpsLevel)>,
    pub tip: String,
    pub theme: Theme,
}

/// How the frame rate playing compares with the one due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpsLevel {
    /// Not measured (paused, just started, sought).
    Unknown,
    Ok,
    /// A little below (orange).
    Low,
    /// Far below (red).
    Bad,
}

impl FpsLevel {
    /// At least 97% of the frames due: fine; 85%: a little low.
    pub fn of(actual: f64, target: f64) -> Self {
        if target <= 0.0 || !actual.is_finite() {
            return FpsLevel::Unknown;
        }
        let r = actual / target;
        if r >= 0.97 {
            FpsLevel::Ok
        } else if r >= 0.85 {
            FpsLevel::Low
        } else {
            FpsLevel::Bad
        }
    }
}

/// Measures the frame rate playing against the one due, over the last two
/// seconds (sampled each 200 ms tick): steady enough for variable frame
/// rates, which the target follows (frames the media had in the stretch
/// played, over its length), quick enough to show a drop.
#[derive(Default)]
pub struct FpsMeter {
    /// (when, pictures shown on screen, frames the media had, position),
    /// the last two carried on across a loop's restart.
    samples: std::collections::VecDeque<(std::time::Instant, u64, u64, f64)>,
    /// What the session before a loop's restart had counted, and how far
    /// it had played: added to the new session's.
    base_frames: u64,
    base_position: f64,
    /// The last raw (frames, position), to see a restart.
    last_raw: Option<(u64, f64)>,
}

impl FpsMeter {
    const WINDOW: f64 = 2.0;

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// One sample while playing (the caller resets it at a seek or a
    /// pause). Playback starting over from the top while it plays (a loop,
    /// a gapless next file) carries on: the counts and the time go on
    /// from where they were.
    pub fn sample(&mut self, shown: u64, media_frames: u64, position: f64) {
        let now = std::time::Instant::now();
        if let Some((m, p)) = self.last_raw
            && (media_frames < m || position < p)
        {
            // From the top again: what was played goes on counting (the
            // frames the new session had counted before this sample are
            // left out, a frame or two).
            if media_frames < m {
                self.base_frames += m;
            }
            if position < p {
                self.base_position += p;
            }
        }
        self.last_raw = Some((media_frames, position));
        let (media_frames, position) = (media_frames + self.base_frames, position + self.base_position);
        if let Some(&(at, s, _, p)) = self.samples.back() {
            let wall = now.duration_since(at).as_secs_f64();
            if shown < s || position - p > wall * 4.0 + 1.0 {
                self.samples.clear();
            }
        }
        self.samples.push_back((now, shown, media_frames, position));
        while self.samples.len() > 2
            && self.samples.get(1).is_some_and(|s| now.duration_since(s.0).as_secs_f64() >= Self::WINDOW)
        {
            self.samples.pop_front();
        }
    }

    /// (playing, due) frames a second, once a second has been measured.
    /// `speed` scales the due rate; `nominal` stands in while the position
    /// hasn't moved.
    pub fn rates(&self, speed: f64, nominal: Option<f64>) -> Option<(f64, f64)> {
        let (&(t0, s0, m0, p0), &(t1, s1, m1, p1)) = (self.samples.front()?, self.samples.back()?);
        let wall = t1.duration_since(t0).as_secs_f64();
        if wall < 1.0 {
            return None;
        }
        let actual = (s1 - s0) as f64 / wall;
        let span = p1 - p0;
        let target = if span > 0.05 && m1 > m0 { (m1 - m0) as f64 / span * speed } else { nominal? * speed };
        Some((actual, target))
    }
}

/// `24.8` / `25` (frames a second; the unit is drawn beside them).
pub fn fps_lines(rates: Option<(f64, f64)>, nominal: Option<f64>, speed: f64) -> Option<(String, String, FpsLevel)> {
    match rates {
        Some((actual, mut target)) => {
            // Within 2% of the stream's own rate it is that rate (a sample
            // falls between pictures); further off, a variable rate's own.
            if let Some(n) = nominal.map(|n| n * speed)
                && (target - n).abs() <= n * 0.02
            {
                target = n;
            }
            Some((
                format!("{actual:.1}"),
                crate::image_sequence::rate_label((target * 100.0).round() / 100.0),
                FpsLevel::of(actual, target),
            ))
        }
        None => nominal.map(|n| ("––".to_owned(), crate::image_sequence::rate_label(n * speed), FpsLevel::Unknown)),
    }
}

// One size for both lines: cells of one width line up.
const NOW_SIZE: f32 = 12.0;
const TOTAL_SIZE: f32 = 12.0;
/// The "fps" beside the frame rates.
const FPS_UNIT_W: f32 = 22.0;
/// Between the times and the frame numbers.
const COLUMN_GAP: f32 = 8.0;

/// A character's cell: every digit gets the same width, whatever the
/// font, so the two lines line up and the time doesn't shift as it runs.
fn cell_width(c: char, size: f32) -> f32 {
    match c {
        ':' | '.' | ',' => size * 0.34,
        _ => size * 0.62,
    }
}

fn text_width(text: &str, size: f32) -> f32 {
    text.chars().map(|c| cell_width(c, size)).sum()
}

/// `text` in cells of [`cell_width`].
fn cells(text: &str, size: f32, color: gpui::Hsla) -> gpui::Div {
    let mut line = div().flex().flex_none().text_size(px(size)).text_color(color);
    for c in text.chars() {
        line = line.child(div().w(px(cell_width(c, size))).flex().justify_center().child(c.to_string()));
    }
    line
}

impl TimeReadout {
    /// The width of its text.
    pub fn width(&self) -> f32 {
        let column = |a: &str, b: &str| text_width(a, NOW_SIZE).max(text_width(b, TOTAL_SIZE));
        let times = column(&self.now, &self.total).max(text_width("00:00", NOW_SIZE));
        times
            + self.frames.as_ref().map_or(0.0, |(a, b)| COLUMN_GAP + column(a, b))
            + self.fps.as_ref().map_or(0.0, |(a, b, _)| COLUMN_GAP + column(a, b) + FPS_UNIT_W)
    }
}

/// `1234567` → `1,234,567`.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The number of the frame at `secs` (from 0): the one showing there.
pub fn frame_at(secs: f64, fps: f64) -> u64 {
    // A frame's own time, read back, may fall a hair short of it.
    (secs * fps + 1e-3).floor().max(0.0) as u64
}

/// `mm:ss:ff [n]`, or `hh:mm:ss:ff [n]` with `hours`; frames of a second
/// counted at the nominal rate (24 for 23.976), as timecode does.
pub fn timecode(frame: u64, fps: f64, hours: bool) -> String {
    format!("{} [{}]", timecode_only(frame, fps, hours), thousands(frame))
}

/// `mm:ss:ff` (`hh:mm:ss:ff` with `hours`).
pub fn timecode_only(frame: u64, fps: f64, hours: bool) -> String {
    let per_second = fps.round().max(1.0) as u64;
    let (seconds, ff) = (frame / per_second, frame % per_second);
    let (h, m, s) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
    if hours || h > 0 { format!("{h:02}:{m:02}:{s:02}:{ff:02}") } else { format!("{m:02}:{s:02}:{ff:02}") }
}

/// The time at `f` across the seek bar: a video's frames lie across it
/// from the first (left end) to the last (right end); anything else is
/// time from 0 to `duration`.
pub fn bar_time(f: f64, duration: f64, fps: Option<f64>) -> f64 {
    let f = f.clamp(0.0, 1.0);
    match fps {
        Some(fps) => {
            let last = ((duration * fps).round() as u64).saturating_sub(1);
            (f * last as f64).round() / fps
        }
        None => f * duration,
    }
}

/// Where `time` lies across the seek bar (see [`bar_time`]).
pub fn bar_fraction(time: f64, duration: f64, fps: Option<f64>) -> f32 {
    if duration.is_nan() || duration <= 0.0 || !time.is_finite() {
        return 0.0;
    }
    let f = match fps {
        Some(fps) => {
            let last = ((duration * fps).round() as u64).saturating_sub(1);
            if last == 0 { 0.0 } else { frame_at(time, fps).min(last) as f64 / last as f64 }
        }
        None => time / duration,
    };
    f.clamp(0.0, 1.0) as f32
}

/// What Jump to… was given, as a time. A number alone is a frame of the
/// video (seconds for sound); with `:` it is a time, whose last part is a
/// frame when `precise` (`hh:mm:ss:ff`, `mm:ss:ff`; `mm:ss` stays a time),
/// as the precise time reads; `1h2m3s` too.
pub fn parse_jump(text: &str, fps: Option<f64>, precise: bool) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if !text.contains(':') {
        if text.contains(['h', 'm', 's']) {
            return super::widgets::parse_time(text);
        }
        return match fps {
            Some(fps) => Some(text.parse::<u64>().ok()? as f64 / fps),
            None => super::widgets::parse_time(text),
        };
    }
    let parts: Vec<&str> = text.split(':').map(str::trim).collect();
    match fps.filter(|_| precise && parts.len() >= 3) {
        Some(fps) => {
            let frame: u64 = parts.last()?.parse().ok()?;
            if frame as f64 >= fps.round() {
                return None;
            }
            // Timecode frames: whole seconds at the nominal rate, then the
            // frame; the time at the true rate.
            let seconds = super::widgets::parse_time(&parts[..parts.len() - 1].join(":"))?;
            Some(((seconds * fps.round()).round() + frame as f64) / fps)
        }
        None => super::widgets::parse_time(text),
    }
}

/// Without frames (sound): `mm:ss.cc`.
fn clock(secs: f64, hours: bool) -> String {
    let cs = (secs.max(0.0) * 100.0).floor() as u64;
    let (seconds, cc) = (cs / 100, cs % 100);
    let (h, m, s) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
    if hours || h > 0 { format!("{h:02}:{m:02}:{s:02}.{cc:02}") } else { format!("{m:02}:{s:02}.{cc:02}") }
}

/// To the frame: the time now and the last frame (or the length, for
/// sound), so the end reads the same twice; and the two frame numbers.
pub type PreciseLines = ((String, String), Option<(String, String)>);

/// With `remaining`, the top line is what is left to the last frame
/// (`-` in front).
pub fn precise_lines(position: f64, duration: f64, fps: Option<f64>, remaining: bool) -> PreciseLines {
    let duration = if duration.is_finite() && duration > 0.0 { duration } else { 0.0 };
    let hours = duration >= 3600.0;
    let sign = if remaining { "-" } else { "" };
    match fps.filter(|f| f.is_finite() && *f > 0.0) {
        Some(fps) => {
            let last = ((duration * fps).round() as u64).saturating_sub(1);
            let mut now = frame_at(position, fps).min(last);
            if remaining {
                now = last - now;
            }
            (
                (format!("{sign}{}", timecode_only(now, fps, hours)), timecode_only(last, fps, hours)),
                Some((format!("{sign}{}", thousands(now)), thousands(last))),
            )
        }
        None => {
            let now = if remaining { (duration - position).max(0.0) } else { position };
            ((format!("{sign}{}", clock(now, hours)), clock(duration, hours)), None)
        }
    }
}

/// The tooltip of the precise time.
pub fn precise_tip(duration: f64, fps: Option<f64>) -> String {
    let duration = duration.max(0.0);
    match fps.filter(|f| *f > 0.0) {
        Some(fps) => format!(
            "Current frame, and the last (click to jump)\nLength {} ({} frames at {} fps)",
            clock(duration, false),
            (duration * fps).round() as u64,
            crate::image_sequence::rate_label(fps)
        ),
        None => format!("Length {} (click to jump)", clock(duration, false)),
    }
}

impl Render for TimeReadout {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let column = |now: &str, total: &str| {
            div()
                .flex()
                .flex_col()
                .justify_center()
                .line_height(px(14.))
                .child(cells(now, NOW_SIZE, t.text))
                // No total with Total time off.
                .when(!total.is_empty(), |d| d.child(cells(total, TOTAL_SIZE, t.text_dim)))
        };
        div()
            .id("time-readout")
            .tooltip(super::widgets::tooltip(self.tip.clone(), t))
            .flex()
            .items_center()
            .gap(px(COLUMN_GAP))
            .child(column(&self.now, &self.total).items_end())
            // Both to the right, ones under ones (a "-" in front sticks out).
            .when_some(self.frames.as_ref(), |d, (now, total)| d.child(column(now, total).items_end()))
            // The frame rate: orange a little below the rate due, red far below.
            .when_some(self.fps.as_ref(), |d, (now, due, level)| {
                let colour = match level {
                    FpsLevel::Ok => t.text,
                    FpsLevel::Unknown => t.text_dim,
                    FpsLevel::Low => gpui::rgb(0xF5A524).into(),
                    FpsLevel::Bad => gpui::rgb(0xF2555A).into(),
                };
                let unit = |colour: gpui::Hsla| {
                    div().w(px(FPS_UNIT_W)).pl(px(3.)).text_size(px(11.)).text_color(colour).child("fps")
                };
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_end()
                        .justify_center()
                        .line_height(px(14.))
                        .child(div().flex().child(cells(now, NOW_SIZE, colour)).child(unit(colour)))
                        .child(div().flex().child(cells(due, TOTAL_SIZE, t.text_dim)).child(unit(t.text_dim))),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_timecode() {
        assert_eq!(frame_at(2.36, 25.0), 59);
        assert_eq!(frame_at(0.04 * 3.0, 25.0), 3);
        assert_eq!(timecode(59, 25.0, false), "00:02:09 [59]");
        assert_eq!(timecode(25 * 3600 + 26, 25.0, false), "01:00:01:01 [90,026]");
        assert_eq!(timecode(48, 23.976, true), "00:00:02:00 [48]");
        let r = precise_lines(2.36, 2.4, Some(25.0), false);
        assert_eq!(r, (("00:02:09".into(), "00:02:09".into()), Some(("59".into(), "59".into()))));
        // The end of the file shows its last frame, not one past it.
        assert_eq!(precise_lines(2.4, 2.4, Some(25.0), false).0.0, "00:02:09");
        // Time left: to the last frame.
        let r = precise_lines(1.0, 2.4, Some(25.0), true);
        assert_eq!(r, (("-00:01:09".into(), "00:02:09".into()), Some(("-34".into(), "59".into()))));
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(999), "999");
        assert_eq!(FpsLevel::of(25.0, 25.0), FpsLevel::Ok);
        assert_eq!(FpsLevel::of(24.4, 25.0), FpsLevel::Ok);
        assert_eq!(FpsLevel::of(23.0, 25.0), FpsLevel::Low);
        assert_eq!(FpsLevel::of(18.0, 25.0), FpsLevel::Bad);
    }

    #[test]
    fn jump_takes_frames_and_times() {
        let fps = Some(25.0);
        assert_eq!(parse_jump("75", fps, false), Some(3.0));
        assert_eq!(parse_jump(" 0 ", fps, true), Some(0.0));
        assert_eq!(parse_jump("1:30", fps, true), Some(90.0));
        assert_eq!(parse_jump("1:30", fps, false), Some(90.0));
        assert_eq!(parse_jump("00:02:09", fps, true), Some(2.36));
        assert_eq!(parse_jump("00:02:09", fps, false), Some(129.0));
        assert_eq!(parse_jump("01:00:00:01", fps, true), Some(3600.04));
        assert_eq!(parse_jump("00:02:25", fps, true), None);
        assert_eq!(parse_jump("1h2m", fps, true), Some(3720.0));
        assert_eq!(parse_jump("90", None, true), Some(90.0));
        assert_eq!(parse_jump("abc", fps, true), None);
        // 23.976: timecode frames at 24, the time at the true rate.
        let t = parse_jump("00:00:01:00", Some(24000.0 / 1001.0), true).unwrap();
        assert_eq!(frame_at(t, 24000.0 / 1001.0), 24);
    }

    #[test]
    fn a_videos_frames_span_the_bar() {
        let (d, fps) = (3.0, Some(25.0));
        assert_eq!(bar_fraction(0.0, d, fps), 0.0);
        assert_eq!(bar_fraction(2.96, d, fps), 1.0);
        assert_eq!(bar_fraction(3.0, d, fps), 1.0);
        assert_eq!(bar_time(0.0, d, fps), 0.0);
        assert!((bar_time(1.0, d, fps) - 2.96).abs() < 1e-9);
        // Every frame comes back to itself.
        for n in 0..75u64 {
            let t = n as f64 / 25.0;
            assert_eq!(frame_at(bar_time(f64::from(bar_fraction(t, d, fps)), d, fps), 25.0), n);
        }
        // Sound: time.
        assert_eq!(bar_fraction(1.5, d, None), 0.5);
        assert_eq!(bar_time(0.5, d, None), 1.5);
    }
}
