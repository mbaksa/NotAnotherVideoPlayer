//! The stereo level meter beside the control bar's time: two vertical bars,
//! the left and right channels' peaks of what is heard now (−48…0 dBFS),
//! with a peak mark that holds a moment. A view of its own beside the
//! cached chrome (as the picture is), painted where the chrome left room for
//! it (`place`): a view inside the chrome asking for frames would have the
//! whole chrome laid out again with each one. A third, narrower strip
//! beside them (`limiter`) grows down while the loudness limiter presses
//! the peaks (0…12 dB), and one before it shows the ride or compressor
//! (`dynamics`): up from its middle while it raises the sound, down while
//! it lowers it (±12 dB), so the level never changes unseen.

use crate::engine::LevelSource;
use gpui::{
    Bounds, Context, Hsla, IntoElement, Pixels, Render, Styled, Window, canvas, div, point, prelude::*, px, size,
};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

/// The bars' range, in dB below full scale.
const FLOOR_DB: f32 = -48.;
/// How fast a bar falls (dB a second) and how long the peak mark holds.
const FALL_DB: f32 = 30.;
const HOLD: f32 = 1.2;
/// Each bar's width, the gap between them, and the meter's height.
pub const BAR: f32 = 4.;
pub const GAP: f32 = 2.;
pub const WIDTH: f32 = 2. * BAR + GAP;
pub const HEIGHT: f32 = 26.;
/// The limiter's strip: its width, and the pressing its whole height stands for.
const LIMIT_BAR: f32 = 3.;
const LIMIT_RANGE_DB: f32 = 12.;
/// How fast the limiter's strip comes back (dB a second).
const LIMIT_BACK_DB: f32 = 20.;

/// The meter's width, with the limiter's strip or without.
pub fn width(limiter: bool) -> f32 {
    if limiter { WIDTH + 2. * (GAP + LIMIT_BAR) } else { WIDTH }
}

/// The ride's strip: the gain its half height stands for (dB).
const RIDE_RANGE_DB: f32 = 12.;

pub struct VuMeter {
    source: LevelSource,
    /// Where the chrome left room for it (None: not shown).
    pub place: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Something is heard now (set by the player view): when not, the bars
    /// fall to nothing and no more frames are asked for.
    pub active: bool,
    /// Shown levels and peak marks (0..1 of the bar), with when each peak was set.
    shown: [f32; 2],
    peak: [(f32, Instant); 2],
    /// Whether the limiter's strip shows, how far it presses as shown (dB)
    /// and its mark (the most lately, held a moment).
    pub limiter: bool,
    pressed: f32,
    pressed_mark: (f32, Instant),
    /// The ride's gain as shown (dB), eased.
    ride: f32,
    last: Instant,
    pub colors: Colors,
}

#[derive(Clone, Copy)]
pub struct Colors {
    pub track: Hsla,
    pub low: Hsla,
    pub high: Hsla,
    pub over: Hsla,
    /// The ride's strip (the brand's purple).
    pub ride: Hsla,
}

/// The bars' colors: the accent, then amber, then red near full scale, on
/// a neutral track.
pub fn meter_colors(t: &super::theme::Theme) -> Colors {
    // Quiet sound in a quieter blue, so the meter doesn't call for
    // attention beside the picture. Dark theme: a darker accent.
    // Light theme: the waveform's light blue (`waveform::rasterize_peaks`).
    let low = if t.chrome.l < 0.5 {
        gpui::hsla(t.accent.h, t.accent.s * 0.8, t.accent.l * 0.55, 1.)
    } else {
        gpui::rgb(0x88b8ce).into()
    };
    Colors {
        track: t.surface_alt,
        low,
        high: gpui::hsla(40. / 360., 0.9, 0.55, 1.),
        over: t.danger,
        ride: ride_color(),
    }
}

/// The ride's color wherever it is drawn: the icon's purple (`#A548A5`).
pub fn ride_color() -> Hsla {
    gpui::rgb(0xA548A5).into()
}

impl super::player::PlayerView {
    /// Whether the level meter shows: set, and something with sound open.
    pub(super) fn level_meter_shown(&self) -> bool {
        self.settings.show_level_meter
            && self.player.with_state(|s| {
                s.media.as_ref().is_some_and(|m| m.tracks_of(crate::engine::TrackKind::Audio).next().is_some())
            })
    }

    /// From `tick`: the meter runs while something is heard.
    pub(super) fn level_meter_tick(&mut self, cx: &mut Context<Self>) {
        let active = self.level_meter_shown() && self.player.with_state(|s| s.status == crate::engine::Status::Playing);
        let colors = meter_colors(&self.theme);
        let limiter = self.settings.show_limiter_meter;
        for meter in [self.level_meter.clone(), self.level_meter_detached.clone()] {
            meter.update(cx, |m, cx| {
                m.colors = colors;
                if m.limiter != limiter {
                    m.limiter = limiter;
                    cx.notify();
                }
                if m.active != active {
                    m.active = active;
                    cx.notify();
                }
            });
        }
        if active || !self.music.is_some() {
            self.player.listen(active || self.music.is_some());
        }
    }
}

impl VuMeter {
    pub fn new(source: LevelSource, colors: Colors) -> Self {
        let now = Instant::now();
        Self {
            source,
            place: Rc::default(),
            active: false,
            shown: [0.; 2],
            peak: [(0., now); 2],
            limiter: false,
            pressed: 0.,
            pressed_mark: (0., now),
            ride: 0.,
            last: now,
            colors,
        }
    }

    /// A sample's peak as a fraction of the bar.
    fn fraction(peak: f32) -> f32 {
        if peak <= 0. {
            return 0.;
        }
        let db = 20. * peak.log10();
        ((db - FLOOR_DB) / -FLOOR_DB).clamp(0., 1.)
    }

    /// Moves the bars on to now. True while anything still moves.
    fn step(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32().min(0.1);
        self.last = now;
        let target = if self.active { self.source.peaks(0.05).unwrap_or([0.; 2]) } else { [0.; 2] };
        let fall = FALL_DB / -FLOOR_DB * dt;
        let mut moving = self.active;
        for (c, &peak) in target.iter().enumerate() {
            let level = Self::fraction(peak);
            // Up at once, down slowly.
            self.shown[c] = if level >= self.shown[c] { level } else { (self.shown[c] - fall).max(level) };
            let (mark, at) = self.peak[c];
            if self.shown[c] >= mark || now.duration_since(at).as_secs_f32() > HOLD {
                self.peak[c] = (self.shown[c], now);
            }
            moving |= self.shown[c] > 0. || self.peak[c].0 > 0.;
        }
        // The limiter: down at once, back slowly (taken even when hidden,
        // so it shows nothing stale once turned on).
        let pressed = if self.active { self.source.limiting() } else { 0. };
        self.pressed = if pressed >= self.pressed { pressed } else { (self.pressed - LIMIT_BACK_DB * dt).max(pressed) };
        let (mark, at) = self.pressed_mark;
        if self.pressed >= mark || now.duration_since(at).as_secs_f32() > HOLD {
            self.pressed_mark = (self.pressed, now);
        }
        // The ride or compressor: eased over ~50 ms (its changes are slow
        // or the compressor's quick ones would flicker).
        let ride = if self.active { self.source.ride() } else { 0. };
        self.ride += (ride - self.ride) * (dt / 0.05).min(1.);
        if self.ride.abs() < 0.02 {
            self.ride = 0.;
        }
        moving || self.pressed > 0. || self.pressed_mark.0 > 0. || self.ride != 0.
    }
}

impl Render for VuMeter {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.step() {
            window.request_animation_frame();
        }
        let (shown, peak, colors) = (self.shown, [self.peak[0].0, self.peak[1].0], self.colors);
        let limiter = self.limiter.then_some((self.pressed, self.pressed_mark.0, self.ride));
        let place = self.place.clone();
        div().absolute().size_full().child(
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let Some(b) = place.get() else { return };
                    for c in 0..2 {
                        let x = b.origin.x + px(c as f32 * (BAR + GAP));
                        let h = f32::from(b.size.height);
                        let bar = |from: f32, to: f32| {
                            Bounds::new(
                                point(x, b.origin.y + px(h * (1. - to))),
                                size(px(BAR), px((h * (to - from)).max(0.))),
                            )
                        };
                        window.paint_quad(gpui::fill(bar(0., 1.), colors.track));
                        // −48…−12 dB, −12…−3, −3…0.
                        let zones = [(0., 0.75, colors.low), (0.75, 0.9375, colors.high), (0.9375, 1., colors.over)];
                        for (from, to, color) in zones {
                            let top = shown[c].min(to);
                            if top > from {
                                window.paint_quad(gpui::fill(bar(from, top), color));
                            }
                        }
                        if peak[c] > 0.01 {
                            let color = zones.iter().find(|z| peak[c] <= z.1).map_or(colors.over, |z| z.2);
                            let mark = (peak[c] - 1. / h).max(0.);
                            window.paint_quad(gpui::fill(bar(mark, peak[c]), color));
                        }
                    }
                    // The limiter's strip, from the top down: amber, red
                    // past 6 dB.
                    if let Some((pressed, mark, ride)) = limiter {
                        // The ride: a middle line, up raises, down lowers.
                        let h = f32::from(b.size.height);
                        let rx = b.origin.x + px(WIDTH + GAP);
                        let mid = h / 2.;
                        window.paint_quad(gpui::fill(
                            Bounds::new(point(rx, b.origin.y), size(px(LIMIT_BAR), px(h))),
                            colors.track,
                        ));
                        let reach = (ride.abs() / RIDE_RANGE_DB).min(1.) * mid;
                        if reach >= 0.5 {
                            let top = if ride > 0. { mid - reach } else { mid };
                            window.paint_quad(gpui::fill(
                                Bounds::new(point(rx, b.origin.y + px(top)), size(px(LIMIT_BAR), px(reach))),
                                colors.ride,
                            ));
                        }
                        window.paint_quad(gpui::fill(
                            Bounds::new(point(rx, b.origin.y + px(mid - 0.5)), size(px(LIMIT_BAR), px(1.))),
                            colors.low,
                        ));
                        let x = b.origin.x + px(WIDTH + 2. * GAP + LIMIT_BAR);
                        let strip = |from: f32, to: f32| {
                            Bounds::new(point(x, b.origin.y + px(h * from)), size(px(LIMIT_BAR), px(h * (to - from))))
                        };
                        window.paint_quad(gpui::fill(strip(0., 1.), colors.track));
                        let f = |db: f32| (db / LIMIT_RANGE_DB).clamp(0., 1.);
                        let half = 0.5;
                        if pressed > 0.05 {
                            window.paint_quad(gpui::fill(strip(0., f(pressed).min(half)), colors.high));
                            if f(pressed) > half {
                                window.paint_quad(gpui::fill(strip(half, f(pressed)), colors.over));
                            }
                        }
                        if mark > 0.05 {
                            let at = f(mark);
                            let color = if at > half { colors.over } else { colors.high };
                            window.paint_quad(gpui::fill(strip((at - 1. / h).max(0.), at.max(1. / h)), color));
                        }
                    }
                },
            )
            .size_full(),
        )
    }
}
