//! What normalizing does to the file playing, shown: a strip above the seek
//! bar (how loud it plays over time against the target, and beneath it
//! where the limiter presses the peaks and how hard), and the same over the
//! whole file with a few numbers in the looks window's Interpret tab (how
//! much of the time the limiter works, the loudness range). Made from the
//! loudness measurement's 100 ms stretches (`loudness::Levels`), with the
//! gain the engine plays the file with.

use super::player::PlayerView;
use crate::engine::dynamics::{self, Leveled, Period};
use crate::engine::loudness::{self, Leveling, Levels, Limiting, Loudness};
use gpui::*;
use std::path::PathBuf;
use std::sync::Arc;

/// The strip's height above the seek bar: the loudness part, the gap and
/// the limiter's part beneath it.
pub(super) const STRIP: f32 = 22.0;
const LOUD_H: f32 = 15.0;
const PRESS_H: f32 = 6.0;
/// The loudness part's range: from this far below the target up to this far
/// above it (LU).
const BELOW: f32 = 30.0;
const ABOVE: f32 = 6.0;
/// What the limiter's full height stands for (dB).
const PRESS_RANGE: f32 = 12.0;

/// How the file playing plays: measured, leveled (`dynamics::level`, as
/// the engine does), limited.
#[derive(Clone)]
pub(super) struct Playing {
    pub loudness: Option<Loudness>,
    pub levels: Option<Arc<Levels>>,
    pub leveled: Leveled,
    pub leveling: Leveling,
    pub duration: f64,
    /// Played as a clip of the open sequence (as recorded unless set).
    pub in_sequence: bool,
}

impl Playing {
    /// The limiter's work over the whole file, and the loudness range (as
    /// measured, and as played).
    pub fn summary(&self) -> Option<(Limiting, Option<f32>)> {
        let levels = self.levels.as_ref()?;
        let limiting = if self.leveled.limits { levels.limiting(|i| self.leveled.at(i)) } else { Limiting::default() };
        Some((limiting, levels.range()))
    }

    /// The range as ridden (LU), when ridden.
    pub fn ridden_range(&self) -> Option<f32> {
        let levels = self.levels.as_ref()?;
        let curve = self.leveled.curve.as_ref()?;
        levels.ridden(curve).range()
    }
}

/// The last worked out, by (file, stream, settings generation, settings
/// that change it, the period).
#[derive(Default)]
pub(super) struct Memo {
    key: Option<(PathBuf, usize, u64, String, Option<String>)>,
    made: Option<Playing>,
    /// The file shown without its stretches yet, and when they came for
    /// it: the strip fades in then (read from the cache at once, it is
    /// simply there).
    waiting_for: Option<PathBuf>,
    arrived: Option<(PathBuf, std::time::Instant)>,
}

/// How long the strip takes to fade in once its measurement comes.
const FADE_IN: std::time::Duration = std::time::Duration::from_millis(500);

impl PlayerView {
    /// The file playing (the chosen camera's in a sequence) and its audio
    /// stream.
    fn normalized_file(&self) -> Option<(PathBuf, usize, f64)> {
        self.sequence_chosen_player().with_state(|s| {
            let Some(crate::engine::MediaSource::File(p)) = &s.source else { return None };
            let Some(crate::engine::TrackId::Stream(i)) = s.selected.audio else { return None };
            Some((p.clone(), i, s.media.as_ref().map_or(0.0, |m| m.duration)))
        })
    }

    /// The period of the day in force now.
    pub(super) fn loudness_period_now(&self) -> Option<Period> {
        dynamics::period_for(
            &self.settings.loudness_periods(),
            self.settings.loudness_by_time,
            self.settings.loudness_period_chosen.as_ref(),
            dynamics::unix_now(),
        )
    }

    /// How the file playing plays (measured in the background if need be:
    /// the settings' generation moves on when it is done).
    pub(super) fn playing_normalization(&self) -> Option<Playing> {
        let (file, stream, duration) = self.normalized_file()?;
        let period = self.loudness_period_now();
        let most = self.settings.loudness_most_limiting();
        let key = (
            file.clone(),
            stream,
            crate::engine::media_settings::generation(),
            format!("{most} {:?} {}", self.settings.dynamics_method, self.settings.normalize_loudness),
            period.as_ref().map(|p| format!("{p:?}")),
        );
        {
            let memo = self.normalization.borrow();
            if memo.key.as_ref() == Some(&key) {
                return memo.made.clone().map(|p| Playing { duration, ..p });
            }
        }
        let dir = self.settings.thumbnail_cache_dir();
        let leveling = crate::engine::media_settings::resolve(&file)
            .leveling
            .unwrap_or(self.settings.leveling)
            .switched(self.settings.normalize_loudness);
        let in_sequence = self.media_overrides.read().in_open_sequence(&file);
        let loudness = loudness::cached(&file, stream, &dir);
        let levels = loudness::levels_or_measure(&file, stream, &dir).map(Arc::new);
        let leveled = dynamics::level(
            leveling,
            loudness,
            levels.as_deref(),
            period.as_ref(),
            most,
            self.settings.dynamics_method,
        );
        let made = Playing { loudness, levels, leveled, leveling, duration, in_sequence };
        let mut memo = self.normalization.borrow_mut();
        if made.levels.is_none() {
            memo.waiting_for = Some(file.clone());
        } else if memo.waiting_for.as_ref() == Some(&file) {
            memo.waiting_for = None;
            memo.arrived = Some((file.clone(), std::time::Instant::now()));
        }
        if memo.arrived.as_ref().is_some_and(|(f, _)| *f != file) {
            memo.arrived = None;
        }
        memo.key = Some(key);
        memo.made = Some(made.clone());
        Some(made)
    }

    /// Whether the seek bar has the normalization strip: set, and a file
    /// with sound that can be sought (its room is kept while it is measured).
    pub(super) fn normalization_strip_shown(&self) -> bool {
        self.settings.show_normalization_strip
            && self.sequence.is_none()
            && self.player.with_state(|s| {
                matches!(s.source, Some(crate::engine::MediaSource::File(_)))
                    && s.media
                        .as_ref()
                        .is_some_and(|m| m.seekable && m.tracks_of(crate::engine::TrackKind::Audio).next().is_some())
            })
    }

    /// The room the strips above the seek bar take (keyframes,
    /// normalization).
    pub(super) fn track_strips_h(&self) -> f32 {
        self.keyframe_strip_h()
            + if self.normalization_strip_shown() { self.normalization_strip_height() + 2.0 } else { 0.0 }
    }

    /// The strip's element: painted across the bar's inner width (the whole
    /// file, so it zooms with the bar), only the part in view.
    pub(super) fn normalization_strip(&self) -> AnyElement {
        let playing = self.playing_normalization();
        let t = self.theme;
        let fade = self.normalization_fade();
        div()
            .size_full()
            .opacity(fade)
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        if fade < 1.0 {
                            window.request_animation_frame();
                        }
                        paint_strip(window, b, playing.as_ref(), &t)
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    /// The strip's opacity: fading in just after its measurement came.
    fn normalization_fade(&self) -> f32 {
        let mut memo = self.normalization.borrow_mut();
        let Some((_, at)) = memo.arrived.as_ref() else { return 1.0 };
        let t = at.elapsed().as_secs_f32() / FADE_IN.as_secs_f32();
        if t >= 1.0 {
            memo.arrived = None;
            return 1.0;
        }
        // Eased, as the visualizations' fades.
        t * t * (3.0 - 2.0 * t)
    }

    /// The Interpret tab's picture of the whole file and its numbers.
    /// The Interpret tab's graph and lines, and the height they take.
    pub(super) fn normalization_summary(&self) -> Option<(Div, f32)> {
        let playing = self.playing_normalization()?;
        let t = self.theme;
        let (limiting, range) = playing.summary().unzip();
        let mut lines = Vec::new();
        if let Some(p) = playing
            .leveled
            .period
            .as_ref()
            .filter(|_| matches!(playing.leveling, Leveling::Normalized | Leveling::NormalizedFull))
        {
            let range = match (playing.leveling, p.range) {
                (Leveling::Normalized, Some(r)) => format!(", range at most {r:.0} LU"),
                _ => ", full range".to_owned(),
            };
            lines.push(format!("{}: {} LUFS{range}", p.name, fmt_db(p.target)));
        }
        let normalized = matches!(playing.leveling, Leveling::Normalized | Leveling::NormalizedFull);
        if !self.settings.normalize_loudness {
            lines.push("Normalizing is off (Audio › Normalize Loudness): files play as recorded".to_owned());
        } else if let Some(curve) = playing.leveled.curve.as_ref().filter(|_| normalized) {
            // What the ride does, where a person can see it (purple above).
            let heard: Vec<f32> = playing
                .levels
                .as_ref()
                .map(|lv| (0..curve.len()).filter(|&i| lv.heard(i)).map(|i| curve[i]).collect())
                .unwrap_or_default();
            let up = heard.iter().copied().fold(0f32, f32::max);
            let down = heard.iter().copied().fold(0f32, f32::min);
            let moved = heard.iter().filter(|g| g.abs() > 1.0).count() as f32 / heard.len().max(1) as f32;
            lines.push(format!(
                "Riding: quiet passages raised by up to {up:.1} dB, loud ones lowered by up to {:.1} dB; \
                 changed by more than 1 dB {} of the time (purple in the graph)",
                -down,
                share(moved)
            ));
        } else if let Some(c) = playing.leveled.compressor.filter(|_| normalized) {
            lines.push(format!(
                "Compressor as it plays: {:.1}:1 above {} dBFS, {} dB made up (the level meter's middle strip \
                 shows it working)",
                c.ratio,
                fmt_db(c.threshold),
                fmt_db(c.makeup)
            ));
        }
        if playing.in_sequence {
            lines.push("A sequence's clip: as recorded unless it, its camera or the sequence set a level".to_owned());
        }
        if let Some(l) = limiting {
            lines.push(if !playing.leveled.limits {
                "The limiter is off (as recorded)".to_owned()
            } else if l.most < 0.05 {
                "The limiter never presses this file".to_owned()
            } else {
                format!(
                    "Limiter: presses {} of the time by over 1 dB, {} by over 3 dB, {} by over 6 dB; at most {:.1} dB",
                    share(l.over[0]),
                    share(l.over[1]),
                    share(l.over[2]),
                    l.most
                )
            });
        }
        if let Some(Some(r)) = range {
            lines.push(match playing.ridden_range() {
                Some(now) => format!("Loudness range {r:.1} LU, played narrowed to {now:.1} LU"),
                None => format!("Loudness range {r:.1} LU (quieter and louder passages this far apart)"),
            });
        }
        let fade = self.normalization_fade();
        let graph = div().mt_1().h(px(44.)).w_full().rounded(px(3.)).bg(t.surface_alt).overflow_hidden().child(
            div().size_full().opacity(fade).child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        if fade < 1.0 {
                            window.request_animation_frame();
                        }
                        paint_strip(window, b, Some(&playing), &t)
                    },
                )
                .size_full(),
            ),
        );
        let waiting = limiting.is_none();
        let height = 48.0
            + if waiting { text_height("Measuring the sound stretch by stretch…") } else { 0.0 }
            + lines.iter().map(|l| text_height(l)).sum::<f32>();
        Some((
            div()
                .flex()
                .flex_col()
                .child(graph)
                .children(waiting.then(|| {
                    div()
                        .pt_1()
                        .text_size(px(11.))
                        .text_color(t.text_dim)
                        .child("Measuring the sound stretch by stretch…")
                }))
                .children(lines.into_iter().map(|l| div().pt_1().text_size(px(11.)).text_color(t.text_dim).child(l))),
            height,
        ))
    }
}

/// The height a line of the Interpret tab's small text takes (its top
/// padding and each line it wraps to; the tab's width holds ~58 of its
/// characters, a little fewer than fit, so it never falls short).
pub(super) fn text_height(text: &str) -> f32 {
    let lines = text.chars().count().div_ceil(58).max(1);
    4.0 + 15.0 * lines as f32
}

/// A number of decibels with its sign, a minus sign proper.
pub(super) fn fmt_db(db: f32) -> String {
    let rounded = (db * 10.0).round() / 10.0;
    let text = if rounded.fract() == 0.0 { format!("{:.0}", rounded.abs()) } else { format!("{:.1}", rounded.abs()) };
    match rounded {
        r if r > 0.0 => format!("+{text}"),
        r if r < 0.0 => format!("\u{2212}{text}"),
        _ => text,
    }
}

/// A share of the time, as a percentage a person reads.
fn share(s: f32) -> String {
    let p = s * 100.0;
    match p {
        0.0 => "none".to_owned(),
        p if p < 0.1 => "under 0.1%".to_owned(),
        p if p < 10.0 => format!("{p:.1}%"),
        p => format!("{p:.0}%"),
    }
}

/// Paints the normalization over `b` (the whole file across its width):
/// the loudness as played (grey, lighter above the target, a line at the
/// target) in the upper part, the limiter's pressing hanging down in the
/// lower (amber, red past 6 dB). Columns outside the visible part are left.
fn paint_strip(window: &mut Window, b: Bounds<Pixels>, playing: Option<&Playing>, t: &super::theme::Theme) {
    let Some(p) = playing else { return };
    let Some(levels) = p.levels.as_ref().filter(|l| !l.is_empty()) else { return };
    let width = f32::from(b.size.width);
    let height = f32::from(b.size.height);
    if width < 1.0 || height < 4.0 {
        return;
    }
    // The parts' heights, scaled to the room (the Interpret tab's is taller).
    let scale = height / STRIP;
    let (loud_h, press_h) = (LOUD_H * scale, PRESS_H * scale);
    let press_top = height - press_h;
    let duration = if p.duration > 0.0 { p.duration } else { levels.len() as f64 * Levels::STRETCH };
    let per_px = duration / f64::from(width) / Levels::STRETCH;
    let mask = window.content_mask().bounds;
    let from = (f32::from(mask.left() - b.left())).max(0.0).floor();
    let to = (f32::from(mask.right() - b.left())).min(width).ceil();
    // The played loudness's range: the target (normalized) or the file's
    // own loudness raised by the gain.
    let target = p.leveled.period.as_ref().map_or(-14.0, |q| q.target);
    let reference = match p.leveling {
        Leveling::Normalized | Leveling::NormalizedFull => target,
        _ => p.loudness.map_or(target, |l| l.lufs + p.leveled.gain),
    };
    let y_of = |lufs: f32| loud_h * (1.0 - ((lufs - (reference - BELOW)) / (BELOW + ABOVE)).clamp(0.0, 1.0));
    let target_y = y_of(reference);
    let grey = gpui::rgb(0x6e6e6e);
    let light = gpui::rgb(0xa8a8a8);
    let amber = gpui::hsla(40. / 360., 0.9, 0.55, 1.);
    let ride = super::vu_meter::ride_color();
    let mut ride_marks = Vec::new();
    let mut x = from;
    while x < to {
        let a = (f64::from(x) * per_px).floor() as usize;
        // At least the 400 ms around the column, so a zoomed-in strip
        // doesn't flicker stretch by stretch.
        let mut lo = a;
        let mut hi = ((f64::from(x + 1.0) * per_px).ceil() as usize).max(a + 1);
        if hi - lo < 4 {
            let mid = (lo + hi) / 2;
            lo = mid.saturating_sub(2);
            hi = mid + 2;
        }
        let hi = hi.min(levels.len());
        if lo >= hi {
            break;
        }
        // As played: each stretch with its own gain (the ride).
        let energy = (lo..hi)
            .map(|i| levels.energy(i) * 10f64.powf(f64::from(p.leveled.at(i) - p.leveled.gain) / 10.0))
            .sum::<f64>()
            / (hi - lo) as f64;
        let col_x = b.left() + px(x);
        // What the ride changed here, in the ride's purple: raised (from
        // where it would be up to where it is) or lowered (the part taken,
        // fainter).
        if p.leveled.curve.is_some() && energy > 0.0 {
            let raw = (lo..hi).map(|i| levels.energy(i)).sum::<f64>() / (hi - lo) as f64;
            if raw > 0.0 {
                let y_raw = y_of((-0.691 + 10.0 * raw.log10()) as f32 + p.leveled.gain);
                let y_now = y_of((-0.691 + 10.0 * energy.log10()) as f32 + p.leveled.gain);
                let (top, bottom, alpha) = if y_now < y_raw { (y_now, y_raw, 1.0) } else { (y_raw, y_now, 0.45) };
                if bottom - top >= 0.5 {
                    let mut c = ride;
                    c.a = alpha;
                    ride_marks.push((col_x, top, bottom - top, c));
                }
            }
        }
        if energy > 0.0 {
            let lufs = (-0.691 + 10.0 * energy.log10()) as f32 + p.leveled.gain;
            let y = y_of(lufs);
            if y < loud_h {
                let top = y.max(target_y);
                window.paint_quad(fill(
                    Bounds::new(point(col_x, b.top() + px(top)), size(px(1.0), px(loud_h - top))),
                    grey,
                ));
                if y < target_y {
                    window.paint_quad(fill(
                        Bounds::new(point(col_x, b.top() + px(y)), size(px(1.0), px(target_y - y))),
                        light,
                    ));
                }
            }
        }
        if p.leveled.limits {
            let a = a.min(levels.len() - 1);
            let b_end = ((f64::from(x + 1.0) * per_px).ceil() as usize).clamp(a + 1, levels.len());
            let pressed = (a..b_end).map(|i| levels.pressed(i, p.leveled.at(i))).fold(0f32, f32::max);
            if pressed > 0.05 {
                let h = (pressed / PRESS_RANGE).clamp(0.0, 1.0) * press_h;
                let color = if pressed > 6.0 { t.danger } else { amber };
                window.paint_quad(fill(
                    Bounds::new(point(col_x, b.top() + px(press_top)), size(px(1.0), px(h.max(1.0)))),
                    color,
                ));
            }
        }
        x += 1.0;
    }
    for (col_x, top, h, c) in ride_marks {
        window.paint_quad(fill(Bounds::new(point(col_x, b.top() + px(top)), size(px(1.0), px(h))), c));
    }
    // The target, a faint line across.
    let line = gpui::hsla(t.accent.h, t.accent.s, t.accent.l, 0.55);
    window.paint_quad(fill(
        Bounds::new(point(b.left() + px(from), b.top() + px(target_y)), size(px((to - from).max(0.0)), px(1.0))),
        line,
    ));
}
