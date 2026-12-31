//! While only sound plays: the music visualizer's frames
//! (`engine::visualizer`), made here each frame from what is heard and
//! shown by `picture::Picture`, over the cover art, blurred, when there is
//! one.

use super::player::PlayerView;
use crate::engine::visualizer::{self, Analyser, Ribbon, Ring, Spectrogram, Vectorscope};
use crate::settings::MusicVisualizerStyle;
use gpui::{Context, RenderImage, Window};
use std::sync::Arc;
use std::time::Instant;

/// Bands of the spectrum.
const BANDS: usize = 56;
/// The frames' largest size (the GPU stretches them to the screen).
const MAX_W: f32 = 1280.;
const MAX_H: f32 = 400.;
/// The ring's largest side.
const MAX_RING: f32 = 720.;

/// The visualizer's state while it shows.
pub(super) struct Music {
    analyser: Analyser,
    ring: RingWorker,
    last: Instant,
    bars: Option<Arc<RenderImage>>,
    spectrogram: Spectrogram,
}

/// What `Picture` draws for it: the spectrum, and the cover blurred behind.
#[derive(Clone)]
pub struct MusicPaint {
    pub bars: Arc<RenderImage>,
    /// `bars` is the ring (square, the cover in its middle), not bars.
    pub ring: bool,
    /// `bars` is square and goes beside the cover (the vectorscope).
    pub beside: bool,
    pub backdrop: Option<Arc<RenderImage>>,
}

impl PlayerView {
    /// Whether the music visualizer shows: something plays with sound and
    /// no pictures of its own (cover art aside), not in a sequence.
    fn music_wanted(&self) -> bool {
        self.settings.music_visualizer
            && self.sequence.is_none()
            && self.player.is_active()
            && self.player.with_state(|s| s.media.as_ref().is_some_and(|m| !m.has_video() && m.duration > 0.))
    }

    /// The visualizer's frame for this render (`None`: it doesn't show),
    /// asking for the next frame while it moves.
    pub(super) fn music_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<MusicPaint> {
        if !self.music_wanted() {
            if let Some(music) = self.music.take() {
                // The level meter may still be listening.
                self.player.listen(self.level_meter.read(cx).active);
                if let Some(image) = music.bars {
                    self.retired.push_back((image.id, super::player::RETIRE_AFTER));
                }
            }
            return None;
        }
        self.player.listen(true);
        let music = self.music.get_or_insert_with(|| Music {
            analyser: Analyser::new(BANDS),
            ring: RingWorker::start(),
            last: Instant::now(),
            bars: None,
            spectrogram: Spectrogram::default(),
        });
        let dt = music.last.elapsed().as_secs_f32().min(0.1);
        music.last = Instant::now();
        let playing = !self.player.paused();
        let heard = playing.then(|| self.player.heard(visualizer::FFT_SIZE)).flatten();
        music.analyser.step(heard.as_ref().map(|(s, rate)| (s.as_slice(), *rate)), dt);
        // At the size it is shown at, within bounds.
        let area = self.video_bounds.get();
        let scale = window.scale_factor();
        let style = self.settings.music_visualizer_style;
        use MusicVisualizerStyle as S;
        // Drawn on the visualizer's thread, square: the ring and ribbon
        // (the cover in their middle) and the vectorscope (beside it).
        let square = matches!(style, S::Ring | S::Ribbon | S::Vectorscope);
        let ring = matches!(style, S::Ring | S::Ribbon);
        let beside = style == S::Vectorscope;
        // The vectorscope's samples: those heard since the frame asked last.
        let stereo = if beside && playing {
            let rate = heard.as_ref().map_or(48_000., |(_, rate)| *rate);
            let n = (rate as f32 * (music.ring.waited + dt)).clamp(64., 8192.) as usize;
            self.player.heard_stereo(n).map(|(s, _)| s).unwrap_or_default()
        } else {
            Vec::new()
        };
        let (levels, peaks) = music.analyser.levels();
        let moving = playing || levels.iter().chain(peaks).any(|l| *l > 0.);
        let mut pixels = Vec::new();
        let (w, h) = if square {
            let room = if beside { area.size.width / 2. } else { area.size.width };
            let side = (f32::from(room.min(area.size.height)) * 0.9 * scale).clamp(128., MAX_RING) as u32;
            // Drawn on a thread of its own (several ms a frame); the last
            // one done is shown, the next asked for.
            music.ring.ask(levels, stereo, side, style, dt);
            match music.ring.take() {
                Some((side, done)) => {
                    pixels = done;
                    (side, side)
                }
                None => {
                    if moving {
                        window.request_animation_frame();
                    }
                    let bars = music.bars.clone();
                    let backdrop = self.cover_backdrop();
                    return bars.map(|bars| MusicPaint { bars, ring, beside, backdrop });
                }
            }
        } else {
            let w = (f32::from(area.size.width) * 0.8 * scale).clamp(64., MAX_W) as u32;
            let h = (f32::from(area.size.height) * 0.32 * scale).clamp(32., MAX_H) as u32;
            if style == S::Spectrogram {
                // Its frames cost a pass over every pixel: a little smaller.
                let (w, h) = ((w as f32 * 0.75) as u32, (h as f32 * 0.75) as u32);
                let levels = levels.to_vec();
                music.spectrogram.draw(&levels, dt, w, h, &mut pixels);
                (w, h)
            } else {
                visualizer::draw_bars(levels, peaks, w, h, &mut pixels);
                (w, h)
            }
        };
        // Drawn as RGBA; pictures are shown from BGRA.
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let bars = image::RgbaImage::from_raw(w, h, pixels)
            .map(|img| Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(img)])))?;
        if let Some(old) = music.bars.replace(bars.clone()) {
            self.retired.push_back((old.id, super::player::RETIRE_AFTER));
        }
        // The cover, blurred as the glass is, behind everything.
        let backdrop = self.cover_backdrop();
        if moving {
            window.request_animation_frame();
        }
        Some(MusicPaint { bars, ring, beside, backdrop })
    }
}

/// The ring drawn on a thread of its own: levels go in, frames come out.
struct RingWorker {
    ask: std::sync::mpsc::Sender<RingAsk>,
    done: std::sync::mpsc::Receiver<(u32, Vec<u8>)>,
    /// A frame is being drawn (no more asked for until it is done).
    busy: bool,
    /// Seconds since the last frame asked for.
    waited: f32,
}

/// A frame asked of the visualizer's thread: levels, the stereo samples
/// since the last (vectorscope), side, style, seconds since the last.
type RingAsk = (Vec<f32>, Vec<[f32; 2]>, u32, MusicVisualizerStyle, f32);

impl RingWorker {
    fn start() -> Self {
        let (ask, asked) = std::sync::mpsc::channel::<RingAsk>();
        let (give, done) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().name("visualizer".into()).spawn(move || {
            let (mut ring, mut ribbon, mut scope) = (Ring::default(), Ribbon::default(), Vectorscope::default());
            // Ends when the visualizer is dropped (its sender with it).
            while let Ok((levels, stereo, side, style, dt)) = asked.recv() {
                let mut pixels = Vec::new();
                match style {
                    MusicVisualizerStyle::Ribbon => ribbon.draw(&levels, dt, side, &mut pixels),
                    MusicVisualizerStyle::Vectorscope => scope.draw(&stereo, dt, side, &mut pixels),
                    _ => ring.draw(&levels, side, &mut pixels),
                }
                if give.send((side, pixels)).is_err() {
                    break;
                }
            }
        });
        Self { ask, done, busy: false, waited: 0. }
    }

    /// Asks for a frame of these levels, unless one is being drawn.
    fn ask(&mut self, levels: &[f32], stereo: Vec<[f32; 2]>, side: u32, style: MusicVisualizerStyle, dt: f32) {
        // The time since the last frame asked for (frames not asked for,
        // while one was drawn, count too).
        self.waited += dt;
        if !self.busy && self.ask.send((levels.to_vec(), stereo, side, style, self.waited)).is_ok() {
            self.waited = 0.;
            self.busy = true;
        }
    }

    /// The frame drawn last, if one is done.
    fn take(&mut self) -> Option<(u32, Vec<u8>)> {
        let done = self.done.try_recv().ok()?;
        self.busy = false;
        Some(done)
    }
}
