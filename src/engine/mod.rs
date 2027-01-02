//! NAVP's playback engine.
//!
//! Built directly on FFmpeg's libraries (demuxing, decoding, filtering,
//! scaling, resampling) plus `cpal` for audio output. Thread layout per
//! opened file ("session"):
//!
//! ```text
//!   demux ──► video packets ──► video decode ─► filter ─► frame queue ─► presenter ─► UI
//!         ├─► audio packets ──► audio decode ─► filter ─► sample buffer ─► audio device (master clock)
//!         └─► subtitle packets ─► subtitle decode ─► event store ─► UI overlay
//! ```
//!
//! Gapless playback: near the end of a file, the item queued with
//! [`Player::set_next`] is opened as a second, *standby* session that
//! buffers but shows and plays nothing. The audio output (which outlives
//! sessions, see `audio::OutputLink`) switches to it on the sample where
//! the current file's audio runs out and promotes it to current; without
//! audio, the demuxer promotes it at end of file.

pub mod alpha;
pub mod applause;
mod audio;
pub(crate) mod audio_alignment;
pub mod av;
mod camera_metadata;
pub mod cdda;
pub mod clip_metadata;
pub mod color;
pub mod compressor;
mod decoder;
mod demux;
pub mod disc;
pub mod dynamics;
pub mod export;
mod filters;
pub mod gpu;
pub(crate) mod key_path;
pub mod limiter;
pub mod looks;
pub mod lossless;
pub mod loudness;
pub mod media_settings;
#[cfg(has_dvdnav)]
mod nav;
pub(crate) mod packet_analysis;
pub mod picture_cache;
mod present;
pub mod rolling_cache;
pub mod scope;
pub mod visualizer;
pub use present::reverse_every;
pub mod probe;
#[cfg(has_dvdnav)]
mod spu;
mod subs;
mod sync;
pub mod take;
pub mod thumbnails;
pub mod types;
mod upscale;
mod video;
pub mod waveform;

pub use types::*;

/// Whether DVDs can be played with their menus (this build has libdvdnav).
pub fn dvd_menus_available() -> bool {
    cfg!(has_dvdnav)
}

/// Whether the GPU upscalers (libplacebo: EWA Lanczos and shaders) are
/// available in this FFmpeg build.
/// Whether the screen lays creative looks over pictures on the GPU as it
/// draws them (`PresentedFrame::look`); else the presenter does, on the CPU.
static GPU_LOOKS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn set_gpu_looks(on: bool) {
    GPU_LOOKS.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn gpu_looks() -> bool {
    GPU_LOOKS.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn gpu_upscaling_available() -> bool {
    upscale::available()
}

use crossbeam_channel::{Receiver, Sender};
use parking_lot::{Condvar, Mutex};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;

/// How long audio must have run dry before video takes over the clock.
const AUDIO_DRY_HANDOVER: f64 = 0.3;

/// An `f64` stored in an `AtomicU64`.
pub struct AtomicF64(AtomicU64);
impl AtomicF64 {
    pub fn new(v: f64) -> Self {
        Self(AtomicU64::new(v.to_bits()))
    }
    pub fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Acquire))
    }
    pub fn set(&self, v: f64) {
        self.0.store(v.to_bits(), Ordering::Release)
    }
    pub fn swap(&self, v: f64) -> f64 {
        f64::from_bits(self.0.swap(v.to_bits(), Ordering::AcqRel))
    }
}

/// Player-wide controls that persist across files.
pub struct Controls {
    pub paused: AtomicBool,
    pub volume: AtomicF64,
    pub muted: AtomicBool,
    /// Sound held silent while the progress bar is dragged (no stutter of
    /// snippets from each position passed).
    pub hushed: AtomicBool,
    /// The window isn't being drawn: decode and keep time, but don't
    /// convert pictures nobody sees.
    pub video_hidden: AtomicBool,
    /// Kept in step with a timeline that runs on while it seeks (a
    /// sequence's camera): after a seek, pictures already late are never
    /// shown, not even the first (see `present.rs`).
    pub in_step: AtomicBool,
    pub speed: AtomicF64,
    /// A little faster (or slower) than `speed` for a while, so a picture
    /// kept in step with another player catches up without a seek: the
    /// clocks run at `speed() = speed × (1 + nudge)`, the UI shows `speed`.
    pub nudge: AtomicF64,
    /// Playing backward at this rate (0: not): see `present.rs`'s `Reverse`.
    pub reverse: AtomicF64,
    pub audio_delay: AtomicF64,
    pub config: Mutex<EngineConfig>,
    pub audio_fx: Mutex<(u64, AudioFx)>,
    pub video_adjust: Mutex<(u64, VideoAdjust)>,
    /// Largest useful output size in physical pixels (w << 32 | h).
    pub target_size: AtomicU64,
    /// A larger size the picture may soon be shown at (w << 32 | h; 0:
    /// none): a camera of a sequence's grid, which the focus key makes as
    /// large as the whole picture. Pictures are decoded and resized for it,
    /// and only the presenter fits them to `target_size`, so the larger
    /// picture is sharp from its first frame (no queue of small pictures
    /// blown up, no paused picture decoded again).
    pub room_size: AtomicU64,
    /// The UI has reported `target_size` (until then it is a 4K guess,
    /// which mustn't start GPU upscaling for a window that isn't open).
    pub target_known: AtomicBool,
    /// The audio output currently open, so a preloaded next item can carry
    /// on through it without a gap.
    pub(crate) output: Mutex<Weak<audio::OutputLink>>,
    /// What is heard, for the music visualizer (`scope.rs`).
    pub scope: scope::Scope,
    /// The most the limiter pressed (dB, as f32 bits) since the level meter
    /// last took it (`LevelSource::limiting`).
    pub limiting: std::sync::atomic::AtomicU32,
    /// The ride's gain in what is heard now (dB, as f32 bits; `dynamics`).
    pub ride: std::sync::atomic::AtomicU32,
}

impl Controls {
    pub fn target_size(&self) -> (u32, u32) {
        let v = self.target_size.load(Ordering::Relaxed);
        ((v >> 32) as u32, v as u32)
    }

    /// The size pictures are decoded and resized for: the target, or the
    /// room it may grow to (`room_size`), whichever is larger.
    pub fn decode_size(&self) -> (u32, u32) {
        let (w, h) = self.target_size();
        let room = self.room_size.load(Ordering::Relaxed);
        let (rw, rh) = ((room >> 32) as u32, room as u32);
        (w.max(rw), h.max(rh))
    }
    /// The rate the clocks run at: the speed chosen, nudged.
    pub fn speed(&self) -> f64 {
        self.speed.get() * (1.0 + self.nudge.get())
    }
}

impl Shared {
    pub fn wake(&self) {
        let wake = self.wake.lock().clone();
        wake();
    }
}

/// State visible to the UI.
pub struct Shared {
    pub state: Mutex<PlaybackState>,
    pub frame_slot: Mutex<Option<PresentedFrame>>,
    /// Wakes the UI. Two players can trade theirs (`Player::swap_wake`).
    wake: Mutex<Arc<dyn Fn() + Send + Sync>>,
    pub events: Sender<PlayerEvent>,
    pub current_session: AtomicU64,
    next_id: AtomicU64,
    /// The item to play after the current one, for gapless transitions.
    next: Mutex<NextSlot>,
}

/// What follows the current session.
#[derive(Default)]
struct NextSlot {
    /// What the UI wants played next.
    want: Option<(MediaSource, LoadOptions)>,
    /// Its preloaded session, started once the current one nears its end.
    session: Option<Session>,
}

/// State changes and events a preloaded session collects until it takes over.
pub struct Standby {
    state: PlaybackState,
    events: Vec<PlayerEvent>,
}

#[derive(Clone, Copy, Debug)]
pub struct SeekRequest {
    pub target: f64,
    pub relative: bool,
    pub precise: bool,
    /// Direction of a relative seek: -1 backward, 1 forward, 0 absolute.
    /// Preserved when the request is converted to an absolute target.
    pub direction: i8,
    /// Playback position before the relative jump (seconds from media start).
    /// Used only for non-precise, directional seeks.
    pub origin: f64,
    /// Decode from this far before the displayed position and select its predecessor.
    pub(super) backstep: Option<Backstep>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Backstep {
    boundary: f64,
    rewind: f64,
    generation: u64,
}

#[derive(Clone, Copy)]
pub(super) struct BackstepTarget {
    pub serial: i32,
    pub boundary: f64,
    pub rewind: f64,
    pub at_start: bool,
    pub generation: u64,
}

/// Reads the output's levels from another thread or view (see
/// [`Player::level_source`]).
#[derive(Clone)]
pub struct LevelSource(Arc<Controls>);

impl LevelSource {
    /// The left and right peaks (0..1+) of the last `seconds` heard.
    pub fn peaks(&self, seconds: f64) -> Option<[f32; 2]> {
        self.0.scope.peaks(seconds, sync::now())
    }

    /// The most the limiter pressed (dB) since this was last asked.
    pub fn limiting(&self) -> f32 {
        f32::from_bits(self.0.limiting.swap(0, Ordering::AcqRel))
    }

    /// How far the ride raises (+) or lowers (−) what is heard now (dB).
    pub fn ride(&self) -> f32 {
        f32::from_bits(self.0.ride.load(Ordering::Relaxed))
    }
}

/// Where an exact seek goes (stream time), and the serial it gave each queue.
/// They differ once a track was switched, which flushes only that one's queue.
/// (From MavPlayer: with one serial for both, the higher, the other queue's
/// frames were never dropped, and the seek after an audio track switch landed
/// before its target.)
#[derive(Clone, Copy, Debug)]
pub struct SeekTarget {
    pub pts: f64,
    pub video: i32,
    pub audio: i32,
}

/// A screenshot for the video thread: where, what, and what is drawn over it.
pub type ScreenshotRequest = (PathBuf, ScreenshotKind, Option<Arc<ShotOverlay>>);

/// Everything shared by the threads of one opened file.
pub struct SessionCtx {
    pub id: u64,
    pub abort: AtomicBool,
    pub controls: Arc<Controls>,
    pub shared: Arc<Shared>,
    pub vq: Arc<sync::PacketQueue>,
    pub aq: Arc<sync::PacketQueue>,
    pub sq: Arc<sync::PacketQueue>,
    pub frames: sync::FrameQueue,
    pub abuf: audio::AudioBuffer,
    pub aclk: sync::Clock,
    pub vclk: sync::Clock,
    pub audio_active: AtomicBool,
    /// When the audio output last ran out of samples with none queued
    /// (`sync::now()` time; NaN while audio flows). See `audio_is_master`.
    pub audio_dry_since: AtomicF64,
    /// Non-zero while an audio track's output device is still being opened.
    /// Holds the token of the component doing it, so a stale one can't clear
    /// a newer one's flag. Video shows its first frame but waits meanwhile.
    pub audio_pending: AtomicU64,
    pub audio_tokens: AtomicU64,
    pub video_active: AtomicBool,
    /// Bytes of video packets the demuxer has queued (live bitrate).
    pub video_bytes: AtomicU64,
    /// The video track is cover art: one picture, decoded once.
    pub cover_art: AtomicBool,
    /// Asks the demuxer to decode the cover art again (for a new window size
    /// or new settings; see [`SessionCtx::redo_cover`]).
    pub cover_redo: AtomicBool,
    pub audio_finished: AtomicI32,
    pub video_finished: AtomicI32,
    pub eof: AtomicBool,
    pub seek_req: Mutex<Option<SeekRequest>>,
    pub(super) seek_generation: AtomicU64,
    pub demux_cv: Condvar,
    pub demux_lock: Mutex<()>,
    /// Exact-seek target: decoders drop frames before it.
    pub seek_target: Mutex<Option<SeekTarget>>,
    /// `LoadOptions::end_at`, or NaN.
    pub end_at: AtomicF64,
    /// The one channel of the audio stream heard (`LoadOptions::audio_channel`), or -1: all.
    pub solo_channel: AtomicI32,
    /// The audio stream played (its index in the file), or -1.
    pub audio_stream: AtomicI32,
    /// The file's own gain (loudness normalization or set by hand), linear;
    /// the output ramps to it.
    pub level_gain: AtomicF64,
    /// The output's limiter presses peaks over −1 dBFS (the file's loudness
    /// is adjusted: normalized or a gain set by hand).
    pub level_limit: AtomicBool,
    /// How fast `level_gain` glides to a new value (dB a second), and the
    /// curve riding the file (`dynamics::Riding`, applied as it is decoded).
    pub level_glide: AtomicF64,
    pub level_ride: Mutex<dynamics::Riding>,
    pub level_compressor: Mutex<Option<compressor::Settings>>,
    /// `LoadOptions::shape`, or NaN.
    pub shape: AtomicF64,
    /// The file's camera metadata (log curve, gamut), once the demuxer has read it.
    pub camera: Mutex<Option<CameraMetadata>>,
    /// The color transform the video decoder applies now (`color`).
    pub color: Mutex<Option<color::Resolved>>,
    /// The creative look the presenter lays over each picture, and a count
    /// of its changes (a picture made with another is made again).
    pub look: Mutex<Option<Arc<color::LookTable>>>,
    pub look_gen: AtomicU64,
    /// The transform alone, as the "LUT" badge tells it (`color` adds the look).
    pub transform_shown: Mutex<Option<color::Resolved>>,
    /// Whether the pictures the transform was chosen for are full range.
    pub transform_full_range: AtomicBool,
    /// Pictures of this serial (made with a transform since changed) are
    /// shown through this table instead of `look`: the new transform over
    /// the old one undone, about, with the look after it, until the
    /// pictures made with the new one come (`Player::preview_transform`).
    pub look_preview: Mutex<Option<(i32, Arc<color::LookTable>)>>,
    /// The UI lays a look over the pictures by hand (`Player::set_look`
    /// with `held`, e.g. while its intensity is dragged): the decoder
    /// leaves `look` alone.
    pub look_held: AtomicBool,
    /// The file played (for its own settings, `media_settings`).
    pub file: Option<std::path::PathBuf>,
    pub(super) backstep_target: Mutex<Option<BackstepTarget>>,
    pub seek_display: AtomicF64,
    /// When the pending seek was asked for (`sync::now`): playback goes on
    /// in the meantime, so the clock starts that much past the target.
    pub seek_requested_at: AtomicF64,
    /// When the session was opened, or last un-paused (`sync::now`). A
    /// player kept in step (`Controls::in_step`) counts the time to its
    /// first seek's target from then: a file that takes half a second to
    /// open starts half a second in, like the timeline it follows.
    pub running_since: AtomicF64,
    pub seeking: AtomicBool,
    /// The video decoder decodes keyframes only: a player kept in step that
    /// can't catch up after a seek joins at the next keyframe ahead of the
    /// clock (see `present.rs`).
    pub skip_to_key: AtomicBool,
    pub step: AtomicBool,
    pub show_one: AtomicBool,
    pub stepped: AtomicBool,
    /// The picture backward play shows (stream time), NaN otherwise.
    pub reverse_shown: AtomicF64,
    pub start_time: AtomicF64,
    pub duration: AtomicF64,
    pub switch_req: Mutex<Vec<(TrackKind, Option<TrackId>)>>,
    pub subs: subs::SubStore,
    pub last_frame: Mutex<Option<present::LastFrame>>,
    /// Screenshots for the video thread to take from the next picture it
    /// decodes (see `Player::screenshot`).
    pub screenshot_req: Mutex<Vec<ScreenshotRequest>>,
    pub sub_canvas: AtomicU64,
    /// The backdrop the screen lays this session's transparent pictures
    /// over (set by the video thread; see `alpha`). A picture reaching the
    /// presenter with alpha is drawn over it by the UI, on the GPU.
    pub backdrop: Mutex<Option<types::Backdrop>>,
    /// `Some` while this session is preloaded as the next item: it opens,
    /// decodes and buffers, but shows and plays nothing, and its state and
    /// events reach the UI only when it takes over ([`SessionCtx::promote`]).
    standby: Mutex<Option<Standby>>,
    standby_flag: AtomicBool,
    /// The session this one was preloaded to follow (0 if none).
    pub follows: u64,
    /// A DVD played with its menus: the disc's navigator.
    #[cfg(has_dvdnav)]
    pub nav: Mutex<Option<Arc<nav::Nav>>>,
    /// Draws DVD subpictures (menu buttons) instead of FFmpeg's decoder.
    #[cfg(has_dvdnav)]
    pub spu_overlay: Mutex<Option<Arc<spu::Overlay>>>,
}

impl SessionCtx {
    /// Sets the target of the exact seek that just flushed the queues.
    pub fn set_seek_target(&self, pts: Option<f64>) {
        *self.seek_target.lock() = pts.map(|pts| SeekTarget { pts, video: self.vq.serial(), audio: self.aq.serial() });
    }

    /// Lets go of what an ended session holds (its demuxer has exited and
    /// stopped the decoders). Something may keep the context itself alive
    /// past that, such as an audio device open that never returns: it
    /// shouldn't keep queued packets, pictures (a CUDA frame keeps the GPU
    /// device open) or the disc's navigator with it.
    fn release(&self) {
        self.vq.flush();
        self.aq.flush();
        self.sq.flush();
        self.frames.clear();
        *self.last_frame.lock() = None;
        self.subs.clear_embedded();
        #[cfg(has_dvdnav)]
        {
            *self.nav.lock() = None;
            *self.spu_overlay.lock() = None;
        }
    }

    pub fn alive(&self) -> bool {
        !self.abort.load(Ordering::Acquire)
    }

    pub fn is_current(&self) -> bool {
        self.shared.current_session.load(Ordering::Acquire) == self.id
    }

    pub fn emit(&self, ev: PlayerEvent) {
        if !self.alive() {
            return;
        }
        if let Some(sb) = self.standby.lock().as_mut() {
            sb.events.push(ev);
            return;
        }
        if self.is_current() {
            let _ = self.shared.events.send(ev);
            self.shared.wake();
        }
    }

    pub fn update_state(&self, f: impl FnOnce(&mut PlaybackState)) {
        if let Some(sb) = self.standby.lock().as_mut() {
            f(&mut sb.state);
            return;
        }
        if self.is_current() {
            f(&mut self.shared.state.lock());
        }
    }

    /// True while preloaded and waiting to take over.
    pub fn is_standby(&self) -> bool {
        self.standby_flag.load(Ordering::Acquire)
    }

    /// Makes this preloaded session the one playing: publishes the state and
    /// events it collected and tells the UI it advanced. Returns false if it
    /// already took over or was shut down.
    /// Ends a preloaded session unless it already took over. Returns whether
    /// it was still waiting; if so it never will. (From MavPlayer.)
    fn cancel_standby(&self) -> bool {
        let sb = self.standby.lock();
        let waiting = sb.is_some();
        if waiting {
            self.abort.store(true, Ordering::Release);
        }
        waiting
    }

    pub fn promote(&self) -> bool {
        let mut sb = self.standby.lock();
        if !self.alive() {
            return false;
        }
        let Some(s) = sb.take() else { return false };
        self.standby_flag.store(false, Ordering::Release);
        let source = s.state.source.clone();
        {
            let mut st = self.shared.state.lock();
            *st = s.state;
            self.shared.current_session.store(self.id, Ordering::Release);
        }
        if let Some(src) = source {
            let _ = self.shared.events.send(PlayerEvent::Advanced(src));
        }
        for ev in s.events {
            let _ = self.shared.events.send(ev);
        }
        drop(sb);
        log::debug!("session {} took over from {}", self.id, self.follows);
        self.shared.wake();
        self.wake_demuxer();
        true
    }

    pub fn wake(&self) {
        if self.is_current() {
            self.shared.wake();
        }
    }

    pub fn wake_demuxer(&self) {
        let _g = self.demux_lock.lock();
        self.demux_cv.notify_all();
    }

    /// Wakes every thread that waits because playback is paused or its queue
    /// is full: something it goes by changed. (From MavPlayer.)
    pub fn wake_threads(&self) {
        self.frames.kick();
        self.wake_demuxer();
    }

    /// Cover art is decoded and filtered once, for the window size and
    /// settings of the moment. Decodes it again for the current ones, so a
    /// larger window gets it enlarged (by the upscaler chosen) from the
    /// original rather than the old picture stretched. False when the video
    /// isn't cover art.
    pub fn redo_cover(&self) -> bool {
        if !self.cover_art.load(Ordering::Acquire) {
            return false;
        }
        self.cover_redo.store(true, Ordering::Release);
        self.wake_demuxer();
        true
    }

    pub fn paused(&self) -> bool {
        self.controls.paused.load(Ordering::Acquire)
    }

    /// The clock everything is synchronised to: the audio device when audio
    /// is playing, otherwise the video clock.
    /// Where playback ends in stream time (`LoadOptions::end_at`), if it ends early.
    pub fn end_time(&self) -> Option<f64> {
        let end = self.end_at.get();
        end.is_finite().then(|| end + self.start_time.get())
    }

    pub fn master_clock(&self) -> f64 {
        if self.audio_is_master() { self.aclk.get(self.aq.serial()) } else { self.vclk.get(self.vq.serial()) }
    }

    /// True while playback is held until the audio device is ready.
    pub fn audio_pending(&self) -> bool {
        self.audio_pending.load(Ordering::Acquire) != 0
    }

    /// Clears `audio_pending` if `token`'s audio component still holds it.
    pub fn release_audio_pending(&self, token: u64) {
        let _ = self.audio_pending.compare_exchange(token, 0, Ordering::AcqRel, Ordering::Relaxed);
    }

    /// Audio drives the clock, unless it has run dry while video goes on:
    /// a DVD menu whose music is shorter than its animation, or a file whose
    /// audio track ends first. The audio clock stands still then, and the
    /// pictures (and menu buttons) after it would wait for it.
    pub fn audio_is_master(&self) -> bool {
        if !self.audio_active.load(Ordering::Acquire) {
            return false;
        }
        // Kept in step with a sequence whose sound another player plays:
        // its pictures follow their own clock, which starts at the target
        // when the seek was asked for, as a silent camera's does. Its muted
        // sound starts only once the file is open, and pictures following
        // it would be that late (a software-decoded 4K file: half a second).
        if self.controls.hushed.load(Ordering::Relaxed)
            && self.controls.in_step.load(Ordering::Relaxed)
            && self.video_active.load(Ordering::Acquire)
        {
            return false;
        }
        let dry = self.audio_dry_since.get();
        !(dry.is_finite() && sync::now() - dry > AUDIO_DRY_HANDOVER && self.video_active.load(Ordering::Acquire))
    }

    /// Playback position in seconds from the start of the media.
    pub fn position(&self) -> f64 {
        // Backward play: the picture shown, not its seeks back.
        let shown = self.reverse_shown.get();
        if shown.is_finite() && self.controls.reverse.get() > 0.0 {
            return (shown - self.start_time.get()).max(0.0);
        }
        if self.seeking.load(Ordering::Acquire) {
            return self.seek_display.get();
        }
        let start = self.start_time.get();
        let stepping =
            self.paused() && self.stepped.load(Ordering::Acquire) && self.video_active.load(Ordering::Acquire);
        let m = if stepping { self.vclk.get(self.vq.serial()) } else { self.master_clock() };
        if m.is_finite() {
            let d = self.duration.get();
            let p = (m - start).max(0.0);
            if d > 0.0 && !stepping { p.min(d) } else { p }
        } else {
            self.seek_display.get()
        }
    }

    pub fn request_seek(&self, req: SeekRequest) {
        self.queue_seek(req, None);
    }

    /// Backward play is over: the decoder goes to the picture it showed
    /// (paused there), so playing on starts from it.
    pub(super) fn end_reverse(&self) {
        let shown = self.reverse_shown.swap(f64::NAN);
        if shown.is_finite() {
            self.request_seek(SeekRequest {
                target: (shown - self.start_time.get()).max(0.0),
                relative: false,
                precise: true,
                direction: 0,
                origin: 0.0,
                backstep: None,
            });
        }
        // The seek takes the picture there: realigning again on playing
        // would go back to the one shown before backward play.
        self.stepped.store(false, Ordering::Release);
    }

    pub(super) fn retry_backstep(&self, target: BackstepTarget) -> bool {
        let relative = (target.boundary - self.start_time.get()).max(0.0);
        self.queue_seek(
            SeekRequest {
                target: relative,
                relative: false,
                precise: true,
                direction: 0,
                origin: 0.0,
                backstep: Some(Backstep {
                    boundary: target.boundary,
                    rewind: (target.rewind * 4.0).min(relative),
                    generation: 0,
                }),
            },
            Some(target),
        )
    }

    fn queue_seek(&self, req: SeekRequest, retry: Option<BackstepTarget>) -> bool {
        let mut pending = self.seek_req.lock();
        if retry.is_some_and(|target| {
            pending.is_some()
                || target.serial != self.vq.serial()
                || !self.paused()
                || target.generation != self.seek_generation.load(Ordering::Acquire)
        }) {
            return false;
        }
        let base = if self.seeking.load(Ordering::Acquire) { self.seek_display.get() } else { self.position() };
        let mut target = if req.relative { (base + req.target).max(0.0) } else { req.target.max(0.0) };
        // Jumps past the end would add up otherwise, and the first one back
        // wouldn't leave it. (From MavPlayer.)
        let duration = self.duration.get();
        if duration > 0.0 {
            target = target.min(duration);
        }
        self.seek_display.set(target);
        self.seek_requested_at.set(sync::now());
        // Preserve both the direction and the starting position when
        // converting a relative seek into a coalesced absolute request.
        let generation = self.seek_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let abs = SeekRequest {
            target,
            relative: false,
            precise: req.precise,
            direction: req.direction,
            origin: if req.relative { base } else { target },
            backstep: req.backstep.map(|step| Backstep { generation, ..step }),
        };
        *pending = Some(abs);
        self.seeking.store(true, Ordering::Release);
        drop(pending);
        self.wake_demuxer();
        true
    }
}

#[derive(Default, Clone)]
pub struct LoadOptions {
    pub start_at: Option<f64>,
    /// A DVD played with its menus starts in this title (at `start_at`)
    /// instead of at its first-play program: a reload keeps its place.
    #[cfg_attr(not(has_dvdnav), allow(dead_code))]
    pub dvd_title: Option<u32>,
    pub external_subs: Vec<PathBuf>,
    pub start_paused: bool,
    /// Plays without sound (no audio track, no device) or without
    /// pictures (no video decoder): players that only show a picture, or
    /// only play the sound, of something another player shows too.
    pub no_audio: bool,
    pub no_video: bool,
    /// Ends here (seconds, as `start_at`) as at the end of the file: a
    /// subclip's Out point. Nothing from there on plays.
    pub end_at: Option<f64>,
    /// The picture's shape (width / height) to show it in instead of its
    /// own: a surveillance camera's smaller stream is squeezed from the main
    /// stream's (Reolink: 896×512 of 3840×2160) and says nothing of it.
    pub shape: Option<f64>,
    /// One channel of the file's sound alone (heard in every speaker): its
    /// stream is the one played, and only that channel of it.
    pub audio_channel: Option<crate::sequence::AudioChannel>,
}

struct Session {
    ctx: Arc<SessionCtx>,
    demux: Option<JoinHandle<()>>,
}

impl Session {
    fn shutdown(mut self) {
        let ctx = self.ctx.clone();
        ctx.abort.store(true, Ordering::Release);
        ctx.vq.abort();
        ctx.aq.abort();
        ctx.sq.abort();
        ctx.frames.abort();
        ctx.abuf.abort();
        ctx.wake_demuxer();
        // Join in the background so switching files never blocks the UI.
        if let Some(h) = self.demux.take() {
            std::thread::Builder::new()
                .name("session-reaper".into())
                .spawn(move || {
                    let _ = h.join();
                    ctx.release();
                })
                .ok();
        }
    }
}

/// The handle the UI uses to control playback.
pub struct Player {
    controls: Arc<Controls>,
    shared: Arc<Shared>,
    session: Option<Session>,
    events_rx: Receiver<PlayerEvent>,
}

/// How long before the end of the current item the next one is preloaded.
const PRELOAD_SECS: f64 = 10.0;

fn new_session(controls: &Arc<Controls>, shared: &Arc<Shared>, source: &MediaSource, follows: u64) -> Arc<SessionCtx> {
    let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
    let standby = (follows != 0).then(|| Standby {
        state: PlaybackState { status: Status::Loading, source: Some(source.clone()), ..Default::default() },
        events: Vec::new(),
    });
    let ctx = SessionCtx {
        id,
        abort: AtomicBool::new(false),
        controls: controls.clone(),
        shared: shared.clone(),
        vq: Arc::new(sync::PacketQueue::new()),
        aq: Arc::new(sync::PacketQueue::new()),
        sq: Arc::new(sync::PacketQueue::new()),
        frames: sync::FrameQueue::new(4),
        abuf: audio::AudioBuffer::new(),
        aclk: sync::Clock::new(),
        vclk: sync::Clock::new(),
        audio_active: AtomicBool::new(false),
        audio_dry_since: AtomicF64::new(f64::NAN),
        audio_pending: AtomicU64::new(0),
        audio_tokens: AtomicU64::new(0),
        video_active: AtomicBool::new(false),
        video_bytes: AtomicU64::new(0),
        cover_art: AtomicBool::new(false),
        cover_redo: AtomicBool::new(false),
        audio_finished: AtomicI32::new(-1),
        video_finished: AtomicI32::new(-1),
        eof: AtomicBool::new(false),
        seek_req: Mutex::new(None),
        seek_generation: AtomicU64::new(0),
        demux_cv: Condvar::new(),
        demux_lock: Mutex::new(()),
        seek_target: Mutex::new(None),
        end_at: AtomicF64::new(f64::NAN),
        solo_channel: AtomicI32::new(-1),
        audio_stream: AtomicI32::new(-1),
        level_gain: AtomicF64::new(1.0),
        level_limit: AtomicBool::new(false),
        level_glide: AtomicF64::new(12.0),
        level_ride: Mutex::new(Default::default()),
        level_compressor: Mutex::new(None),
        shape: AtomicF64::new(f64::NAN),
        camera: Mutex::new(None),
        color: Mutex::new(None),
        look: Mutex::new(None),
        look_gen: AtomicU64::new(0),
        transform_shown: Mutex::new(None),
        transform_full_range: AtomicBool::new(false),
        look_preview: Mutex::new(None),
        look_held: AtomicBool::new(false),
        file: match source {
            MediaSource::File(p) => Some(p.clone()),
            _ => None,
        },
        backstep_target: Mutex::new(None),
        seek_display: AtomicF64::new(0.0),
        seek_requested_at: AtomicF64::new(0.0),
        running_since: AtomicF64::new(sync::now()),
        seeking: AtomicBool::new(false),
        skip_to_key: AtomicBool::new(false),
        step: AtomicBool::new(false),
        show_one: AtomicBool::new(false),
        stepped: AtomicBool::new(false),
        reverse_shown: AtomicF64::new(f64::NAN),
        start_time: AtomicF64::new(0.0),
        duration: AtomicF64::new(0.0),
        switch_req: Mutex::new(Vec::new()),
        subs: subs::SubStore::new(),
        last_frame: Mutex::new(None),
        screenshot_req: Mutex::new(Vec::new()),
        sub_canvas: AtomicU64::new(0),
        backdrop: Mutex::new(None),
        standby_flag: AtomicBool::new(standby.is_some()),
        standby: Mutex::new(standby),
        follows,
        #[cfg(has_dvdnav)]
        nav: Mutex::new(None),
        #[cfg(has_dvdnav)]
        spu_overlay: Mutex::new(None),
    };
    let speed = controls.speed();
    ctx.aclk.set_speed(speed);
    ctx.vclk.set_speed(speed);
    let paused = controls.paused.load(Ordering::Acquire);
    ctx.aclk.set_paused(paused);
    ctx.vclk.set_paused(paused);
    Arc::new(ctx)
}

fn start_session(ctx: Arc<SessionCtx>, source: MediaSource, opts: LoadOptions) -> Session {
    ctx.seek_display.set(opts.start_at.unwrap_or(0.0));
    ctx.end_at.set(opts.end_at.unwrap_or(f64::NAN));
    ctx.solo_channel.store(opts.audio_channel.map_or(-1, |c| c.channel as i32), Ordering::Relaxed);
    ctx.shape.set(opts.shape.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(f64::NAN));
    let c = ctx.clone();
    let demux = std::thread::Builder::new()
        .name("demux".into())
        .spawn(move || demux::run(c, source, opts))
        .expect("spawn demux thread");
    Session { ctx, demux: Some(demux) }
}

/// Called by the current session's demuxer once it has read everything:
/// preloads the queued next item when the end is near.
fn preload_next(ctx: &SessionCtx) {
    if !ctx.is_current() {
        return;
    }
    let d = ctx.duration.get();
    if d > 0.0 && d - ctx.position() > PRELOAD_SECS {
        return;
    }
    let mut slot = ctx.shared.next.lock();
    if slot.session.is_some() {
        return;
    }
    let Some((source, opts)) = slot.want.clone() else { return };
    log::debug!("preloading the next item: {}", source.display_name());
    let next = new_session(&ctx.controls, &ctx.shared, &source, ctx.id);
    slot.session = Some(start_session(next, source, opts));
}

/// Called when `ctx` has finished playing: hands over to its preloaded
/// successor, if there is one. (With audio the output usually does this
/// already, sample-accurately, a moment earlier.)
fn advance(ctx: &SessionCtx) -> bool {
    let slot = ctx.shared.next.lock();
    match &slot.session {
        Some(s) if s.ctx.follows == ctx.id => s.ctx.promote(),
        _ => false,
    }
}

impl Player {
    pub fn new(config: EngineConfig, wake: impl Fn() + Send + Sync + 'static) -> Self {
        decoder::set_hw_choice(config.hw_api, config.hw_gpu.clone());
        color::set_defaults(&config.color_transform, &config.creative_style, config.log_exposure, &config.lut_dir);
        let (tx, rx) = crossbeam_channel::unbounded();
        Player {
            controls: Arc::new(Controls {
                paused: AtomicBool::new(false),
                volume: AtomicF64::new(1.0),
                muted: AtomicBool::new(false),
                hushed: AtomicBool::new(false),
                video_hidden: AtomicBool::new(false),
                in_step: AtomicBool::new(false),
                speed: AtomicF64::new(1.0),
                nudge: AtomicF64::new(0.0),
                reverse: AtomicF64::new(0.0),
                audio_delay: AtomicF64::new(0.0),
                config: Mutex::new(config),
                audio_fx: Mutex::new((0, AudioFx::default())),
                video_adjust: Mutex::new((0, VideoAdjust::default())),
                target_size: AtomicU64::new((3840u64 << 32) | 2160),
                room_size: AtomicU64::new(0),
                scope: Default::default(),
                limiting: std::sync::atomic::AtomicU32::new(0),
                ride: std::sync::atomic::AtomicU32::new(0),
                target_known: AtomicBool::new(false),
                output: Mutex::new(Weak::new()),
            }),
            shared: Arc::new(Shared {
                state: Mutex::new(PlaybackState::default()),
                frame_slot: Mutex::new(None),
                wake: Mutex::new(Arc::new(wake)),
                events: tx,
                current_session: AtomicU64::new(0),
                next_id: AtomicU64::new(1),
                next: Mutex::new(NextSlot::default()),
            }),
            session: None,
            events_rx: rx,
        }
    }

    /// Starts playing `source`, replacing whatever was playing.
    pub fn load(&mut self, source: MediaSource, opts: LoadOptions) {
        self.stop_session();
        self.controls.reverse.set(0.0);
        self.controls.paused.store(opts.start_paused, Ordering::Release);
        let ctx = new_session(&self.controls, &self.shared, &source, 0);
        self.shared.current_session.store(ctx.id, Ordering::Release);
        {
            let mut st = self.shared.state.lock();
            *st = PlaybackState { status: Status::Loading, source: Some(source.clone()), ..Default::default() };
        }
        *self.shared.frame_slot.lock() = None;
        self.session = Some(start_session(ctx, source, opts));
        self.shared.wake();
    }

    /// Queues what to play when the current item ends (`None`: nothing).
    /// It is preloaded shortly before the end and takes over without a gap;
    /// [`PlayerEvent::Advanced`] reports the switch.
    pub fn set_next(&mut self, next: Option<(MediaSource, LoadOptions)>) {
        self.adopt();
        let mut slot = self.shared.next.lock();
        let same = match (&slot.want, &next) {
            (Some((a, ao)), Some((b, bo))) => a == b && ao.start_at == bo.start_at && ao.end_at == bo.end_at,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        // It may take over at any moment, even after `adopt` looked. Then it
        // is what plays now: leave it for the next `adopt`.
        if let Some(s) = slot.session.take_if(|s| s.ctx.cancel_standby()) {
            s.shutdown();
        }
        if slot.session.is_none() {
            slot.want = next;
        }
    }

    /// What [`Player::set_next`] last queued (cleared by a load and by the switch).
    pub fn queued_next(&self) -> Option<MediaSource> {
        self.shared.next.lock().want.as_ref().map(|(s, _)| s.clone())
    }

    /// Takes ownership of the preloaded session once it has taken over.
    fn adopt(&mut self) {
        let cur = self.shared.current_session.load(Ordering::Acquire);
        if self.session.as_ref().is_none_or(|s| s.ctx.id == cur) {
            return;
        }
        let mut slot = self.shared.next.lock();
        if slot.session.as_ref().is_some_and(|s| s.ctx.id == cur) {
            let next = slot.session.take();
            // The UI queues whatever follows the new item.
            slot.want = None;
            drop(slot);
            if let Some(old) = std::mem::replace(&mut self.session, next) {
                old.shutdown();
            }
        }
    }

    /// The current session and the preloaded one.
    fn sessions(&self) -> Vec<Arc<SessionCtx>> {
        let mut v: Vec<_> = self.session.iter().map(|s| s.ctx.clone()).collect();
        v.extend(self.shared.next.lock().session.as_ref().map(|s| s.ctx.clone()));
        v
    }

    fn stop_session(&mut self) {
        if let Some(s) = self.session.take() {
            s.shutdown();
        }
        let next = std::mem::take(&mut *self.shared.next.lock());
        if let Some(s) = next.session {
            s.shutdown();
        }
    }

    pub fn stop(&mut self) {
        self.stop_session();
        self.controls.reverse.set(0.0);
        self.shared.current_session.store(0, Ordering::Release);
        *self.shared.state.lock() = PlaybackState::default();
        *self.shared.frame_slot.lock() = None;
        self.shared.wake();
    }

    pub fn is_active(&self) -> bool {
        self.session.is_some()
    }

    pub fn state(&self) -> PlaybackState {
        self.shared.state.lock().clone()
    }

    pub fn with_state<R>(&self, f: impl FnOnce(&PlaybackState) -> R) -> R {
        f(&self.shared.state.lock())
    }

    pub fn drain_events(&mut self) -> Vec<PlayerEvent> {
        self.adopt();
        self.events_rx.try_iter().collect()
    }

    pub fn take_frame(&self) -> Option<PresentedFrame> {
        self.shared.frame_slot.lock().take()
    }

    pub fn session_id(&self) -> u64 {
        self.shared.current_session.load(Ordering::Acquire)
    }

    pub fn position(&self) -> f64 {
        self.session.as_ref().map(|s| s.ctx.position()).unwrap_or(0.0)
    }

    /// Trades who is woken with `other`: for two players that trade places
    /// in the UI (a camera of a sequence's grid becoming the main player).
    pub fn swap_wake(&self, other: &Player) {
        let mut a = self.shared.wake.lock();
        let mut b = other.shared.wake.lock();
        std::mem::swap(&mut *a, &mut *b);
    }

    /// The UI's wake callback (as the engine calls it), for work of the UI's
    /// own on other threads that has something to show.
    pub fn ui_waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        self.shared.wake.lock().clone()
    }

    pub fn duration(&self) -> f64 {
        self.session.as_ref().map(|s| s.ctx.duration.get()).unwrap_or(0.0)
    }

    /// Whether a seek asked for has yet to show its picture. Unlike
    /// `PlaybackState::seeking`, which the demuxer updates now and then,
    /// this is true from the moment the seek is asked for.
    pub fn seeking(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.ctx.seeking.load(Ordering::Acquire))
    }

    pub fn paused(&self) -> bool {
        self.controls.paused.load(Ordering::Acquire)
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.adopt();
        if !paused && self.reversing() {
            self.set_reverse(None);
        }
        let was = self.controls.paused.swap(paused, Ordering::AcqRel);
        if let Some(n) = &self.shared.next.lock().session {
            n.ctx.aclk.set_paused(paused);
            n.ctx.vclk.set_paused(paused);
        }
        if let Some(s) = &self.session {
            let ctx = &s.ctx;
            ctx.aclk.set_paused(paused);
            ctx.vclk.set_paused(paused);
            if was && !paused {
                ctx.running_since.set(sync::now());
            }
            if was != paused {
                ctx.wake_threads();
            }
            if was && !paused && ctx.stepped.swap(false, Ordering::AcqRel) {
                // Frame stepping desynchronised audio; realign precisely.
                let pos = ctx
                    .last_frame
                    .lock()
                    .as_ref()
                    .filter(|frame| frame.serial == ctx.vq.serial() && frame.pts.is_finite())
                    .map_or_else(|| ctx.position(), |frame| (frame.pts - ctx.start_time.get()).max(0.0));
                ctx.request_seek(SeekRequest {
                    target: pos,
                    relative: false,
                    precise: true,
                    direction: 0,
                    origin: 0.0,
                    backstep: None,
                });
            }
            ctx.update_state(|st| {
                if matches!(st.status, Status::Playing | Status::Paused) {
                    st.status = if paused { Status::Paused } else { Status::Playing };
                }
            });
            ctx.wake_demuxer();
        }
        self.shared.wake();
    }

    pub fn toggle_pause(&mut self) {
        let ended = self.with_state(|s| s.status == Status::Ended);
        if ended {
            self.seek(0.0, false, true);
            self.set_paused(false);
            return;
        }
        let p = !self.paused();
        self.set_paused(p);
    }

    /// Seeks to `target` seconds (or by `target` seconds if `relative`).
    pub fn seek(&mut self, target: f64, relative: bool, precise: bool) {
        if !target.is_finite() {
            return;
        }
        self.adopt();
        self.cancel_reverse();
        if let Some(s) = &self.session {
            let direction = if relative {
                if target > 0.0 {
                    1
                } else if target < 0.0 {
                    -1
                } else {
                    0
                }
            } else {
                0
            };
            s.ctx.request_seek(SeekRequest { target, relative, precise, direction, origin: 0.0, backstep: None });
            s.ctx.update_state(|st| {
                if st.status == Status::Ended {
                    st.status = if s.ctx.paused() { Status::Paused } else { Status::Playing };
                }
            });
        }
    }

    pub fn frame_step(&mut self, forward: bool) {
        self.adopt();
        if self.reversing() {
            self.set_reverse(None);
        }
        if self.session.is_none() {
            return;
        }
        if !self.paused() {
            self.set_paused(true);
        }
        let s = self.session.as_ref().unwrap();
        if forward {
            s.ctx.step.store(true, Ordering::Release);
            s.ctx.stepped.store(true, Ordering::Release);
        } else {
            let ctx = &s.ctx;
            let local_video = self.with_state(|st| {
                matches!(st.source, Some(MediaSource::File(_)))
                    && st.media.as_ref().is_some_and(|media| media.seekable && !media.is_live)
            }) && ctx.video_active.load(Ordering::Acquire);
            let (target, backstep) = if local_video {
                let Some(pts) = ctx
                    .last_frame
                    .lock()
                    .as_ref()
                    .filter(|frame| frame.serial == ctx.vq.serial() && frame.pts.is_finite())
                    .map(|frame| frame.pts)
                else {
                    return;
                };
                let target = pts - ctx.start_time.get();
                if target <= 0.0 {
                    return;
                }
                (target, Some(Backstep { boundary: pts, rewind: 0.25, generation: 0 }))
            } else {
                let fps = self.with_state(|st| st.video.as_ref().map(|v| v.fps).unwrap_or(25.0));
                let fd = if fps > 1.0 { 1.0 / fps } else { 0.04 };
                ((ctx.position() - fd * 1.5).max(0.0), None)
            };
            s.ctx.request_seek(SeekRequest {
                target,
                relative: false,
                precise: true,
                direction: 0,
                origin: 0.0,
                backstep,
            });
            s.ctx.stepped.store(true, Ordering::Release);
        }
        s.ctx.wake_threads();
    }

    pub fn volume(&self) -> f64 {
        self.controls.volume.get()
    }
    /// Volume as a linear 0.0..=1.5 scale (1.0 = 100%).
    pub fn set_volume(&self, v: f64) {
        // `clamp` passes NaN through, which would silence (or corrupt) every sample.
        if v.is_finite() {
            self.controls.volume.set(v.clamp(0.0, 1.5));
        }
    }
    /// Keeps what is heard for the music visualizer (`scope.rs`) or stops.
    pub fn listen(&self, on: bool) {
        self.controls.scope.enabled.store(on, Ordering::Relaxed);
    }
    /// What the level meter reads: the loudest sample of the first two
    /// channels heard lately (while `listen` is on).
    pub fn level_source(&self) -> LevelSource {
        LevelSource(self.controls.clone())
    }
    /// The `n` samples heard last (mono), and their rate.
    pub fn heard(&self, n: usize) -> Option<(Vec<f32>, f64)> {
        self.controls.scope.heard(n, sync::now())
    }
    /// The first two channels' last `n` samples heard (left, right).
    pub fn heard_stereo(&self, n: usize) -> Option<(Vec<[f32; 2]>, f64)> {
        self.controls.scope.heard_stereo(n, sync::now())
    }
    /// Silences output (with a fade) without changing the mute setting.
    pub fn set_hushed(&self, h: bool) {
        self.controls.hushed.store(h, Ordering::Relaxed);
    }
    pub fn hushed(&self) -> bool {
        self.controls.hushed.load(Ordering::Relaxed)
    }
    /// Whether the video is currently out of sight (see [`Controls::video_hidden`]).
    /// See `Controls::in_step`.
    pub fn set_in_step(&self, on: bool) {
        self.controls.in_step.store(on, Ordering::Relaxed);
    }

    pub fn set_video_hidden(&self, h: bool) {
        self.controls.video_hidden.store(h, Ordering::Relaxed);
    }
    pub fn muted(&self) -> bool {
        self.controls.muted.load(Ordering::Relaxed)
    }
    pub fn set_muted(&self, m: bool) {
        self.controls.muted.store(m, Ordering::Relaxed);
    }

    /// The speed chosen (without a nudge).
    pub fn speed(&self) -> f64 {
        self.controls.speed.get()
    }
    /// Plays backward at `rate` (1 = real time), without sound, or stops
    /// doing so (`None`), staying paused at the picture shown. Playing,
    /// seeking or stepping a frame stops it too.
    pub fn set_reverse(&mut self, rate: Option<f64>) {
        self.adopt();
        let rate = rate.filter(|r| r.is_finite() && *r > 0.0).map_or(0.0, |r| r.clamp(0.1, 16.0));
        if rate > 0.0 {
            if self.session.is_none() {
                return;
            }
            if !self.paused() {
                self.set_paused(true);
            }
            if let Some(s) = &self.session {
                // The position shown follows the pictures (the video clock).
                s.ctx.stepped.store(true, Ordering::Release);
            }
            self.controls.reverse.set(rate);
            if let Some(s) = &self.session {
                s.ctx.wake_threads();
            }
            return;
        }
        if self.controls.reverse.get() == 0.0 {
            return;
        }
        self.controls.reverse.set(0.0);
        if let Some(s) = &self.session {
            s.ctx.end_reverse();
        }
    }

    pub fn reversing(&self) -> bool {
        self.controls.reverse.get() > 0.0
    }

    /// Ends backward play for something else that moves (a seek): no seek
    /// back to its picture.
    fn cancel_reverse(&mut self) {
        if self.controls.reverse.get() > 0.0 {
            self.controls.reverse.set(0.0);
            if let Some(s) = &self.session {
                s.ctx.reverse_shown.set(f64::NAN);
                s.ctx.stepped.store(false, Ordering::Release);
            }
        }
    }

    pub fn set_speed(&self, speed: f64) {
        if !speed.is_finite() {
            return;
        }
        // Up to 8×: surveillance footage is looked through fast.
        let speed = speed.clamp(0.25, 8.0);
        self.controls.speed.set(speed);
        self.apply_speed();
    }

    /// Runs a little faster (`nudge` 0.1 = 10%) or slower than the speed
    /// chosen, which `speed()` still gives; 0 ends it.
    pub fn set_speed_nudge(&self, nudge: f64) {
        let nudge = if nudge.is_finite() { nudge.clamp(-0.2, 0.2) } else { 0.0 };
        if (self.controls.nudge.get() - nudge).abs() < 1e-9 {
            return;
        }
        self.controls.nudge.set(nudge);
        self.apply_speed();
    }

    fn apply_speed(&self) {
        let speed = self.controls.speed();
        for ctx in self.sessions() {
            ctx.aclk.set_speed(speed);
            ctx.vclk.set_speed(speed);
        }
    }

    pub fn audio_delay(&self) -> f64 {
        self.controls.audio_delay.get()
    }
    pub fn set_audio_delay(&self, d: f64) {
        if d.is_finite() {
            self.controls.audio_delay.set(d);
        }
    }

    pub fn set_audio_fx(&self, fx: AudioFx) {
        let mut g = self.controls.audio_fx.lock();
        if g.1 != fx {
            g.0 += 1;
            g.1 = fx;
        }
    }

    pub fn set_video_adjust(&self, adj: VideoAdjust) {
        let mut g = self.controls.video_adjust.lock();
        if g.1 != adj {
            g.0 += 1;
            g.1 = adj;
        }
        drop(g);
        // Re-show the current picture with the new filters when paused (and
        // cover art always: it isn't decoded again otherwise).
        if let Some(s) = &self.session
            && !s.ctx.redo_cover()
            && self.paused()
        {
            let pos = s.ctx.position();
            s.ctx.request_seek(SeekRequest {
                target: pos,
                relative: false,
                precise: true,
                direction: 0,
                origin: 0.0,
                backstep: None,
            });
        }
    }

    /// The color transform (LUT) applied to the picture now, if any.
    /// (session, bytes of video packets read so far), for a live bitrate:
    /// a new session counts from 0 again.
    pub fn video_bytes(&self) -> Option<(u64, u64)> {
        self.session.as_ref().map(|s| (s.ctx.id, s.ctx.video_bytes.load(Ordering::Relaxed)))
    }

    /// Lays `style` over the pictures at once, the one on screen too (also
    /// paused: the presenter makes it again from the decoded picture, no
    /// seek). `held`: the decoder keeps it until this is called again
    /// without (the media's settings may not say so yet).
    /// Returns the look, for a screen laying it over on the GPU to draw the
    /// picture it has through it at once.
    pub fn set_look(&self, style: &color::Style, held: bool) -> Option<Arc<color::LookTable>> {
        self.session.as_ref()?;
        let look = style.in_memory().map(Arc::new);
        // The preloaded next item too (a loop's next round), which read the
        // look as it was when it opened.
        for ctx in self.sessions() {
            let transform = ctx.transform_shown.lock().clone();
            *ctx.color.lock() = color::shown(transform, look.as_ref().map(|_| style));
            *ctx.look.lock() = look.clone();
            ctx.look_held.store(held, Ordering::Release);
            // On the GPU the screen draws the picture it has through the new
            // look (`PlayerView::set_look_now`): nothing to make again here.
            if !gpu_looks() {
                ctx.look_gen.fetch_add(1, Ordering::AcqRel);
                ctx.wake();
            }
        }
        look
    }

    /// The creative look for the screen to lay over the pictures it draws
    /// (when it does so on the GPU; else the presenter has).
    pub fn gpu_look(&self) -> Option<Arc<color::LookTable>> {
        if !gpu_looks() {
            return None;
        }
        self.session.as_ref()?.ctx.look.lock().clone()
    }

    /// The color transform (or its exposure) changed while paused: until
    /// the picture made again with it comes (a seek, which the caller asks
    /// for next), the one on screen is shown through the new transform over
    /// the old one undone, at once. About (the old transform's output is
    /// 8-bit and clipped), so it only stands in for a moment.
    pub fn preview_transform(&self) {
        let Some(s) = self.session.as_ref() else { return };
        let ctx = s.ctx.clone();
        let Some(serial) = ctx.last_frame.lock().as_ref().map(|l| l.serial) else { return };
        std::thread::Builder::new()
            .name("transform-preview".into())
            .spawn(move || {
                let t0 = std::time::Instant::now();
                let mut cfg = ctx.controls.config.lock().clone();
                if let Some(file) = &ctx.file {
                    media_settings::resolve(file).apply(&mut cfg);
                }
                let camera = ctx.camera.lock().clone();
                let full_range = ctx.transform_full_range.load(Ordering::Acquire);
                let new = color::resolve(
                    &cfg.color_transform,
                    &color::Style::Off,
                    camera.as_ref(),
                    full_range,
                    cfg.log_exposure,
                    &cfg.lut_dir,
                );
                let old = ctx.transform_shown.lock().clone().filter(|r| !r.lut.as_os_str().is_empty());
                if old.as_ref().map(|r| &r.lut) == new.as_ref().map(|r| &r.lut) {
                    return;
                }
                let table = |r: Option<color::Resolved>| {
                    r.and_then(|r| std::fs::read_to_string(&r.lut).ok()).and_then(|t| color::CpuLut::parse(&t))
                };
                let (old, new) = (table(old), table(new));
                let look = ctx.look.lock().clone();
                let guess = std::cell::Cell::new([0f32; 3]);
                let preview = color::CpuLut::from_fn(33, |y| {
                    let x = match &old {
                        Some(o) => {
                            let x = o.invert(y, guess.get());
                            guess.set(x);
                            x
                        }
                        None => y,
                    };
                    let z = new.as_ref().map_or(x, |n| n.sample(x));
                    look.as_ref().map_or(z, |l| l.sample(z))
                });
                // The picture made again may have come meanwhile.
                if ctx.last_frame.lock().as_ref().is_none_or(|l| l.serial != serial) {
                    return;
                }
                let table = Arc::new(color::LookTable { table: Arc::new(preview), mix: 1.0 });
                *ctx.look_preview.lock() = Some((serial, table));
                ctx.look_gen.fetch_add(1, Ordering::AcqRel);
                ctx.frames.kick();
                log::debug!("color transform preview in {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
            })
            .ok();
    }

    pub fn color_transform(&self) -> Option<color::Resolved> {
        self.session.as_ref().and_then(|s| s.ctx.color.lock().clone())
    }

    /// The settings the player runs with now.
    pub fn config(&self) -> EngineConfig {
        self.controls.config.lock().clone()
    }

    pub fn set_config(&self, cfg: EngineConfig) {
        decoder::set_hw_choice(cfg.hw_api, cfg.hw_gpu.clone());
        color::set_defaults(&cfg.color_transform, &cfg.creative_style, cfg.log_exposure, &cfg.lut_dir);
        // GPU upscaling just turned on for the video playing.
        if self.session.as_ref().is_some_and(|s| s.ctx.video_active.load(Ordering::Acquire)) {
            upscale::prewarm(&cfg);
        }
        // (The presenter notices changes to its own scaling by itself.)
        let shaders = upscale::ShaderSetKey::of(&cfg);
        let changed = {
            let mut c = self.controls.config.lock();
            let changed = upscale::ShaderSetKey::of(&c) != shaders;
            *c = cfg;
            changed
        };
        if changed && let Some(s) = &self.session {
            s.ctx.redo_cover();
        }
    }

    /// Tells the engine how large the video is drawn, in physical pixels, so
    /// it can avoid converting more pixels than will be shown, and the larger
    /// size it may soon be shown at (`Controls::room_size`; (0, 0) for none).
    /// A function the UI's layout code calls with each size it lays the video
    /// out at.
    /// The target size and the room (see `sizes_setter`), to give another player the same.
    pub fn sizes(&self) -> ((u32, u32), (u32, u32)) {
        let room = self.controls.room_size.load(Ordering::Relaxed);
        (self.controls.target_size(), ((room >> 32) as u32, room as u32))
    }

    pub fn sizes_setter(&self) -> impl Fn((u32, u32), (u32, u32)) + 'static {
        let c = self.controls.clone();
        move |(w, h), (rw, rh)| {
            c.target_size.store(((w.max(16) as u64) << 32) | h.max(16) as u64, Ordering::Relaxed);
            c.room_size.store(((rw as u64) << 32) | rh as u64, Ordering::Relaxed);
            c.target_known.store(true, Ordering::Relaxed);
        }
    }

    pub fn select_track(&self, kind: TrackKind, id: Option<TrackId>) {
        if let Some(s) = &self.session {
            if kind == TrackKind::Subtitle {
                if let Some(TrackId::External(i)) = id {
                    s.ctx.subs.select_external(Some(i));
                    s.ctx.update_state(|st| st.selected.subtitle = id);
                    // Stop routing any embedded subtitle stream.
                    s.ctx.switch_req.lock().push((kind, None));
                    s.ctx.wake_demuxer();
                    self.shared.wake();
                    return;
                }
                s.ctx.subs.select_external(None);
            }
            s.ctx.switch_req.lock().push((kind, id));
            s.ctx.update_state(|st| match kind {
                TrackKind::Video => st.selected.video = id,
                TrackKind::Audio => st.selected.audio = id,
                TrackKind::Subtitle => st.selected.subtitle = id,
            });
            s.ctx.wake_demuxer();
            self.shared.wake();
        }
    }

    /// Loads an external subtitle file and selects it.
    pub fn add_subtitle_file(&self, path: &Path) {
        if let Some(s) = &self.session {
            subs::load_external_async(s.ctx.clone(), path.to_path_buf(), true);
        }
    }

    /// Subtitle events visible at `t` seconds (media time).
    pub fn subtitles_at(&self, t: f64, out: &mut Vec<SubEvent>) {
        out.clear();
        if let Some(s) = &self.session {
            s.ctx.subs.active_at(t, s.ctx.start_time.get(), out);
        }
    }

    /// Size of the canvas bitmap subtitles are positioned on.
    pub fn subtitle_canvas(&self) -> (u32, u32) {
        self.session
            .as_ref()
            .map(|s| {
                let v = s.ctx.sub_canvas.load(Ordering::Relaxed);
                ((v >> 32) as u32, v as u32)
            })
            .unwrap_or((0, 0))
    }

    /// Saves the current picture as PNG (see `ScreenshotKind`). The picture
    /// shown serves where it is what was asked for; otherwise the video thread
    /// takes the next one it decodes, and a paused picture is decoded again
    /// (within this playback: nothing is opened again).
    /// `overlay` is drawn over it (the subtitles on screen).
    pub fn screenshot(&self, path: PathBuf, kind: ScreenshotKind, overlay: Option<Arc<ShotOverlay>>) {
        let Some(s) = &self.session else { return };
        let shown_serves = s.ctx.last_frame.lock().as_ref().is_some_and(|l| match kind {
            ScreenshotKind::Displayed => true,
            ScreenshotKind::Source => l.source.is_none() && !l.fitted,
            ScreenshotKind::Unprocessed => false,
        });
        if shown_serves {
            present::screenshot_async(s.ctx.clone(), path, overlay);
            return;
        }
        s.ctx.screenshot_req.lock().push((path, kind, overlay));
        let seekable = self.with_state(|st| st.media.as_ref().is_some_and(|m| m.seekable && !m.is_live));
        if seekable && (self.paused() || s.ctx.eof.load(Ordering::Acquire)) {
            let pos = s.ctx.position();
            s.ctx.request_seek(SeekRequest {
                target: pos,
                relative: false,
                precise: true,
                direction: 0,
                origin: 0.0,
                backstep: None,
            });
        }
    }

    /// Remote-control input for a DVD played with its menus. Returns false
    /// when nothing took it (not such a DVD, or the disc refused it).
    pub fn dvd_command(&self, cmd: DvdCommand) -> bool {
        #[cfg(has_dvdnav)]
        if let Some(s) = &self.session
            && let Some(nav) = s.ctx.nav.lock().clone()
        {
            let ok = nav.command(cmd);
            s.ctx.wake_demuxer();
            return ok;
        }
        let _ = cmd;
        false
    }

    pub fn has_frame(&self) -> bool {
        self.session.as_ref().map(|s| s.ctx.last_frame.lock().is_some()).unwrap_or(false)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop_session();
    }
}

#[test]
#[ignore = "requires NAVP_SUBTITLE_SEEK_MEDIA with a cue at 6–9 seconds"]
fn relative_seek_shows_an_embedded_cue_that_started_before_the_destination() -> anyhow::Result<()> {
    let path =
        std::env::var_os("NAVP_SUBTITLE_SEEK_MEDIA").ok_or_else(|| anyhow::anyhow!("missing subtitle seek fixture"))?;
    for precise in [true, false] {
        let config =
            EngineConfig { show_subs: true, auto_load_subs: false, hwdec: HwDecode::Off, ..Default::default() };
        let mut player = Player::new(config, || {});
        player.load(
            MediaSource::File(path.clone().into()),
            LoadOptions { start_paused: true, start_at: Some(18.0), ..Default::default() },
        );
        let ctx = player.session.as_ref().unwrap().ctx.clone();
        let wait_for = |condition: &mut dyn FnMut() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !condition() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            condition()
        };
        anyhow::ensure!(
            wait_for(&mut || {
                player.has_frame() && !ctx.seeking.load(Ordering::Acquire) && (player.position() - 18.0).abs() < 0.3
            }),
            "did not land at 18 seconds"
        );
        player.seek(12.0, false, false);
        anyhow::ensure!(
            wait_for(&mut || {
                !ctx.seeking.load(Ordering::Acquire) && (player.position() - 12.0).abs() < 0.3 && ctx.sq.len() == 0
            }),
            "did not land at 12 seconds"
        );
        // The destination may be a part of the file the viewer has never seen.
        ctx.subs.clear_embedded();
        player.seek(-5.0, true, precise);
        let mut cues = Vec::new();
        anyhow::ensure!(
            wait_for(&mut || {
                if ctx.seeking.load(Ordering::Acquire) || (player.position() - 7.0).abs() >= 0.3 {
                    return false;
                }
                player.subtitles_at(player.position(), &mut cues);
                !cues.is_empty()
            }),
            "no active cue after seeking to {:.3} seconds (precise={precise})",
            player.position()
        );
    }
    Ok(())
}

#[test]
fn a_backstep_retry_cannot_replace_a_newer_seek_already_taken_by_the_demuxer() {
    let player = Player::new(EngineConfig::default(), || {});
    player.controls.paused.store(true, Ordering::Release);
    let ctx = new_session(&player.controls, &player.shared, &MediaSource::File("test.mp4".into()), 0);
    let request = SeekRequest {
        target: 3.0,
        relative: false,
        precise: true,
        direction: 0,
        origin: 0.0,
        backstep: Some(Backstep { boundary: 3.0, rewind: 0.25, generation: 0 }),
    };
    ctx.request_seek(request);
    let first = ctx.seek_req.lock().take().unwrap().backstep.unwrap();
    let older = BackstepTarget {
        serial: ctx.vq.serial(),
        boundary: first.boundary,
        rewind: first.rewind,
        at_start: false,
        generation: first.generation,
    };
    ctx.request_seek(SeekRequest { target: 6.0, backstep: None, ..request });
    assert_eq!(ctx.seek_req.lock().take().unwrap().target, 6.0);
    assert!(!ctx.retry_backstep(older));
    assert!(ctx.seek_req.lock().is_none());
    assert_eq!(ctx.seek_display.get(), 6.0);
}

/// One-time library initialisation.
pub fn init(verbose: bool) {
    // Creative looks on the GPU as pictures are drawn, where gpui can
    // (NAVP_CPU_LOOKS: on the CPU).
    set_gpu_looks(gpui::picture_luts_supported() && std::env::var_os("NAVP_CPU_LOOKS").is_none());
    av::init_logging(verbose);
    unsafe {
        av::ff::avformat_network_init();
    }
}

/// Closes GPU devices (hardware decoding, GPU upscaling) that nothing has
/// used for `idle`. Call it every second or so.
pub fn release_idle_devices(idle: std::time::Duration) {
    decoder::release_idle_hw(idle);
    upscale::release_idle(idle);
    disc::release_idle();
}

/// Lists audio output devices by name.
pub fn audio_devices() -> Vec<String> {
    audio::list_devices()
}
