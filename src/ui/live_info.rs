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

#[derive(Default)]
pub struct LiveMeter {
    /// The session counted (a new one counts from 0).
    session: u64,
    /// (when, pictures presented, video bytes read, speed).
    samples: VecDeque<(Instant, u64, u64, f64)>,
}

impl LiveMeter {
    /// One sample of `player` (paused: none kept, it starts again).
    pub fn sample(&mut self, player: &Player, paused: bool) {
        let Some((session, bytes)) = player.video_bytes() else { return self.samples.clear() };
        if paused || session != self.session {
            self.session = session;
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

/// The line: decoding, then the measured rates once there are some.
pub fn line(player: &Player, meter: Option<&LiveMeter>) -> Option<String> {
    let mut line = decoding(player)?;
    if let Some((fps, bits)) = meter.and_then(LiveMeter::rates) {
        line.push_str(&format!(" · {fps:.1} fps · {}", bitrate(bits)));
    }
    Some(line)
}

fn bitrate(bits: f64) -> String {
    if bits >= 1e6 { format!("{:.1} Mbit/s", bits / 1e6) } else { format!("{:.0} kbit/s", bits / 1e3) }
}
