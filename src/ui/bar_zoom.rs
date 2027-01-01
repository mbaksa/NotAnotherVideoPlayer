//! Zooming the seek bar (a file's, not a sequence's timeline): Ctrl+wheel
//! over the bar zooms its track and the strips drawn with it (keyframes,
//! frame marks, markers, chapters, In–Out) around the pointer; the wheel
//! then moves along, and a scroll bar under the track shows the stretch
//! seen. Ctrl+drag on the bar moves the stretch (its edges zoom), and so
//! do its edges on the whole-file strips and the scroll bar without Ctrl;
//! View › Zoom Seek Bar zooms to this run's last zoom (or half the file).
//! It stays a seek bar: the picture strips above (filmstrip, barcode,
//! waveform, bitrate) still show the whole file, with the stretch seen
//! outlined on them.

use super::player::{PlayerView, Wheel};
use gpui::{Bounds, Context, Pixels, ScrollDelta, ScrollWheelEvent};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The narrowest stretch shown, in seconds.
const NARROWEST: f64 = 1.0;
/// Each notch of the wheel zooms by this much.
const NOTCH: f64 = 0.8;
/// After the view is moved by hand, it doesn't follow the playhead for
/// this long.
const HANDS_OFF: Duration = Duration::from_secs(4);

#[derive(Default)]
pub struct BarZoom {
    /// The stretch shown: where it starts and how long it is, as fractions
    /// of the bar. None: the whole file.
    view: Option<(f64, f64)>,
    /// What it is for: another file starts with the whole bar.
    source: Option<crate::engine::MediaSource>,
    moved: Option<Instant>,
    wheel: Wheel,
    /// The zoomed rows' own bounds (as wide as the whole file would be at
    /// this zoom), for turning the pointer into a time.
    pub inner: Rc<Cell<Bounds<Pixels>>>,
    /// The pointer over the bar is in the zoomed rows (else over the strips
    /// showing the whole file): where the hover label goes.
    pub hover_zoomed: bool,
    /// The stretch shown held by hand (Ctrl, an edge, the scroll bar).
    pub hold: Option<Hold>,
    /// The pointer is on an edge of the stretch shown (a resize cursor), or
    /// Ctrl is held over a zoomed bar (a hand).
    pub cursor: Option<gpui::CursorStyle>,
    /// This run's last zoom, for View › Zoom Seek Bar (not kept across runs).
    last_span: Option<f64>,
}

/// How the stretch shown is held.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hold {
    /// Moved, held this far from its start.
    Move(f64),
    /// Its start moved (its end stays).
    Start,
    /// Its end moved (its start stays).
    End,
}

/// How near an edge of the stretch the pointer takes it (logical pixels).
const EDGE: f32 = 6.0;

impl PlayerView {
    /// The stretch of the bar shown: (start, length), (0, 1) unzoomed.
    pub(super) fn bar_view(&self) -> (f64, f64) {
        self.bar_zoom.view.unwrap_or((0.0, 1.0))
    }

    fn bar_narrowest(&self) -> f64 {
        let dur = self.player.duration();
        if dur > 0.0 { (NARROWEST / dur).min(1.0) } else { 1.0 }
    }

    fn set_bar_view(&mut self, from: f64, span: f64) {
        let span = span.clamp(self.bar_narrowest(), 1.0);
        self.bar_zoom.view = (span < 0.999).then(|| (from.clamp(0.0, 1.0 - span), span));
        if self.bar_zoom.view.is_some() {
            self.bar_zoom.last_span = Some(span);
        }
    }

    /// What pressing at `x` (0..1 across the whole bar, `width` pixels)
    /// would take of the stretch shown: an edge, or the stretch itself.
    /// None when unzoomed or beside it.
    pub(super) fn bar_zoom_hit(&self, x: f32, width: f32) -> Option<Hold> {
        let (from, span) = self.bar_zoom.view?;
        let x = f64::from(x);
        let px = |f: f64| (f * f64::from(width)) as f32;
        let (to_start, to_end) = (px((x - from).abs()), px((x - from - span).abs()));
        if to_start <= EDGE && to_start <= to_end {
            Some(Hold::Start)
        } else if to_end <= EDGE {
            Some(Hold::End)
        } else if x > from && x < from + span {
            Some(Hold::Move(x - from))
        } else {
            None
        }
    }

    /// Starts holding the stretch shown at `x` (0..1 across the bar): as
    /// `hit` says, else (beside it) centred there and moved.
    pub(super) fn bar_zoom_hold(&mut self, hit: Option<Hold>, x: f32, cx: &mut Context<Self>) {
        let (_, span) = self.bar_view();
        let hold = hit.unwrap_or(Hold::Move(span / 2.0));
        self.bar_zoom.hold = Some(hold);
        self.bar_zoom_held(x, cx);
    }

    /// Presses at `x` across the bar whose bounds are `bar`: holds the
    /// stretch shown (see [`Self::bar_zoom_hold`]) until the button is let go.
    pub(super) fn bar_zoom_drag(
        &mut self,
        hit: Option<Hold>,
        x: f32,
        bar: Rc<Cell<Bounds<Pixels>>>,
        cx: &mut Context<Self>,
    ) {
        self.bar_zoom_hold(hit, x, cx);
        let on_change: super::player::SliderFn = Rc::new(|this, f, _, cx| this.bar_zoom_held(f, cx));
        let on_release: super::player::SliderFn = Rc::new(|this, _, _, cx| {
            this.bar_zoom.hold = None;
            cx.notify();
        });
        self.drag = Some(super::player::Drag {
            shield: Some(match hit {
                Some(Hold::Start | Hold::End) => gpui::CursorStyle::ResizeLeftRight,
                _ => gpui::CursorStyle::ClosedHand,
            }),
            bounds: bar,
            vertical: false,
            on_change,
            on_release: Some(on_release),
            last: x,
        });
    }

    /// The pointer over the bar at `x` (0..1 across, `width` pixels): the
    /// cursor for holding the stretch shown. `anywhere`: Ctrl is held (the
    /// whole bar holds it); else only its edges on the whole-file strips
    /// and the scroll bar do. True when it changed.
    pub(super) fn bar_zoom_cursor(&mut self, x: f32, width: f32, anywhere: bool, on_strips: bool) -> bool {
        let hit = self.bar_zoom_hit(x, width);
        let cursor = match hit {
            Some(Hold::Start | Hold::End) if anywhere || on_strips => Some(gpui::CursorStyle::ResizeLeftRight),
            _ if anywhere && self.bar_zoom.view.is_some() => Some(gpui::CursorStyle::OpenHand),
            _ => None,
        };
        let changed = cursor != self.bar_zoom.cursor;
        self.bar_zoom.cursor = cursor;
        changed
    }

    /// The pointer moved to `x` (0..1 across the bar) while holding it.
    pub(super) fn bar_zoom_held(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some(hold) = self.bar_zoom.hold else { return };
        let Some((from, span)) = self.bar_zoom.view else { return };
        let x = f64::from(x).clamp(0.0, 1.0);
        let least = self.bar_narrowest();
        match hold {
            Hold::Move(grab) => self.set_bar_view(x - grab, span),
            Hold::Start => {
                let end = from + span;
                let start = x.min(end - least);
                self.set_bar_view(start, end - start);
            }
            Hold::End => {
                let end = x.max(from + least);
                self.set_bar_view(from, end - from);
            }
        }
        // Dragged out to the whole file, it stays zoomed a hair short of it,
        // so letting go doesn't lose the hold.
        if self.bar_zoom.view.is_none() {
            self.bar_zoom.view = Some((0.0, 0.998));
        }
        self.bar_zoom.moved = Some(Instant::now());
        cx.notify();
    }

    /// View › Zoom Seek Bar: zoomed (this run's last zoom, else half the
    /// file) around the playhead, or back to the whole file.
    pub(super) fn bar_zoom_toggle(&mut self, cx: &mut Context<Self>) {
        if self.bar_zoom.view.is_some() {
            return self.bar_zoom_reset(cx);
        }
        if self.player.duration() <= 0.0 {
            return;
        }
        let span = self.bar_zoom.last_span.unwrap_or(0.5);
        let at = f64::from(self.bar_fraction(self.shown_position()));
        self.set_bar_view(at - span / 2.0, span);
        self.bar_zoom.moved = Some(Instant::now());
        cx.notify();
    }

    /// The wheel over the seek bar, `x` the pointer across it (0..1) and
    /// `width` the bar's in pixels: with Ctrl (⌘) it zooms there, else it
    /// moves a zoomed bar along. False when it did nothing (unzoomed).
    pub(super) fn bar_zoom_wheel(&mut self, ev: &ScrollWheelEvent, x: f32, width: f32, cx: &mut Context<Self>) -> bool {
        let (from, span) = self.bar_view();
        if ev.modifiers.secondary() {
            let steps = self.bar_zoom.wheel.steps(ev);
            if steps != 0 {
                let new = span * NOTCH.powi(steps);
                // The moment under the pointer stays under it.
                let at = from + f64::from(x) * span;
                let new = new.clamp(self.bar_narrowest(), 1.0);
                self.set_bar_view(at - f64::from(x) * new, new);
                self.bar_zoom.moved = Some(Instant::now());
                cx.notify();
            }
            return true;
        }
        if self.bar_zoom.view.is_none() {
            return false;
        }
        // Touchpads move it smoothly, sideways or up and down; a wheel by
        // a tenth of the stretch a notch (down: later).
        let by = match ev.delta {
            ScrollDelta::Pixels(p) => {
                let d = if f32::from(p.x).abs() > f32::from(p.y).abs() { p.x } else { p.y };
                -f64::from(f32::from(d)) / f64::from(width.max(1.0)) * span
            }
            ScrollDelta::Lines(p) => {
                let d = if p.x.abs() > p.y.abs() { p.x } else { p.y };
                -f64::from(d) / 3.0 * span * 0.1
            }
        };
        if by != 0.0 {
            self.set_bar_view(from + by, span);
            self.bar_zoom.moved = Some(Instant::now());
            cx.notify();
        }
        true
    }

    /// Back to the whole file.
    pub(super) fn bar_zoom_reset(&mut self, cx: &mut Context<Self>) {
        if self.bar_zoom.view.take().is_some() {
            cx.notify();
        }
    }

    /// From `tick`: another file shows whole; while playing, a zoomed bar
    /// turns the page when the playhead leaves it (not while held, nor
    /// soon after the view was moved by hand).
    pub(super) fn bar_zoom_tick(&mut self, cx: &mut Context<Self>) {
        let source = self.player.with_state(|s| s.source.clone());
        if source != self.bar_zoom.source {
            self.bar_zoom.source = source;
            self.bar_zoom.view = None;
            return;
        }
        let Some((from, span)) = self.bar_zoom.view else { return };
        if self.scrub.is_some()
            || self.drag.is_some()
            || self.player.paused()
            || self.bar_zoom.moved.is_some_and(|t| t.elapsed() < HANDS_OFF)
        {
            return;
        }
        let f = f64::from(self.bar_fraction(self.shown_position()));
        let backward = self.shown_speed() < 0.0;
        if f < from || f > from + span {
            // The playhead near the edge it comes in from.
            let to = if backward { f - span * 0.95 } else { f - span * 0.05 };
            self.set_bar_view(to, span);
            cx.notify();
        }
    }
}
