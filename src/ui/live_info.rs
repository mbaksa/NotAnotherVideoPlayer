//! A camera's playback measured as it plays, for "Show extended info":
//! how it is decoded (the GPU's interface, or software), pictures a second
//! and the video's bitrate over the last seconds.

use std::collections::VecDeque;
use std::time::Instant;

use crate::engine::Player;

/// Samples over this many seconds.
const WINDOW: f64 = 3.0;
/// At most a sample this often.
const EVERY: f64 = 0.2;
/// A point of the graphs this often, and how many are kept (30 s).
const POINT_EVERY: f64 = 0.5;
const POINTS: usize = 60;

#[derive(Default)]
pub struct LiveMeter {
    /// The session counted (a new one counts from 0).
    session: u64,
    /// (when, pictures presented, video bytes read, speed).
    samples: VecDeque<(Instant, u64, u64, f64)>,
    /// The graphs' points: (pictures a second, bits a second), oldest
    /// first; kept over pauses, cleared with a new session.
    history: VecDeque<(f64, f64)>,
    last_point: Option<Instant>,
}

impl LiveMeter {
    /// One sample of `player` (paused: none kept, it starts again).
    pub fn sample(&mut self, player: &Player, paused: bool) {
        let Some((session, bytes)) = player.video_bytes() else { return self.samples.clear() };
        if session != self.session {
            self.session = session;
            self.history.clear();
            return self.samples.clear();
        }
        if paused {
            return self.samples.clear();
        }
        let now = Instant::now();
        if self.samples.back().is_some_and(|s| now.duration_since(s.0).as_secs_f64() < EVERY) {
            return;
        }
        let frames = player.with_state(|s| s.presented_frames);
        if self.samples.back().is_some_and(|s| frames < s.1 || bytes < s.2) {
            self.samples.clear();
        }
        self.samples.push_back((now, frames, bytes, player.speed().max(0.01)));
        while self.samples.len() > 2
            && self.samples.get(1).is_some_and(|s| now.duration_since(s.0).as_secs_f64() >= WINDOW)
        {
            self.samples.pop_front();
        }
        if self.last_point.is_none_or(|at| now.duration_since(at).as_secs_f64() >= POINT_EVERY)
            && let Some(rates) = self.rates()
        {
            self.last_point = Some(now);
            if self.history.len() == POINTS {
                self.history.pop_front();
            }
            self.history.push_back(rates);
        }
    }

    /// (pictures a second, video bits a second of the media), once a
    /// second and a half has been measured.
    fn rates(&self) -> Option<(f64, f64)> {
        let (&(t0, f0, b0, _), &(t1, f1, b1, speed)) = (self.samples.front()?, self.samples.back()?);
        let wall = t1.duration_since(t0).as_secs_f64();
        (wall >= 1.5).then(|| ((f1 - f0) as f64 / wall, (b1 - b0) as f64 * 8. / wall / speed))
    }
}

/// How `player` decodes its video now, as shown: "CUDA", "VAAPI", …, or
/// "Software"; none without video.
pub fn decoding(player: &Player) -> Option<String> {
    player.with_state(|s| s.video.as_ref().map(|v| v.hwdec.clone()))?.map_or_else(
        || Some("Software".to_owned()),
        |hw| {
            Some(match hw.as_str() {
                "cuda" => "GPU · CUDA".to_owned(),
                "vaapi" => "GPU · VAAPI".to_owned(),
                "d3d11va" => "GPU · D3D11".to_owned(),
                "videotoolbox" => "GPU · VideoToolbox".to_owned(),
                other => format!("GPU · {}", other.to_uppercase()),
            })
        },
    )
}

/// What the extended info shows of a camera's playback: a line, and the
/// graphs' points (pictures a second, bits a second; oldest first).
#[derive(Clone)]
pub struct Live {
    pub line: String,
    pub history: Vec<(f64, f64)>,
}

/// The line: decoding, then the measured rates once there are some; and
/// the graphs.
pub fn live(player: &Player, meter: Option<&LiveMeter>) -> Option<Live> {
    let mut line = decoding(player)?;
    if let Some((fps, bits)) = meter.and_then(LiveMeter::rates) {
        line.push_str(&format!(" · {fps:.1} fps · {}", bitrate(bits)));
    }
    let history = meter.map(|m| m.history.iter().copied().collect()).unwrap_or_default();
    Some(Live { line, history })
}

/// A graph two lines of text high: `values` as a line over faint columns,
/// the newest at the right (a graph fills from the right as it starts),
/// the highest at 70% of the height; a faint line at the bottom.
pub fn graph(
    name: &'static str,
    values: Vec<f64>,
    color: gpui::Hsla,
    width: f32,
    height: f32,
    small: bool,
) -> gpui::AnyElement {
    use gpui::{Bounds, IntoElement, ParentElement, Styled, fill, point, px, size};
    let columns = gpui::canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let bottom = bounds.origin.y + px(h);
            window.paint_quad(fill(
                Bounds::new(point(bounds.origin.x, bottom - px(1.)), size(px(w), px(1.))),
                gpui::hsla(0., 0., 1., 0.25),
            ));
            // The highest at 70%: the name above stays clear.
            let top = values.iter().copied().fold(0., f64::max) / 0.7;
            if top <= 0. {
                return;
            }
            // The values as a line along their tops (steps joined), over
            // faint columns.
            let column = w / POINTS as f32;
            let first = POINTS - values.len().min(POINTS);
            let line = 1.5;
            let mut before: Option<f32> = None;
            for (i, value) in values.iter().enumerate() {
                let tall = (value / top) as f32 * (h - 1. - line);
                let x = bounds.origin.x + px((first + i) as f32 * column);
                let y = h - 1. - tall;
                if tall >= 0.5 {
                    window.paint_quad(fill(
                        Bounds::new(point(x, bounds.origin.y + px(y)), size(px(column.max(1.)), px(tall))),
                        color.opacity(0.18),
                    ));
                }
                window.paint_quad(fill(
                    Bounds::new(point(x, bounds.origin.y + px(y - line)), size(px(column.max(1.)), px(line))),
                    color,
                ));
                if let Some(was) = before {
                    let (a, b) = (was.min(y), was.max(y));
                    window.paint_quad(fill(
                        Bounds::new(point(x, bounds.origin.y + px(a - line)), size(px(line), px(b - a + line))),
                        color,
                    ));
                }
                before = Some(y);
            }
        },
    )
    .size_full();
    // Its name in the top left corner, over the oldest columns.
    gpui::div()
        .relative()
        .w(px(width))
        .h(px(height))
        .flex_none()
        .child(columns)
        .child(
            gpui::div()
                .absolute()
                .top_0()
                .left_0()
                .text_size(px(if small { 7. } else { 8. }))
                .line_height(px(if small { 8. } else { 9. }))
                .text_color(gpui::hsla(0., 0., 1., 0.6))
                .child(name),
        )
        .into_any_element()
}

fn bitrate(bits: f64) -> String {
    if bits >= 1e6 { format!("{:.1} Mbit/s", bits / 1e6) } else { format!("{:.0} kbit/s", bits / 1e3) }
}
