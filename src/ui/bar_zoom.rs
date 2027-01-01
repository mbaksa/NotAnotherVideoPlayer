//! Zooming the seek bar (a file's, not a sequence's timeline): Ctrl+wheel
//! over the bar zooms its track and the strips drawn with it (keyframes,
//! frame marks, markers, chapters, In–Out) around the pointer; the wheel
//! then moves along, and a scroll bar under the track shows the stretch
//! seen. It stays a seek bar: the picture strips above (filmstrip, barcode,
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
    /// The scroll bar's thumb held, this far into it (fraction of the bar).
    pub grab: f64,
}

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

    /// The scroll bar's thumb moved to start at `from` (by hand).
    pub(super) fn bar_zoom_scroll(&mut self, from: f64, cx: &mut Context<Self>) {
        let (_, span) = self.bar_view();
        if self.bar_zoom.view.is_some() {
            self.set_bar_view(from, span);
            self.bar_zoom.moved = Some(Instant::now());
            cx.notify();
        }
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
