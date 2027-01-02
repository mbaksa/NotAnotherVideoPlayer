//! A surveillance sequence's time frame: the stretch of time (the last
//! hours or days, `SequencePlayback::window` long) that the timeline shows
//! and that NAVP reads pictures and sound for. An overview strip under the
//! timeline shows every recording and the frame over them, which is dragged
//! along the dates; a calendar shows the days with recordings and moves the
//! frame to the day clicked. What was read for clips the frame left is let
//! go once it stands still.

use super::player::PlayerView;
use super::sequence_view::SequencePlayback;
use crate::sequence::{civil_from_days, days_from_civil};
use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, Context, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollWheelEvent,
    canvas, div, fill, point, px, relative, size,
};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Instant;

const DAY: f64 = 86_400.0;
/// Columns of the overview's coverage.
const BINS: usize = 1440;
const STRIP_H: f32 = 22.;

/// The recordings laid over the whole sequence, once per model.
pub struct Overview {
    model: usize,
    /// The frame's length it was made for (it reaches to the frame's end).
    span: Option<f64>,
    /// From the first recording's midnight to the last recording's end.
    pub lo: f64,
    pub hi: f64,
    /// How many cameras record in each column, on average over it.
    bins: Vec<f32>,
    /// Days with recordings (days since 1970 in the cameras' clock).
    pub days: BTreeSet<i64>,
}

/// What of the time frame is held on the overview strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Grip {
    #[default]
    Move,
    Start,
    End,
}

/// The shortest time frame the edges can make.
const SHORTEST: f64 = 600.0;

/// `YYYY-MM-DD hh:mm[:ss]` in the cameras' clock as seconds since 1970.
pub(super) fn parse_stamp(text: &str) -> Option<f64> {
    let text = text.trim().replace('T', " ");
    let (date, time) = text.split_once(' ').unwrap_or((&text, "00:00"));
    let mut d = date.split(['-', '.', '/']).map(|p| p.trim().parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    let mut t = time.trim().split(':').map(|p| p.trim().parse::<i64>().ok());
    let (h, min) = (t.next()??, t.next().flatten().unwrap_or(0));
    let s = t.next().flatten().unwrap_or(0);
    if !(0..24).contains(&h) || !(0..60).contains(&min) || !(0..60).contains(&s) {
        return None;
    }
    Some((days_from_civil(y, m, day) * 86_400 + h * 3600 + min * 60 + s) as f64)
}

/// A sequence's timecode without a clock, hours going past 24 (a frame
/// a day long starts and ends at the same time of day): `31:11:24`.
fn long_timecode(at: f64) -> String {
    let s = at.max(0.0).floor() as i64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Seconds since 1970 (cameras' clock) as `YYYY-MM-DD hh:mm`.
pub(super) fn format_stamp(at: f64) -> String {
    let at = at.round() as i64;
    let (y, m, d) = civil_from_days(at.div_euclid(86_400));
    let s = at.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", s / 3600, s / 60 % 60)
}

/// How long the frame, the view and the overview take to glide to their
/// new places when new recordings come in.
const GLIDE: std::time::Duration = std::time::Duration::from_millis(600);

/// The glide after new recordings came in (`sequence_reload_in_place`):
/// the sequence is read again every few seconds while cameras upload, and
/// jumps every time were tiring to watch.
pub struct RefreshGlide {
    begin: std::time::Instant,
    /// How far it has gone (0 to 1, eased).
    done: f64,
    /// The frame's end: from, to, now (none: the frame doesn't move).
    end: Option<(f64, f64, f64)>,
    view: ((f64, f64), (f64, f64)),
    /// The view as the glide last set it: a view changed by hand since
    /// is left where the user put it.
    pub shown: (f64, f64),
    /// The overview's range before.
    strip: Option<(f64, f64)>,
}

impl RefreshGlide {
    pub fn new(
        frame_before: Option<(f64, f64)>,
        frame_after: Option<(f64, f64)>,
        view_before: (f64, f64),
        view_after: (f64, f64),
        strip_before: Option<(f64, f64)>,
    ) -> Self {
        let end = frame_before.zip(frame_after).map(|((_, a), (_, b))| (a, b, a));
        RefreshGlide {
            begin: std::time::Instant::now(),
            done: 0.0,
            end,
            view: (view_before, view_after),
            shown: view_before,
            strip: strip_before,
        }
    }
}

fn lerp(a: f64, b: f64, k: f64) -> f64 {
    a + (b - a) * k
}

/// The calendar over the timeline: the month shown.
pub struct Calendar {
    pub year: i64,
    pub month: i64,
}

/// Where the calendar's button is (measured as it is drawn): the calendar
/// opens above it.
pub(super) static CALENDAR_BUTTON: std::sync::Mutex<Option<Bounds<Pixels>>> = std::sync::Mutex::new(None);

/// The arrowheads at an edge of the overview strip with more days beyond:
/// the space between them, and all three at their widest (from the edge).
const ARROWHEAD_GAP: f32 = 2.;
const ARROWHEADS_W: f32 = 4. + 3. * 7. + 2. * ARROWHEAD_GAP;

/// The narrowest a day is drawn on the overview strip: with more days
/// than fit, the strip shows a stretch of them and is dragged along
/// (kinetic), instead of squeezing them.
const DAY_PX_MIN: f64 = 120.0;
/// How quickly a glide of the strip dies down (time constant, seconds).
const STRIP_GLIDE_TAU: f64 = 0.35;

/// The overview strip's view when not every day fits (`DAY_PX_MIN`).
pub struct StripView {
    /// Where it starts (sequence time); none: not yet placed.
    from: Option<f64>,
    /// It keeps the time frame in sight (as the frame moves); a drag of
    /// the strip itself stops that until the frame moves again.
    pub follow: bool,
    /// How long a stretch it showed last (for the wheel).
    span: f64,
    /// Every day fits: nothing to drag the strip along.
    pub fits: bool,
    /// A press on the strip beside the frame: a drag moves the strip, a
    /// click brings the frame there.
    pan: Option<StripPan>,
    /// Gliding on after a drag: speed (seconds of time a second), since.
    glide: Option<(f64, Instant)>,
}

impl Default for StripView {
    fn default() -> Self {
        StripView { from: None, follow: true, span: 0.0, fits: true, pan: None, glide: None }
    }
}

struct StripPan {
    /// Where the pointer went down (x) and the strip's start then.
    x0: f32,
    from0: f64,
    /// The time pressed on (for a click).
    at: f64,
    moved: bool,
    /// The last move (x, when) and the speed so far.
    last: (f32, Instant),
    speed: f64,
}

/// The calendar's width (seven days of 32 px, padding and border).
const CALENDAR_W: f32 = 7. * 32. + 18.;

impl SequencePlayback {
    /// The time frame (from, to), when the sequence is only a stretch of
    /// time: it ends at `window_end`, or at the last recording's end; it
    /// never reaches before the first recording's day nor past the end,
    /// except when every recording fits in it: then it starts at the first
    /// recording's midnight (room for the recordings to come).
    pub(super) fn frame(&self) -> Option<(f64, f64)> {
        let span = self.window?;
        let last = self.model.duration();
        let lo = self.midnight_before(self.first_start());
        if last - lo <= span {
            return Some((lo, lo + span));
        }
        let end = match (self.window_end, self.refresh_glide.as_ref().and_then(|g| g.end)) {
            (None, Some((_, _, now))) => now,
            (end, _) => end.unwrap_or(last),
        };
        let end = end.clamp(lo + span, last);
        Some((end - span, end))
    }

    /// One step of the glide after new recordings came in; false once it
    /// has arrived.
    pub(super) fn refresh_glide_step(&mut self) -> bool {
        let Some(g) = self.refresh_glide.as_mut() else { return false };
        let t = (g.begin.elapsed().as_secs_f64() / GLIDE.as_secs_f64()).min(1.0);
        // Eased out: it sets off briskly and settles.
        let k = 1.0 - (1.0 - t).powi(3);
        g.done = k;
        if let Some((from, to, now)) = g.end.as_mut() {
            *now = lerp(*from, *to, k);
        }
        let ((a0, b0), (a1, b1)) = g.view;
        let by_hand = self.view != g.shown;
        if !by_hand {
            let view = self.clamp_view((lerp(a0, a1, k), lerp(b0, b1, k)));
            self.view = view;
            if let Some(g) = self.refresh_glide.as_mut() {
                g.shown = view;
            }
        }
        if t >= 1.0 {
            self.refresh_glide = None;
            if !by_hand {
                self.view = self.clamp_view((a1, b1));
            }
            return false;
        }
        true
    }

    /// The stretch of the overview shown (`lo`–`hi` is all of it): all of
    /// it while a day is at least `DAY_PX_MIN` wide, else as wide a
    /// stretch as gives a day that, where it was dragged or gliding, or
    /// following the frame.
    fn strip_view(&mut self, lo: f64, hi: f64, (from, to): (f64, f64)) -> (f64, f64) {
        let w = f64::from(f32::from(self.view_width())).max(1.0);
        let most = w / DAY_PX_MIN * DAY;
        if hi - lo <= most {
            self.strip.span = hi - lo;
            self.strip.fits = true;
            self.strip.from = None;
            self.strip.glide = None;
            return (lo, hi);
        }
        self.strip.fits = false;
        let span = most;
        self.strip.span = span;
        let mut start = self.strip.from.unwrap_or(to - span * 0.75);
        if let Some((speed, since)) = self.strip.glide {
            let dt = since.elapsed().as_secs_f64();
            start += speed * dt;
            let speed = speed * (-dt / STRIP_GLIDE_TAU).exp();
            let stopped = speed.abs() * w / span < 20.0 || start <= lo || start >= hi - span;
            self.strip.glide = (!stopped).then(|| (speed, Instant::now()));
        }
        if self.strip.follow {
            // The frame in sight, the strip moving as little as it can
            // (a frame longer than it: its end).
            let margin = span * 0.05;
            if to - from > span - 2.0 * margin {
                start = to + margin - span;
            } else if from < start + margin {
                start = from - margin;
            } else if to > start + span - margin {
                start = to + margin - span;
            }
        }
        let start = start.clamp(lo, hi - span);
        self.strip.from = Some(start);
        (start, start + span)
    }

    /// The overview's range as drawn: gliding from the one before while
    /// new recordings come in.
    fn strip_range(&self, o: &Overview) -> (f64, f64) {
        match self.refresh_glide.as_ref().and_then(|g| g.strip.map(|s| (s, g.done))) {
            Some(((lo, hi), k)) => (lerp(lo, o.lo, k), lerp(hi, o.hi, k)),
            None => (o.lo, o.hi),
        }
    }

    /// Makes the time frame `from`–`to` (its edges dragged, or typed in):
    /// kept within the recordings, at least `SHORTEST` long.
    pub(super) fn set_frame(&mut self, from: f64, to: f64) {
        if self.window.is_none() {
            return;
        }
        self.strip.follow = true;
        let lo = self.midnight_before(self.first_start());
        let last = self.model.duration();
        let to = to.min(last).max(lo + SHORTEST);
        let from = from.max(lo).min(to - SHORTEST);
        self.window = Some(to - from);
        self.window_end = None;
        self.set_frame_end(to);
        self.view = self.clamp_view(self.view);
        self.frame_moved = true;
    }

    /// The frame as the cameras' clock reads it, for the menu and the
    /// dialog (none: no clock).
    pub(super) fn frame_stamps(&self) -> Option<(f64, f64)> {
        let wall = self.model.wall_clock? as f64;
        self.frame().map(|(from, to)| (wall + from, wall + to))
    }

    /// The midnight (cameras' clock) at or before timeline time `t`.
    fn midnight_before(&self, t: f64) -> f64 {
        match self.model.wall_clock {
            Some(w) => ((w as f64 + t) / DAY).floor() * DAY - w as f64,
            None => t,
        }
    }

    /// Moves the time frame to end at `end` (kept within the recordings;
    /// at the last one's end it follows new ones), the view keeping its
    /// place in it.
    pub(super) fn set_frame_end(&mut self, end: f64) {
        let Some(span) = self.window else { return };
        self.strip.follow = true;
        let last = self.model.duration();
        let lo = self.midnight_before(self.first_start());
        if last - lo <= span {
            // Every recording in it: it doesn't move.
            return;
        }
        let end = end.clamp(lo + span, last);
        let wanted = (end < last - 0.5).then_some(end);
        if wanted == self.window_end {
            return;
        }
        let before = self.frame();
        self.window_end = wanted;
        if let (Some((was, _)), Some((now, _))) = (before, self.frame()) {
            let (a, b) = self.view;
            self.view = self.clamp_view((a + now - was, b + now - was));
        }
        self.frame_moved = true;
    }

    /// The overview's data, worked out again when the model changed.
    fn overview_data(&mut self) -> Rc<Overview> {
        let key = std::sync::Arc::as_ptr(&self.model) as usize;
        if let Some(o) = self.overview.as_ref().filter(|o| o.model == key && o.span == self.window) {
            return o.clone();
        }
        let lo = self.midnight_before(self.first_start());
        let hi = self.model.duration().max(lo + 60.0).max(self.frame().map_or(0.0, |f| f.1));
        let width = (hi - lo) / BINS as f64;
        let mut bins = vec![0f32; BINS];
        let mut days = BTreeSet::new();
        let wall = self.model.wall_clock.unwrap_or(0) as f64;
        // Tracks of one camera (video and sound) count once: by file.
        let mut seen = std::collections::HashSet::new();
        for clip in self.model.tracks.iter().flat_map(|t| &t.clips) {
            if !seen.insert((clip.path.as_path(), clip.start.to_bits())) {
                continue;
            }
            let (a, b) = (clip.start.max(lo), clip.end().min(hi));
            if b <= a {
                continue;
            }
            let (first, last) = (((a - lo) / width) as usize, (((b - lo) / width) as usize).min(BINS - 1));
            for (i, bin) in bins.iter_mut().enumerate().take(last + 1).skip(first) {
                let (x0, x1) = (lo + i as f64 * width, lo + (i + 1) as f64 * width);
                *bin += ((b.min(x1) - a.max(x0)) / width) as f32;
            }
            let (d0, d1) = (((wall + a) / DAY).floor() as i64, ((wall + b - 1e-3) / DAY).floor() as i64);
            days.extend(d0..=d1);
        }
        let o = Rc::new(Overview { model: key, span: self.window, lo, hi, bins, days });
        self.overview = Some(o.clone());
        o
    }

    /// Timeline time of the start of `day` (days since 1970, cameras' clock).
    fn day_start(&self, day: i64) -> f64 {
        day as f64 * DAY - self.model.wall_clock.unwrap_or(0) as f64
    }

    /// The first recording starting at or after `t` (or running at `t`),
    /// as its place on the timeline.
    fn first_recording_from(&self, t: f64) -> Option<f64> {
        self.model
            .tracks
            .iter()
            .flat_map(|tr| &tr.clips)
            .filter(|c| c.end() > t)
            .map(|c| c.start.max(t))
            .min_by(f64::total_cmp)
    }
}

impl PlayerView {
    /// The overview strip under a surveillance sequence's timeline, with
    /// its time frame (none when the sequence shows every recording).
    pub(super) fn sequence_overview_strip(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let playhead = self.sequence_position();
        let t = self.theme;
        let seq = self.sequence.as_mut().filter(|s| s.window.is_some())?;
        // Without a clock (a sequence of files joined end to end) there are
        // no dates, midnights, moons or suns: only recordings and the frame.
        let clock = seq.model.wall_clock.is_some();
        let (from, to) = seq.frame()?;
        let data = seq.overview_data();
        let (all_lo, all_hi) = seq.strip_range(&data);
        let (lo, hi) = seq.strip_view(all_lo, all_hi, (from, to));
        let more_left = lo > all_lo + 1.0;
        let whole = (hi - lo).max(1.0);
        let gliding = seq.strip.glide.is_some();
        let panning = seq.strip.pan.is_some();
        let held = seq.frame_held.is_some();
        let grip = seq.frame_grip;
        let wall = seq.model.wall_clock.unwrap_or(0) as f64;
        let playhead = seq.scrub.or(playhead);
        // Day labels where they fit (at least a day's width of 44 px is
        // judged from the last layout's width by the canvas; the labels
        // themselves are divs placed by fraction).
        let day_frac = DAY / whole;
        let first_day = ((wall + lo) / DAY).floor() as i64;
        let last_day = ((wall + hi) / DAY).floor() as i64;
        let every = {
            let w = f32::from(seq.view_width());
            let per_day = (w as f64 * day_frac).max(1.0);
            [1i64, 2, 7, 14, 30, 61, 91].into_iter().find(|n| per_day * *n as f64 >= 44.0).unwrap_or(182)
        };
        let labels: Vec<AnyElement> = (first_day..=last_day)
            .filter(|d| clock && (d - first_day) % every == 0)
            .filter_map(|d| {
                let at = ((d as f64 * DAY - wall - lo) / whole) as f32;
                let x = at.max(0.0);
                if x >= 1.0 {
                    return None;
                }
                // A day begun before the stretch shown keeps its date at the
                // left edge: past the arrowheads when there are more days.
                let pad = if at < 0.0 && more_left { ARROWHEADS_W + 2. } else { 3. };
                let (_, m, day) = civil_from_days(d);
                const MONTHS: [&str; 12] =
                    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
                div()
                    .absolute()
                    .top(px(1.))
                    .left(relative(x))
                    .pl(px(pad))
                    .text_size(px(9.))
                    .text_color(t.text_dim)
                    .whitespace_nowrap()
                    .child(format!("{day} {}", MONTHS[(m - 1) as usize]))
                    .into_any_element()
                    .into()
            })
            .collect();
        // While the frame is dragged or resized: its start and end as
        // small bubbles above them (one above the other when they'd touch), like
        // the timeline's hover time without pictures.
        let bubbles: Vec<AnyElement> = if held {
            let w = f32::from(seq.view_width()).max(1.);
            let (f0, f1) = (((from - lo) / whole) as f32, ((to - lo) / whole) as f32);
            // Kept within the strip (by the bubble's estimated half width).
            let bubble = |at: f32, text: String, raised: bool| {
                let half = (text.chars().count() as f32 * 3.2 + 8.) / w;
                let at = if half * 2. < 1. { at.clamp(half, 1. - half) } else { 0.5 };
                div()
                    .absolute()
                    .bottom(px(STRIP_H + 3. + if raised { 22. } else { 0. }))
                    .left(relative(at))
                    .w(px(0.))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .flex_none()
                            .px_1()
                            .py(px(2.))
                            .rounded(px(3.))
                            .bg(t.popup)
                            .border_1()
                            .border_color(t.border)
                            .text_size(px(11.))
                            .text_color(t.text)
                            .whitespace_nowrap()
                            .child(text),
                    )
                    .into_any_element()
            };
            let (a, b) = if clock {
                (format_stamp(wall + from), format_stamp(wall + to))
            } else {
                let tc = seq.model.start_timecode;
                (long_timecode(tc + from), long_timecode(tc + to))
            };
            // Too close to stand side by side: the start's above the end's.
            let widths = (a.chars().count() + b.chars().count()) as f32 * 3.2 + 16.;
            let stacked = (f1 - f0) * w < widths + 6.;
            vec![bubble(f0, a, stacked), bubble(f1, b, false)]
        } else {
            Vec::new()
        };
        let weak = cx.entity().downgrade();
        let strip = canvas(
            // The frame's edges take hold of them (to make it longer or
            // shorter): strips of their own with a resizing pointer.
            move |bounds: Bounds<Pixels>, window, _| {
                let w = f32::from(bounds.size.width).max(1.);
                let x_of = |time: f64| bounds.left() + px(((time - lo) / whole) as f32 * w);
                // (Only where the edge is on the strip: it may be dragged
                // out of sight.)
                let mut edge = |x: Pixels| {
                    let x = x.clamp(bounds.left() - px(8.), bounds.right() + px(8.));
                    let zone = Bounds::new(point(x - px(4.), bounds.top()), size(px(8.), bounds.size.height))
                        .intersect(&bounds);
                    window.insert_hitbox(zone, gpui::HitboxBehavior::Normal)
                };
                (edge(x_of(from)), edge(x_of(to)))
            },
            move |bounds: Bounds<Pixels>, (start_edge, end_edge), window, cx| {
                let w = f32::from(bounds.size.width).max(1.);
                let h = f32::from(bounds.size.height);
                let x_of = |time: f64| bounds.left() + px(((time - lo) / whole) as f32 * w);
                if !held || grip != Grip::Move {
                    window.set_cursor_style(gpui::CursorStyle::ResizeLeftRight, &start_edge);
                    window.set_cursor_style(gpui::CursorStyle::ResizeLeftRight, &end_edge);
                }
                window.paint_quad(fill(bounds, t.track.opacity(0.35)).corner_radii(px(3.)));
                // A faint moon at each midnight and a sun at each noon,
                // beneath everything else, where a day is wide enough.
                let day_w = (DAY / whole) as f32 * w;
                if clock && day_w >= 16. {
                    let side = px((h - 2.).max(8.));
                    // Faintly colored: a blue moon, a yellow sun.
                    let moon = gpui::Hsla::from(gpui::rgb(0x5b8fe0)).opacity(0.5);
                    let sun = gpui::Hsla::from(gpui::rgb(0xe8b82a)).opacity(0.55);
                    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                        for d in first_day..=last_day + 1 {
                            let midnight = d as f64 * DAY - wall;
                            let mut marks = vec![(midnight, crate::icons::Icon::Moon)];
                            if day_w >= 40. {
                                marks.push((midnight + DAY / 2., crate::icons::Icon::Sun));
                            }
                            for (at, icon) in marks {
                                // Centred on midnight and noon.
                                let x = x_of(at);
                                let spot = Bounds::new(
                                    point(x - side / 2., bounds.top() + (bounds.size.height - side) / 2.),
                                    size(side, side),
                                );
                                if spot.right() > bounds.left() && spot.left() < bounds.right() {
                                    let mark = if icon == crate::icons::Icon::Moon { moon } else { sun };
                                    let _ = window.paint_svg(spot, icon.path(), Default::default(), mark, cx);
                                }
                            }
                        }
                    });
                }
                // More days beyond the strip's stretch (dragged along): three
                // faint arrowheads at that edge, pointing the way they are.
                let (ah, aw, gap) = ((h * 0.42).clamp(6., 12.), (h * 0.26).clamp(4., 7.), ARROWHEAD_GAP);
                let arrowheads = |window: &mut gpui::Window, right: bool| {
                    let mid = f32::from(bounds.top()) + h / 2.;
                    for k in 0..3 {
                        let inner = 4. + k as f32 * (aw + gap);
                        let (base, tip) = if right {
                            let base = f32::from(bounds.right()) - inner - aw;
                            (base, base + aw)
                        } else {
                            let base = f32::from(bounds.left()) + inner + aw;
                            (base, base - aw)
                        };
                        let mut path = gpui::PathBuilder::fill();
                        path.move_to(point(px(base), px(mid - ah / 2.)));
                        path.line_to(point(px(tip), px(mid)));
                        path.line_to(point(px(base), px(mid + ah / 2.)));
                        path.close();
                        if let Ok(path) = path.build() {
                            window.paint_path(path, t.text_dim.opacity(0.3));
                        }
                    }
                };
                if more_left {
                    arrowheads(window, false);
                }
                if hi < all_hi - 1.0 {
                    arrowheads(window, true);
                }
                // Midnights.
                for d in (first_day + 1..=last_day).filter(|_| clock) {
                    let x = x_of(d as f64 * DAY - wall);
                    let line = Bounds::new(point(x, bounds.top()), size(px(1.), bounds.size.height));
                    window.paint_quad(fill(line, t.text_dim.opacity(0.25)));
                }
                // Recordings: how many cameras record, as the bars' height.
                // (Placed by time: the range drawn glides while new
                // recordings come in.)
                let top = data.bins.iter().copied().fold(1f32, f32::max);
                let bin_time = (data.hi - data.lo) / BINS as f64;
                let col = (bin_time / whole) as f32 * w;
                let band = h - 12.;
                for (i, &n) in data.bins.iter().enumerate() {
                    if n <= 0.0 {
                        continue;
                    }
                    let x = x_of(data.lo + i as f64 * bin_time);
                    if x >= bounds.right() {
                        break;
                    }
                    if x + px(col.max(1.)) <= bounds.left() {
                        continue;
                    }
                    let x = x.max(bounds.left());
                    let bh = (n / top).sqrt() * band;
                    let bar = Bounds::new(
                        point(x, bounds.bottom() - px(bh.max(1.))),
                        size(px(col.max(1.)).min(bounds.right() - x), px(bh.max(1.))),
                    );
                    window.paint_quad(fill(bar, t.text_dim.opacity(0.7)));
                }
                // The time frame over them.
                let (fx0, fx1) = (
                    x_of(from).clamp(bounds.left() - px(2.), bounds.right() + px(2.)),
                    x_of(to).clamp(bounds.left() - px(2.), bounds.right() + px(2.)),
                );
                let frame = Bounds::new(point(fx0, bounds.top()), size((fx1 - fx0).max(px(4.)), bounds.size.height));
                window.paint_quad(
                    fill(frame, t.accent.opacity(if held { 0.3 } else { 0.18 }))
                        .corner_radii(px(3.))
                        .border_widths(px(1.))
                        .border_color(t.accent.opacity(0.9)),
                );
                if let Some(p) = playhead.filter(|p| (lo..=hi).contains(p)) {
                    let line = Bounds::new(point(x_of(p), bounds.top()), size(px(1.), bounds.size.height));
                    window.paint_quad(fill(line, t.text));
                }
                let time_at = move |x: Pixels| lo + f64::from(f32::from(x - bounds.left()) / w) * whole;
                let down = weak.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Bubble
                        || ev.button != MouseButton::Left
                        || !bounds.contains(&ev.position)
                    {
                        return;
                    }
                    let at = time_at(ev.position.x);
                    let grip = if start_edge.is_hovered(window) {
                        Grip::Start
                    } else if end_edge.is_hovered(window) {
                        Grip::End
                    } else {
                        Grip::Move
                    };
                    let x = f32::from(ev.position.x);
                    let _ = down.update(cx, |this, cx| {
                        window.focus(&this.focus);
                        // (Every day fitting, a press beside brings the frame
                        // there and holds it, as the strip has nowhere to go.)
                        let beside = this
                            .sequence
                            .as_ref()
                            .filter(|s| !s.strip.fits)
                            .and_then(|s| s.frame())
                            .is_some_and(|(a, b)| !(a..=b).contains(&at));
                        if grip == Grip::Move && ev.click_count == 1 && beside {
                            this.strip_press(x, at, cx);
                        } else {
                            this.sequence_frame_press(at, ev.click_count, grip, window, cx);
                        }
                    });
                    cx.stop_propagation();
                });
                if gliding {
                    window.request_animation_frame();
                }
                if panning {
                    let moved = weak.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Bubble {
                            let x = f32::from(ev.position.x);
                            let _ = moved.update(cx, |this, cx| this.strip_drag(x, w, cx));
                        }
                    });
                    let up = weak.clone();
                    window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                        if phase == gpui::DispatchPhase::Bubble {
                            let _ = up.update(cx, |this, cx| this.strip_release(window, cx));
                        }
                    });
                }
                if held {
                    let moved = weak.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Bubble {
                            let at = time_at(ev.position.x);
                            let _ = moved.update(cx, |this, cx| this.sequence_frame_drag(at, cx));
                        }
                    });
                    let up = weak.clone();
                    window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Bubble {
                            let _ = up.update(cx, |this, cx| this.sequence_frame_release(cx));
                        }
                    });
                }
            },
        )
        .size_full();
        Some(
            div()
                .id("seq-overview")
                .relative()
                .h(px(STRIP_H))
                .mt(px(3.))
                .cursor(if held || panning { gpui::CursorStyle::ClosedHand } else { gpui::CursorStyle::OpenHand })
                .child(strip)
                .children(labels)
                .children(bubbles)
                .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                    // The wheel moves the frame along (down: later).
                    let delta = ev.delta.pixel_delta(px(20.));
                    let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
                    let moved = if dx.abs() > dy.abs() { -dx } else { -dy };
                    let Some(seq) = this.sequence.as_mut() else { return };
                    let Some((_, to)) = seq.frame() else { return };
                    let w = f32::from(seq.view_width()).max(1.);
                    let span = seq.strip.span;
                    seq.strip.glide = None;
                    seq.set_frame_end(to + f64::from(moved / w) * span);
                    seq.panned = Some(std::time::Instant::now());
                    cx.stop_propagation();
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// A press on the strip beside the frame: a drag moves the strip
    /// (where not every day fits), a click brings the frame there.
    fn strip_press(&mut self, x: f32, at: f64, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.strip.glide = None;
        let from0 = seq.strip.from.unwrap_or(0.0);
        seq.strip.pan = Some(StripPan { x0: x, from0, at, moved: false, last: (x, Instant::now()), speed: 0.0 });
        cx.notify();
    }

    fn strip_drag(&mut self, x: f32, w: f32, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let span = seq.strip.span;
        let Some(pan) = seq.strip.pan.as_mut() else { return };
        if !pan.moved && (x - pan.x0).abs() < 4. {
            return;
        }
        pan.moved = true;
        let per_px = span / f64::from(w.max(1.));
        let now = Instant::now();
        let dt = now.duration_since(pan.last.1).as_secs_f64().max(0.001);
        let speed = -f64::from(x - pan.last.0) * per_px / dt;
        pan.speed = pan.speed * 0.3 + speed * 0.7;
        pan.last = (x, now);
        let from = pan.from0 - f64::from(x - pan.x0) * per_px;
        seq.strip.follow = false;
        seq.strip.from = Some(from);
        cx.notify();
    }

    fn strip_release(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some(pan) = seq.strip.pan.take() else { return };
        if !pan.moved {
            // A click: the frame comes there.
            self.sequence_frame_press(pan.at, 1, Grip::Move, window, cx);
            self.sequence_frame_release(cx);
            return;
        }
        // Let go while moving: it glides on.
        if pan.last.1.elapsed().as_secs_f64() < 0.08 && pan.speed.abs() > 0.0 {
            seq.strip.glide = Some((pan.speed, Instant::now()));
        }
        cx.notify();
    }

    /// A press on the overview: on the frame it takes hold of it; beside
    /// it, the frame comes there (centred) and is held. A double click
    /// brings it back to the latest recordings.
    fn sequence_frame_press(
        &mut self,
        at: f64,
        clicks: usize,
        grip: Grip,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some((from, to)) = seq.frame() else { return };
        // A double click on the frame: its dates and times typed in.
        if clicks > 1 && (from..=to).contains(&at) {
            seq.frame_held = None;
            seq.frame_grip = Grip::Move;
            self.show_dialog(super::dialogs::Dialog::TimeFrame, window, cx);
            return;
        }
        if grip != Grip::Move && clicks == 1 {
            seq.frame_grip = grip;
            seq.frame_held = Some(if grip == Grip::Start { to } else { from });
            seq.panned = Some(std::time::Instant::now());
            cx.notify();
            return;
        }
        if clicks > 1 {
            seq.frame_held = None;
            seq.set_frame_end(f64::INFINITY);
            seq.view = seq.fit_all();
            self.sequence_frame_release(cx);
            return;
        }
        if !(from..=to).contains(&at) {
            seq.set_frame_end(at + (to - from) / 2.0);
        }
        let (_, to) = seq.frame().unwrap_or((from, to));
        seq.frame_held = Some(at - to);
        seq.panned = Some(std::time::Instant::now());
        cx.notify();
    }

    fn sequence_frame_drag(&mut self, at: f64, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some(grab) = seq.frame_held else { return };
        match seq.frame_grip {
            Grip::Move => seq.set_frame_end(at - grab),
            Grip::Start => seq.set_frame(at, grab),
            Grip::End => seq.set_frame(grab, at),
        }
        seq.panned = Some(std::time::Instant::now());
        cx.notify();
    }

    /// The frame let go of: the playhead comes into it if it was left
    /// outside (at its first recording), or the frame would follow the
    /// playhead straight back.
    pub(super) fn sequence_frame_release(&mut self, cx: &mut Context<Self>) {
        let playhead = self.sequence_position();
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.frame_held = None;
        // A frame made longer or shorter is kept for the sequence.
        if std::mem::take(&mut seq.frame_grip) != Grip::Move
            && let Some(span) = seq.window
        {
            self.settings.surveillance_windows.insert(seq.key.clone(), span);
            self.settings.save();
        }
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some((from, to)) = seq.frame() else { return };
        cx.notify();
        if playhead.is_some_and(|p| (from..=to).contains(&p)) {
            return;
        }
        let at = seq.first_recording_from(from).filter(|t| *t < to).unwrap_or(from);
        self.sequence_seek(at, cx);
    }

    /// Lets go of what was read for clips outside the time frame, once it
    /// stands still (from `sequence_tick`).
    pub(super) fn sequence_frame_tick(&mut self) {
        let Some(seq) = self.sequence.as_mut().filter(|s| s.frame_moved && s.frame_held.is_none()) else { return };
        seq.frame_moved = false;
        if let Some((from, to)) = seq.frame() {
            seq.let_go_outside(from, to);
        }
    }

    /// Opens the calendar on the month of the time frame, or closes it.
    pub(super) fn sequence_toggle_calendar(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        if seq.calendar.take().is_none() {
            let wall = seq.model.wall_clock.unwrap_or(0) as f64;
            let at = seq.frame().map_or_else(|| seq.model.duration(), |(_, to)| to - 1.0);
            let (year, month, _) = civil_from_days(((wall + at) / DAY).floor() as i64);
            seq.calendar = Some(Calendar { year, month });
        }
        cx.notify();
    }

    fn sequence_calendar_month(&mut self, by: i64, cx: &mut Context<Self>) {
        let Some(c) = self.sequence.as_mut().and_then(|s| s.calendar.as_mut()) else { return };
        let months = c.year * 12 + (c.month - 1) + by;
        c.year = months.div_euclid(12);
        c.month = months.rem_euclid(12) + 1;
        cx.notify();
    }

    /// A day clicked in the calendar: the frame starts at its midnight
    /// (a frame shorter than a day: a little before its first recording),
    /// the whole frame in view and the playhead at its first recording.
    pub(super) fn sequence_calendar_day(&mut self, day: i64, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some(span) = seq.window else {
            // Every recording shown: the timeline goes to that day.
            let start = seq.day_start(day);
            seq.view = seq.clamp_view((start, start + DAY));
            seq.panned = Some(std::time::Instant::now());
            cx.notify();
            return;
        };
        let midnight = seq.day_start(day);
        let first = seq.first_recording_from(midnight).filter(|t| *t < midnight + DAY).unwrap_or(midnight);
        let from = if span >= DAY { midnight } else { first - span * 0.05 };
        seq.set_frame_end(from + span);
        seq.view = seq.fit_all();
        seq.panned = Some(std::time::Instant::now());
        self.sequence_seek(first, cx);
        cx.notify();
    }

    /// The calendar, over the picture above the timeline's right end.
    pub(super) fn render_sequence_calendar(
        &mut self,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let t = self.theme;
        let viewport = window.viewport_size();
        // Above its button, centred on it, within the window (before the
        // button was measured: at the controls' right end).
        let button = CALENDAR_BUTTON.lock().ok().and_then(|b| *b);
        let (left, bottom) = match button {
            Some(b) => {
                let centre = f32::from(b.origin.x + b.size.width / 2.);
                let most = (f32::from(viewport.width) - CALENDAR_W - 4.).max(4.);
                ((centre - CALENDAR_W / 2.).clamp(4., most), f32::from(viewport.height - b.origin.y) + 6.)
            }
            None => (
                (f32::from(viewport.width) - CALENDAR_W - 12.).max(4.),
                f32::from(self.control_bounds.get().size.height) + 8.,
            ),
        };
        let seq = self.sequence.as_mut()?;
        let (year, month) = seq.calendar.as_ref().map(|c| (c.year, c.month))?;
        let data = seq.overview_data();
        let wall = seq.model.wall_clock.unwrap_or(0) as f64;
        let frame_days = seq
            .frame()
            .map(|(from, to)| (((wall + from) / DAY).floor() as i64, ((wall + to - 1e-3) / DAY).floor() as i64));
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let first = days_from_civil(year, month, 1);
        let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
        let length = days_from_civil(ny, nm, 1) - first;
        // Monday first; 1970-01-01 was a Thursday.
        let lead = (first + 3).rem_euclid(7);
        let recorded_this_month = data.days.range(first..first + length).count();
        let arrow = |id: &'static str, label: &'static str, by: i64, cx: &mut Context<Self>| {
            div()
                .id(id)
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .text_color(t.text_dim)
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.sequence_calendar_month(by, cx)))
        };
        let mut grid = div().flex().flex_wrap().w(px(7. * 32.));
        for name in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"] {
            grid = grid.child(
                div()
                    .w(px(32.))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.))
                    .text_color(t.text_dim)
                    .child(name),
            );
        }
        for _ in 0..lead {
            grid = grid.child(div().w(px(32.)).h(px(28.)));
        }
        for n in 0..length {
            let day = first + n;
            let recorded = data.days.contains(&day);
            let in_frame = frame_days.is_some_and(|(a, b)| (a..=b).contains(&day));
            let cell = div()
                .id(("seq-calendar-day", n as usize))
                .w(px(32.))
                .h(px(28.))
                .p(px(2.))
                .child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .text_size(px(12.))
                        .when(recorded, |d| d.bg(t.accent_soft).text_color(t.text).cursor_pointer())
                        .when(!recorded, |d| d.text_color(t.text_dim.opacity(0.45)))
                        .when(in_frame, |d| d.border_1().border_color(t.accent))
                        .child(format!("{}", n + 1)),
                )
                .when(recorded, |d| {
                    d.hover(|s| s.opacity(0.85))
                        .on_click(cx.listener(move |this, _, _, cx| this.sequence_calendar_day(day, cx)))
                });
            grid = grid.child(cell);
        }
        let panel = div()
            .id("seq-calendar")
            .absolute()
            .left(px(left))
            .w(px(CALENDAR_W))
            .bottom(px(bottom))
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .bg(t.popup)
            .border_1()
            .border_color(t.border)
            .rounded(px(8.))
            .shadow_lg()
            .text_color(t.text)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(arrow("seq-calendar-back", "‹", -1, cx))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .justify_center()
                            .text_size(px(13.))
                            .child(format!("{} {year}", MONTHS[(month - 1) as usize])),
                    )
                    .child(arrow("seq-calendar-on", "›", 1, cx)),
            )
            .child(grid)
            .child(div().pt_1().text_size(px(11.)).text_color(t.text_dim).child(match recorded_this_month {
                0 => "No recordings this month".to_owned(),
                1 => "Recordings on 1 day".to_owned(),
                n => format!("Recordings on {n} days"),
            }));
        // A press anywhere else closes it.
        Some(
            div()
                .id("seq-calendar-backdrop")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        if let Some(seq) = this.sequence.as_mut() {
                            seq.calendar = None;
                        }
                        cx.notify();
                    }),
                )
                .child(panel)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{format_stamp, parse_stamp};

    #[test]
    fn stamps_read_and_written() {
        let at = parse_stamp("2026-07-05 14:07").unwrap();
        assert_eq!(format_stamp(at), "2026-07-05 14:07");
        assert_eq!(parse_stamp("2026-07-05T14:07:30"), Some(at + 30.0));
        assert_eq!(parse_stamp("2026-07-05"), parse_stamp("2026-07-05 00:00"));
        assert_eq!(parse_stamp("2026-13-05 14:07"), None);
        assert_eq!(parse_stamp("yesterday"), None);
    }
}
