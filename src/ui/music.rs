//! While only sound plays: the music visualizer's frames
//! (`engine::visualizer`), made here each frame from what is heard and
//! shown by `picture::Picture`, over the cover art, blurred, when there is
//! one.

use super::player::PlayerView;
use crate::engine::visualizer::{self, Analyser};
use gpui::{Context, RenderImage, Window};
use std::sync::Arc;
use std::time::Instant;

/// Bands of the spectrum.
const BANDS: usize = 56;
/// The frames' largest size (the GPU stretches them to the screen).
const MAX_W: f32 = 1280.;
const MAX_H: f32 = 400.;

/// The visualizer's state while it shows.
pub(super) struct Music {
    analyser: Analyser,
    last: Instant,
    bars: Option<Arc<RenderImage>>,
    /// The cover art blurred, and the picture it was made from.
    backdrop: Option<(Arc<RenderImage>, gpui::ImageId)>,
}

/// What `Picture` draws for it: the spectrum, and the cover blurred behind.
#[derive(Clone)]
pub struct MusicPaint {
    pub bars: Arc<RenderImage>,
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
    pub(super) fn music_frame(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> Option<MusicPaint> {
        if !self.music_wanted() {
            if let Some(music) = self.music.take() {
                self.player.listen(false);
                for image in music.bars.into_iter().chain(music.backdrop.map(|(b, _)| b)) {
                    self.retired.push_back((image.id, super::player::RETIRE_AFTER));
                }
            }
            return None;
        }
        self.player.listen(true);
        let music = self.music.get_or_insert_with(|| Music {
            analyser: Analyser::new(BANDS),
            last: Instant::now(),
            bars: None,
            backdrop: None,
        });
        let dt = music.last.elapsed().as_secs_f32().min(0.1);
        music.last = Instant::now();
        let playing = !self.player.paused();
        let heard = playing.then(|| self.player.heard(visualizer::FFT_SIZE)).flatten();
        music.analyser.step(heard.as_ref().map(|(s, rate)| (s.as_slice(), *rate)), dt);
        // At the size it is shown at, within bounds.
        let area = self.video_bounds.get();
        let scale = window.scale_factor();
        let w = (f32::from(area.size.width) * 0.8 * scale).clamp(64., MAX_W) as u32;
        let h = (f32::from(area.size.height) * 0.32 * scale).clamp(32., MAX_H) as u32;
        let (levels, peaks) = music.analyser.levels();
        let moving = playing || levels.iter().chain(peaks).any(|l| *l > 0.);
        let mut pixels = Vec::new();
        visualizer::draw_bars(levels, peaks, w, h, &mut pixels);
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
        let backdrop = match self.frame.clone() {
            Some(cover) if music.backdrop.as_ref().is_some_and(|(_, from)| *from == cover.id) => {
                music.backdrop.as_ref().map(|(b, _)| b.clone())
            }
            Some(cover) => {
                let made = cover
                    .as_bytes(0)
                    .and_then(|bytes| {
                        super::glass::blurred(bytes, self.frame_size.0, self.frame_size.1, self.frame_pad, None)
                    })
                    .and_then(|(pixels, w, h)| image::RgbaImage::from_raw(w, h, pixels))
                    .map(|img| Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(img)])));
                if let Some((old, _)) = music.backdrop.take() {
                    self.retired.push_back((old.id, super::player::RETIRE_AFTER));
                }
                music.backdrop = made.clone().map(|b| (b, cover.id));
                made
            }
            None => None,
        };
        if moving {
            window.request_animation_frame();
        }
        Some(MusicPaint { bars, backdrop })
    }
}
