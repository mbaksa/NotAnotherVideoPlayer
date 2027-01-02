//! Playing a multicam sequence (.otio): one camera at a time in the main
//! player, switched at the current moment, with a timeline of every camera's
//! recordings and the events marked on it. Times between recordings either
//! pass in real time (an empty picture) or are skipped.
use super::player::PlayerView;
use super::theme::Theme;
use super::track_channels::{ChannelRow, ChannelWaves};
use super::widgets::tooltip;
use crate::engine::audio_alignment::{SyncCancelled, TargetBy};
use crate::engine::{LoadOptions, MediaSource, Player, PlayerEvent};
use crate::icons::Icon;
use crate::sequence::{AudioChannel, Camera, Clip, JOIN, Sequence};
use crate::settings::LaneThumbnails;
use crate::settings::StreamQuality;
use futures::StreamExt;
use gpui::{
    AnyElement, Bounds, Context, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, RenderImage,
    ScrollWheelEvent, Window, canvas, div, fill, point, prelude::*, px, relative, rgb, size,
};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long the grid's cameras wait for it to come back on.
const PARKED_FOR: Duration = Duration::from_secs(60);
/// How long parked cameras play on (silent, their pictures not converted):
/// the grid turned back on within this shows them in step without a seek.
const PARKED_PLAYING: Duration = Duration::from_secs(15);
const LABEL_MIN: f32 = 90.;
const LABEL_MAX: f32 = 480.;
const RULER_H: f32 = 18.;
const MARKER_H: f32 = 10.;
/// The program lane (the rough cut), under the markers.
const PROGRAM_H: f32 = 14.;

/// The cameras' colors on the program lane (by index, round).
const CAMERA_COLORS: [u32; 9] =
    [0xe0614f, 0x4f9de0, 0x5cbf6a, 0xe0b04f, 0xa66fe0, 0x4fd0c8, 0xe07fb8, 0x9aa64f, 0xc98a5a];

pub(super) fn camera_color(index: usize) -> u32 {
    CAMERA_COLORS[index % CAMERA_COLORS.len()]
}

/// The height above the cameras' rows: ruler, markers and, for sequences
/// that can have one, the program.
/// A time's x in the lanes, on the screen's pixel grid: every time is
/// rounded on one grid fixed to the timeline, and the view's start too, so
/// the whole timeline moves by whole pixels together (clips' edges and the
/// gaps between them don't flicker by a pixel as it scrolls).
fn pixel_x(time: f64, (a, span): (f64, f64), width: f32, scale: f32) -> f32 {
    let scale = f64::from(scale.max(1.));
    let k = f64::from(width) * scale / span.max(1e-3);
    (((time * k).round() - (a * k).round()) / scale) as f32
}

fn lanes_top(seq: &SequencePlayback) -> f32 {
    RULER_H + MARKER_H + if seq.source.is_some() { PROGRAM_H } else { 0. }
}
/// A lane's height, by the user's choice (`Settings::sequence_lane_height`).
pub(super) const LANE_MIN: f32 = 14.;
pub(super) const LANE_MAX: f32 = 96.;
/// The lanes' most height until the screen is known (`rows_most`); more
/// of them scroll.
const LANES_MAX_H: f32 = 432.;
/// The lanes' most height on any screen.
const LANES_MIN_MOST: f32 = 120.;
/// A lane's height in a sequence being synchronized (`SequencePlayback::tall`):
/// tall enough for pictures, as the timeline is what there is to see then.
const SYNC_LANE: f32 = 64.;
const BAR_H: f32 = 10.;
const DAY: f64 = 86_400.;

/// Where the sound comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AudioSource {
    /// The camera on screen, from its own file.
    FollowVideo,
    /// One camera or recorder (an index into `cameras`), whatever is on screen.
    Camera(usize),
}

/// One stream of clips played by one player: the pictures, or the sound.
#[derive(Default)]
struct Lane {
    /// The track it plays from.
    track: Option<usize>,
    /// The clip loaded in its player.
    loaded: Option<usize>,
    /// The clip queued to follow without a gap.
    armed: Option<usize>,
    /// A position asked for whose clip is still opening or seeking.
    pending: Option<(f64, Instant)>,
    /// Its player shows pictures only (no sound), or plays sound only.
    silent: bool,
    blind: bool,
    /// When its player was last asked to open a clip.
    opened: Option<Instant>,
    /// When its clip was last found where it was asked to be: its clock
    /// settles a moment after that, so offsets aren't judged before.
    settled: Option<Instant>,
    /// A picture from where it was last sent (file time) has yet to come:
    /// the one shown is from before.
    awaiting: Option<(f64, Instant)>,
    /// Plays a surveillance camera's smaller stream, where it has one.
    low: bool,
    /// Backward play started in its player then: its first pictures take
    /// a stretch's decoding to come.
    reverse_since: Option<Instant>,
    /// Plays only this channel of the files' sound (the sound's lane).
    channel: Option<AudioChannel>,
    /// The channel the file in its player was opened with.
    opened_with: Option<AudioChannel>,
}

/// How long before the picture goes to another camera's clip that clip is
/// opened, paused at its start, in a player of its own (`ahead`), so its
/// pictures are there when it starts: a software-decoded 4K file (the A7
/// IV's 4:2:2) takes half a second to its first ones.
const OPEN_AHEAD: f64 = 1.5;

impl Lane {
    fn silent() -> Self {
        Self { silent: true, ..Self::default() }
    }

    fn blind() -> Self {
        Self { blind: true, ..Self::default() }
    }

    fn options(&self, clip: &Clip, start_at: Option<f64>, start_paused: bool) -> LoadOptions {
        LoadOptions {
            start_at,
            start_paused,
            no_audio: self.silent,
            no_video: self.blind,
            shape: self.shape(clip),
            audio_channel: self.channel.or(clip.channel),
            ..Default::default()
        }
    }

    /// The file it plays for `clip`: the clip's, or its other stream.
    fn file(&self, clip: &Clip) -> PathBuf {
        crate::engine::audio_alignment::stream_variant(&clip.path, self.low).unwrap_or_else(|| clip.path.clone())
    }

    /// The shape to show the other stream in: the clip's own file's (the
    /// smaller stream is the same picture squeezed: Reolink's 896×512 of
    /// 16:9), so switching streams doesn't change the picture's shape.
    fn shape(&self, clip: &Clip) -> Option<f64> {
        static SHAPES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, Option<f64>>>> =
            std::sync::LazyLock::new(Default::default);
        if self.file(clip) == clip.path {
            return None;
        }
        if let Some(shape) = SHAPES.lock().ok()?.get(&clip.path) {
            return *shape;
        }
        // NAVP's probe cache, else the file's header (read once).
        let info = crate::engine::probe::cached_info(&clip.path)
            .or_else(|| crate::engine::probe::sequence_media(&clip.path, &Default::default()).map(|(_, m, _)| m));
        let shape = info.and_then(|info| {
            let track = info.tracks_of(crate::engine::TrackKind::Video).find(|t| !t.is_cover_art && t.width > 0)?;
            (track.height > 0).then(|| f64::from(track.width) / f64::from(track.height))
        });
        SHAPES.lock().ok()?.insert(clip.path.clone(), shape);
        shape
    }

    fn clip<'a>(&self, model: &'a Sequence) -> Option<&'a Clip> {
        Some(&model.tracks[self.track?].clips[self.loaded?])
    }

    /// Whether its position is steady enough to correct.
    fn steady(&self) -> bool {
        self.pending.is_none() && self.settled.is_none_or(|s| s.elapsed() > Duration::from_millis(600))
    }

    /// The timeline position its player is at, once it settled.
    fn position(&self, model: &Sequence, player: &Player) -> Option<f64> {
        if self.pending.is_some() {
            return None;
        }
        let clip = self.clip(model)?;
        Some(clip.start + player.position() - self.shift(clip) - clip.source_start)
    }

    /// How much later the file it plays for `clip` is at a moment than the
    /// clip's own: its other stream may start a second or two earlier.
    fn shift(&self, clip: &Clip) -> f64 {
        let file = self.file(clip);
        if file == clip.path { 0.0 } else { crate::engine::audio_alignment::stream_offset(&clip.path, &file) }
    }

    /// Timeline time `t` in the file it plays for `clip`.
    fn file_time(&self, clip: &Clip, t: f64) -> f64 {
        (clip.file_time(t) + self.shift(clip)).max(0.0)
    }

    fn plays(&self, player: &Player, clip: &Clip) -> bool {
        let file = self.file(clip);
        player.is_active()
            && self.opened_with == self.channel.or(clip.channel)
            && player.with_state(|s| s.source.as_ref().is_some_and(|src| *src == MediaSource::File(file)))
    }

    /// Plays its track from `t`, or stops if it has nothing there. Returns
    /// whether a clip covers `t`.
    fn go(&mut self, model: &Sequence, player: &mut Player, track: Option<usize>, t: f64, paused: bool) -> bool {
        // A clip in its last moment counts as over, as for `stale`: going
        // there again would be found over at once, and sent there again.
        let index = track
            .and_then(|track| model.clip_at(track, t).filter(|&i| t < model.tracks[track].clips[i].end() - CLIP_END));
        self.armed = None;
        player.set_next(None);
        let Some((track, index)) = track.zip(index) else {
            self.track = track;
            self.loaded = None;
            self.pending = None;
            self.awaiting = None;
            if player.is_active() {
                player.stop();
            }
            return false;
        };
        let clip = &model.tracks[track].clips[index];
        let at = self.file_time(clip, t);
        // Never a late picture after a seek: it would skip ahead to catch up.
        player.set_in_step(true);
        self.awaiting = (!self.blind).then(|| (at, Instant::now()));
        let same_file = self.plays(player, clip);
        self.track = Some(track);
        self.loaded = Some(index);
        self.pending = Some((t, Instant::now()));
        if same_file {
            player.seek(at, false, true);
            player.set_paused(paused);
        } else {
            player.load(MediaSource::File(self.file(clip)), self.options(clip, Some(at), paused));
            self.opened = Some(Instant::now());
            self.opened_with = self.channel.or(clip.channel);
        }
        true
    }

    /// A picture came from its player, `position` seconds into the file.
    /// Returns whether it ended the wait.
    fn saw(&mut self, position: f64) -> bool {
        if let Some((at, since)) = self.awaiting
            && position >= at - 0.6
            && position <= at + since.elapsed().as_secs_f64() * 4.0 + 1.0
        {
            self.awaiting = None;
            return true;
        }
        false
    }

    /// Whether its picture is still from before the last jump, once that
    /// took longer than [`DIM_AFTER`] (until then the last picture just
    /// stands still) and for at most a while (a file can fail to bring one).
    fn waiting(&self) -> bool {
        self.awaiting.is_some_and(|(_, since)| (DIM_AFTER..Duration::from_secs(15)).contains(&since.elapsed()))
    }

    fn settle(&mut self, model: &Sequence, player: &Player) {
        let Some((t, since)) = self.pending else { return };
        let settled = self.clip(model).is_some_and(|clip| {
            let at = clip.start + player.position() - clip.source_start;
            self.plays(player, clip)
                // Until its first picture there comes, its player is still
                // seeking, and only reports the target (a software-decoded
                // 4K file takes most of a second): judged by that, it would
                // be sought again, and start over.
                && (self.blind || self.awaiting.is_none())
                && player.duration() > 0.0
                && at >= t - 0.5
                && at <= t + since.elapsed().as_secs_f64() * player.speed() + 0.5
        });
        if settled || since.elapsed() > Duration::from_secs(3) {
            self.pending = None;
            self.settled = Some(Instant::now());
        }
    }

    /// Whether the clip is over at timeline time `t` although its file goes
    /// on (the timeline cut it short), or no clip plays where one should.
    fn stale(&self, model: &Sequence, t: f64, track: Option<usize>) -> bool {
        if self.pending.is_some() {
            return false;
        }
        match self.clip(model) {
            Some(clip) => self.track != track || t >= clip.end() - CLIP_END || t < clip.start - 0.5,
            None => track.and_then(|track| model.clip_at(track, t)).is_some(),
        }
    }

    /// A continuous recording split into files: queue the next one without a gap.
    fn arm(&mut self, model: &Sequence, player: &mut Player) {
        if self.armed.is_some() || self.pending.is_some() {
            return;
        }
        let (Some(track), Some(index)) = (self.track, self.loaded) else { return };
        let clip = &model.tracks[track].clips[index];
        let file_end = player.duration();
        if file_end <= 0.0 || clip.source_start + clip.duration < file_end - JOIN || file_end - player.position() > 30.0
        {
            return;
        }
        let Some(next) = model.tracks[track].clips.get(index + 1) else { return };
        if (next.start - clip.end()).abs() < JOIN {
            self.armed = Some(index + 1);
            let start = next.source_start + self.shift(next);
            let options = self.options(next, Some(start.max(0.0)).filter(|s| *s > 0.05), false);
            player.set_next(Some((MediaSource::File(self.file(next)), options)));
        }
    }

    fn advanced(&mut self, model: &Sequence, src: &MediaSource) {
        if let (Some(track), Some(index)) = (self.track, self.armed.take())
            && *src == MediaSource::File(self.file(&model.tracks[track].clips[index]))
        {
            self.loaded = Some(index);
            self.pending = None;
        }
    }
}

/// One camera in backward play at timeline time `t` (see
/// `sequence_reverse_tick`). Returns whether it has a clip there.
fn reverse_lane(
    lane: &mut Lane,
    model: &Sequence,
    player: &mut Player,
    track: Option<usize>,
    t: f64,
    rate: f64,
) -> bool {
    let index = track.and_then(|track| model.clip_at(track, t));
    let (Some(track), Some(index)) = (track, index) else {
        if lane.loaded.is_some() {
            if player.reversing() {
                player.set_reverse(None);
            }
            lane.go(model, player, track, t, true);
        }
        return false;
    };
    let clip = &model.tracks[track].clips[index];
    let at = lane.file_time(clip, t);
    if lane.track != Some(track) || lane.loaded != Some(index) || !lane.plays(player, clip) {
        lane.reverse_since = None;
        // Another clip: opened there, and started backward once it shows.
        if player.reversing() {
            player.set_reverse(None);
        }
        if lane.pending.is_none_or(|(p, _)| (p - t).abs() > 1.0) || !lane.plays(player, clip) {
            lane.go(model, player, Some(track), t, true);
        }
        return true;
    }
    if player.seeking() {
        return true;
    }
    lane.pending = None;
    lane.awaiting = None;
    // Off by more than this: brought back (each restart decodes a stretch
    // before its first picture, so not for less, and not while it starts,
    // unless far off).
    // A camera behind (its decoding slower than the speed asks: software-
    // decoded 4K) is let lag a while: bringing it back starts its decoding
    // over, and puts it further behind.
    let starting = lane.reverse_since.is_some_and(|s| s.elapsed() < Duration::from_secs(2));
    let off = player.position() - at;
    let tolerance = if starting {
        3.0 * rate.max(1.0)
    } else if off > 0.0 {
        (0.5 * rate).max(2.0)
    } else {
        (0.2 * rate).max(0.4)
    };
    if off.abs() > tolerance {
        if player.reversing() {
            player.set_reverse(None);
        }
        lane.reverse_since = None;
        player.seek(at, false, true);
    } else {
        if !player.reversing() {
            lane.reverse_since = Some(Instant::now());
        }
        // Also a new speed.
        player.set_reverse(Some(rate));
    }
    true
}

/// A camera of the grid other than the chosen one, in a silent player of its own.
struct Tile {
    camera: usize,
    player: Player,
    lane: Lane,
    frame: Option<Arc<RenderImage>>,
    size: (u32, u32),
    shape: f64,
    pad: u32,
    backdrop: Option<crate::engine::types::Backdrop>,
    look: Option<Arc<crate::engine::color::LookTable>>,
    /// Pictures taken from its player (the frame rate meter).
    frames_taken: u64,
    /// Whether `frame` was drawn (only drawn frames have a texture to free).
    painted: bool,
    corrected: Instant,
    /// It stands still for a moment, from then (see `sequence_tick`).
    wait: Option<Instant>,
}

/// Wakes the view for the sequence's own players.
type Wake = Arc<dyn Fn() + Send + Sync>;

/// A clip this close to its end is over (its last picture is showing).
const CLIP_END: f64 = 0.04;
/// A picture waited for after a jump is dimmed, with "Seeking…", only once
/// the wait is this long: shorter ones just hold the last picture, which
/// distracts less.
const DIM_AFTER: Duration = Duration::from_millis(200);
/// The longest the grid's new layout waits for its streams' pictures
/// (see `layout_wait`).
const LAYOUT_WAIT_MAX: Duration = Duration::from_millis(700);
/// The longest a jump waits for the cameras' pictures (see `hold`).
const HOLD_MAX: Duration = Duration::from_secs(3);

/// The furthest a grid camera behind is brought in by its speed; beyond, it is sought.
const NUDGE_MAX: f64 = 0.6;
/// The furthest a picture ahead waits for the timeline; beyond, it is sought.
const AHEAD_MAX: f64 = 2.0;

/// Real seconds a grid camera's seek takes to show its picture, about: at
/// a high speed the timeline goes on that much times the speed meanwhile.
const SEEK_TAKES: f64 = 0.15;

/// A picture less ahead than this isn't held: it starts again a frame later
/// anyway.
const HOLD_FROM: f64 = 0.055;

/// How long a picture `ahead` of the timeline stands still: a frame less,
/// as it starts again a frame later.
fn hold_for(ahead: f64, speed: f64) -> Duration {
    Duration::from_secs_f64(((ahead - 0.04) / speed.max(0.25)).max(0.0))
}

/// The most cameras shown at once.
const GRID_MAX: usize = 16;

pub(super) struct SequencePlayback {
    pub model: Arc<Sequence>,
    pub cameras: Vec<Camera>,
    /// The camera chosen, an index into `cameras`.
    pub active: usize,
    /// The camera on screen: the chosen one, or while it isn't recording,
    /// the first one that is.
    shown: Option<usize>,
    pub audio: AudioSource,
    /// What its settings are kept under (`open_sequence_model`).
    pub key: String,
    /// The timeline file it came from, if any.
    pub source: Option<PathBuf>,
    /// Markers from a file NAVP doesn't write (shown, never changed); the
    /// user's own markers of it live in `crate::markers`. Empty when the
    /// file is NAVP's and holds them all.
    fixed_markers: Vec<crate::sequence::Marker>,
    /// The rough cut (`program.rs`).
    pub program: super::program::Program,
    /// Clips moving to where a synchronization placed them (`LiveSync`).
    slides: std::collections::HashMap<PathBuf, Slide>,
    /// Made by a synchronization just now: tall lanes ([`SYNC_LANE`]) until
    /// the user sets their height.
    pub tall: bool,
    /// "Set sync target" (by sound or by camera clock): the next click on
    /// a clip chooses it; a click beside every clip, or Esc, gives up.
    pub picking_target: Option<TargetBy>,
    /// The location whose cameras are shown (a synchronization by
    /// locations), or none for every camera.
    pub location: Option<String>,
    /// The cameras shown, in their rows' order (each location's together);
    /// an opened track's channels follow it, each a row of that camera
    /// (`row_channels`).
    pub rows: Vec<usize>,
    /// The user's order of the tracks (names), within each location.
    pub(super) track_order: Vec<String>,
    /// A track's name held to move it: (camera, pointer's y when pressed,
    /// whether it has moved yet).
    track_held: Option<(usize, f32, bool)>,
    /// A track was just moved: the click its letting go makes is no click.
    track_moved: Option<Instant>,
    /// The names column's place, for the pointer while a track is held.
    names_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// For each row, the channel of its camera's sound it shows, or none:
    /// the camera's own row.
    pub row_channels: Vec<Option<ChannelRow>>,
    /// Tracks opened into their channels (names; `Settings::sequence_opened_tracks`).
    pub opened: Vec<String>,
    /// Each camera's channels, once read (`sequence_read_channels`).
    pub channels: std::collections::HashMap<usize, Vec<ChannelRow>>,
    pub(super) channels_inbox: super::track_channels::ChannelsInbox,
    pub(super) channels_asked: std::collections::HashSet<usize>,
    /// Channels marked "Microphone channel" (`Settings::sequence_microphones`).
    pub microphones: Vec<(String, AudioChannel)>,
    /// The one channel heard, of the camera the sound comes from (`audio`).
    pub listen: Option<AudioChannel>,
    /// The channels' envelopes, for their rows.
    pub(super) channel_waves: ChannelWaves,
    /// The timeline only from the first recording to the last, not whole
    /// days (`Settings::sequence_content_only`, `surveillance_content_only`).
    pub content_only: bool,
    /// The most height the lanes take: the control bar up to half the
    /// screen (`sequence_fit_rows`); more lanes scroll.
    rows_most: f32,
    /// Alt and the wheel's height change not yet a whole pixel.
    lane_wheel: f32,
    /// Plays the sound when it doesn't come from the camera on screen.
    audio_player: Option<Player>,
    video: Lane,
    sound: Lane,
    /// The timeline position when no lane plays, and the last one seen when one does.
    clock: Clock,
    last_correction: Instant,
    /// When the timeline last jumped: a sound opened by the jump is the
    /// clock from then on, and never moved to the pictures.
    jumped: Instant,
    /// How far ahead of the sound the picture is sent when brought back in
    /// step: a seek lands behind by the time its player takes to start
    /// again (learnt from the offsets left after corrections).
    picture_lead: f64,
    /// How far ahead of the sound a picture is opened, for the time opening
    /// takes while the sound plays on (learnt from the offsets seen).
    lead: f64,
    pub skip_gaps: bool,
    /// The part of the timeline shown, in timeline seconds.
    pub(super) view: (f64, f64),
    /// When the view was last moved by hand; it follows the playhead otherwise.
    pub(super) panned: Option<Instant>,
    /// Where the playhead was when the view last looked: it pages along
    /// only when the playhead moves (not when it stands outside the view).
    followed: Option<f64>,
    lanes: Rc<Cell<Bounds<Pixels>>>,
    /// The window's scale factor when the lanes were last laid out.
    pixel_scale: Rc<Cell<f32>>,
    /// The time under the pointer while the timeline is pressed.
    pub(super) scrub: Option<f64>,
    /// Dragging the scroll bar's thumb: where the press was (x) and the view's start then.
    bar_drag: Option<BarDrag>,
    /// The event under the pointer, and where it is across the timeline.
    hover_marker: Option<(usize, f32)>,
    /// The pointer over the lanes: x from their left edge.
    hover_x: Option<f32>,
    /// And y from their top (which row it is over).
    hover_y: f32,
    /// How far the lanes are scrolled down (when they don't all fit).
    lane_scroll: f32,
    /// The lanes' scroll bar held: where the press was (y), and the scroll then.
    vbar_drag: Option<(f32, f32)>,
    /// The left or middle button dragging the lanes sideways: the pointer's
    /// last x, when, the view's speed (seconds of timeline a second), which
    /// it glides on with when let go (as the playlist does up and down),
    /// and whether it moved yet (a left press that doesn't is a click: a
    /// jump there).
    pan: Option<(f32, Instant, f64, bool)>,
    /// Gliding after a drag: its speed (seconds of timeline a second), when
    /// it last moved, and the view it left (anything else moving the view
    /// ends it). Moved a step each frame the screen draws.
    gliding: Option<(f64, Instant, (f64, f64))>,
    /// The legend's entries as last laid out (kind → bounds), one held by
    /// its name (its kind, and where and which way it last swapped: it
    /// swaps back only once the pointer has come back a little), and
    /// entries sliding to their
    /// new places after a swap (kind → offset from there, when).
    legend_bounds: Rc<std::cell::RefCell<std::collections::HashMap<String, Bounds<Pixels>>>>,
    legend_held: Option<(String, Option<(f32, i8)>)>,
    legend_slides: std::collections::HashMap<String, (f32, Instant)>,
    /// A jump while playing: everything waits, paused, from then until each
    /// camera shows its picture there, and then starts at once. Otherwise the
    /// timeline runs on while a slow file (software 4K) opens, and its
    /// camera skips ahead to catch up when its first pictures come.
    hold: Option<Instant>,
    /// Playing backward: the cameras play backward in their own players,
    /// and the timeline time is the clock's (see `sequence_reverse_tick`).
    backward: bool,
    /// The picture stands still for a moment (see `sequence_tick`).
    picture_wait: Option<Instant>,
    thumbs: Thumbs,
    /// The files' sound envelopes, for the audio lanes.
    waves: Waves,
    /// The grid camera the pointer was last on (Adaptive full resolution
    /// prepares it large).
    pointer_camera: Option<usize>,
    /// Files whose filmstrips were asked to be made (once each).
    asked_made: std::collections::HashMap<PathBuf, Instant>,
    /// Every camera at once.
    pub grid: bool,
    /// In the grid, the chosen camera large and the others small.
    pub focus: bool,
    /// While the grid's new layout waits for the streams it asks for
    /// (adaptive quality: a camera made small or large opens its other
    /// stream): since when, and the camera large on screen meanwhile.
    /// The old layout stays until every camera's first picture from its
    /// new stream is there, so no cell shows the other stream's picture.
    layout_wait: Option<(Instant, Option<usize>)>,
    /// Each camera's playback measured ("Show extended info").
    pub live: std::collections::HashMap<usize, super::live_info::LiveMeter>,
    /// In the grid, only the cameras recording now (`recording`, kept by
    /// `sequence_tick`).
    pub recording_only: bool,
    /// Its grids as the user arranged them, by location shown ("" for
    /// every location) (`Settings::sequence_grids`).
    pub arrangements: std::collections::HashMap<String, crate::settings::GridArrangement>,
    /// Surveillance: the sequence is only this many seconds up to its last
    /// recording's end (`Settings::surveillance_windows`); none: all of it.
    pub window: Option<f64>,
    /// Surveillance: where that time frame ends; none: at the last
    /// recording's end (`surveillance_frame.rs`, moved on the overview strip
    /// or from the calendar).
    pub window_end: Option<f64>,
    /// The frame held on the overview strip: the pointer's time minus the
    /// frame's end when it was grabbed.
    pub frame_held: Option<f64>,
    /// What of the frame is held: all of it, or an edge (`frame_held` is
    /// then the other edge, which stays).
    pub frame_grip: super::surveillance_frame::Grip,
    /// The overview strip's own view, when its days would be too narrow.
    pub strip: super::surveillance_frame::StripView,
    /// The frame moved: what was read for clips outside it is let go once
    /// it is let go of (`sequence_frame_tick`).
    pub frame_moved: bool,
    /// The recordings' coverage for the overview strip and the days with
    /// recordings, worked out once per model (by its address).
    pub overview: Option<std::rc::Rc<super::surveillance_frame::Overview>>,
    /// New recordings came in (a cameras' folder's sequence made again):
    /// the frame, the view and the overview glide to their new places.
    pub refresh_glide: Option<super::surveillance_frame::RefreshGlide>,
    /// The calendar open over the timeline.
    pub calendar: Option<super::surveillance_frame::Calendar>,
    /// Each camera's zoom (`picture_zoom.rs`), through all its clips.
    pub zooms: std::collections::HashMap<usize, super::picture_zoom::Zoom>,
    /// The clips' badges, worked out once per settings generation and model.
    clip_badges: Option<(u64, usize, ClipBadges)>,
    recording: Vec<usize>,
    tiles: Vec<Tile>,
    /// The grid's cameras while it is off: paused, with their pictures, so
    /// turning it back on shows them at once (dropped after [`PARKED_FOR`]).
    parked: Vec<(Tile, Instant)>,
    /// The clip the picture goes to next (another camera's), opened ahead
    /// in a player of its own, paused at its start (see [`OPEN_AHEAD`]).
    ahead: Option<Tile>,
    wake: Option<Wake>,
    /// The streams playing (surveillance cameras with two).
    quality: crate::settings::StreamQuality,
    /// `Settings::adaptive_low_cells`, as last applied.
    low_cells: u32,
    /// Whether any recording has a second stream to choose.
    pub two_streams: bool,
}

#[derive(Clone, Copy)]
struct Clock {
    at: f64,
    since: Instant,
    paused: bool,
    speed: f64,
}

impl Clock {
    fn position(&self) -> f64 {
        if self.paused { self.at } else { self.at + self.since.elapsed().as_secs_f64() * self.speed }
    }

    fn set(&mut self, at: f64) {
        self.at = at;
        self.since = Instant::now();
    }
}

impl SequencePlayback {
    /// Pages the view to `t` if it is outside, unless the view is being
    /// scrubbed or was moved by hand and `follow` says to leave it yet
    /// (`jump`: the playhead was sent there). Whether it moved.
    fn page_to(&mut self, t: f64, follow: crate::settings::TimelineFollow, jump: bool) -> bool {
        use crate::settings::TimelineFollow as F;
        self.followed = Some(t);
        if self.scrub.is_some() {
            return false;
        }
        if self.frame_follows(t) {
            return true;
        }
        let stays = match follow {
            F::Soon => self.panned.is_some_and(|p| p.elapsed() < Duration::from_secs(4)),
            F::AfterJump if jump => {
                self.panned = None;
                false
            }
            F::AfterJump => self.panned.is_some(),
            F::OnlyJumps => !jump,
        };
        if stays {
            return false;
        }
        let (a, b) = self.view;
        if a <= t && t <= b {
            return false;
        }
        let span = b - a;
        self.view = self.clamp_view((t - span * 0.1, t + span * 0.9));
        true
    }

    /// The lanes' width (from the last layout).
    pub(super) fn view_width(&self) -> Pixels {
        self.lanes.get().size.width
    }

    /// Lets go of what was read for files with no clip in `from..to`
    /// (pictures and sound envelopes of the lanes; players are opened only
    /// at the playhead anyway).
    /// The files looked at now, most wanted first: each camera's clip at
    /// the playhead, then the clips in the timeline's view, nearest the
    /// playhead first.
    pub(super) fn looked_at(&self, at: f64) -> Vec<std::path::PathBuf> {
        let (lo, hi) = self.view;
        let mut clips: Vec<(f64, &std::path::Path)> = self
            .model
            .tracks
            .iter()
            .flat_map(|t| &t.clips)
            .filter(|c| c.start < hi && c.end() > lo)
            .map(|c| {
                let away = if (c.start..=c.end()).contains(&at) {
                    -1.0
                } else {
                    (c.start - at).abs().min((c.end() - at).abs())
                };
                (away, c.path.as_path())
            })
            .collect();
        clips.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut seen = std::collections::HashSet::new();
        clips.into_iter().filter(|(_, p)| seen.insert(*p)).map(|(_, p)| p.to_path_buf()).collect()
    }

    pub(super) fn let_go_outside(&mut self, from: f64, to: f64) {
        let model = self.model.clone();
        let keep: std::collections::HashSet<&std::path::Path> = model
            .tracks
            .iter()
            .flat_map(|t| &t.clips)
            .filter(|c| c.start < to && c.end() > from)
            .map(|c| c.path.as_path())
            .collect();
        self.thumbs.keep_only(&keep);
        self.waves.keep_only(&keep);
    }

    /// The playhead left the surveillance time frame (playing on past its
    /// end, a jump to the next recording): the frame pages along, as the
    /// view does. Not while the frame is held.
    fn frame_follows(&mut self, t: f64) -> bool {
        let Some((from, to)) = self.frame().filter(|_| self.frame_held.is_none()) else { return false };
        if (from..=to).contains(&t) {
            return false;
        }
        let span = to - from;
        self.set_frame_end(t + span * 0.9);
        self.view = self.fit_all();
        true
    }

    fn new(model: Sequence, skip_gaps: bool) -> Self {
        let cameras = model.cameras();
        let active = cameras.iter().position(|c| c.video.is_some()).unwrap_or(0);
        let audio = model.reference_camera(&cameras).map_or(AudioSource::FollowVideo, AudioSource::Camera);
        let mut playback = Self {
            model: Arc::new(model),
            cameras,
            active,
            shown: None,
            audio,
            key: String::new(),
            source: None,
            fixed_markers: Vec::new(),
            program: Default::default(),
            slides: Default::default(),
            tall: false,
            picking_target: None,
            location: None,
            rows: Vec::new(),
            track_order: Vec::new(),
            track_held: None,
            track_moved: None,
            names_bounds: Rc::new(Cell::new(Bounds::default())),
            content_only: false,
            rows_most: LANES_MAX_H,
            lane_wheel: 0.,
            audio_player: None,
            video: Lane::default(),
            sound: Lane::blind(),
            clock: Clock { at: 0.0, since: Instant::now(), paused: false, speed: 1.0 },
            last_correction: Instant::now(),
            jumped: Instant::now(),
            picture_wait: None,
            picture_lead: 0.0,
            lead: 0.0,
            skip_gaps,
            view: (0.0, 1.0),
            followed: None,
            panned: None,
            lanes: Rc::new(Cell::new(Bounds::default())),
            pixel_scale: Rc::new(Cell::new(1.)),
            scrub: None,
            bar_drag: None,
            hover_marker: None,
            hover_x: None,
            hover_y: 0.0,
            lane_scroll: 0.0,
            vbar_drag: None,
            pan: None,
            gliding: None,
            legend_bounds: Default::default(),
            legend_held: None,
            legend_slides: Default::default(),
            hold: None,
            backward: false,
            thumbs: Thumbs::default(),
            waves: Waves::default(),
            asked_made: Default::default(),
            pointer_camera: None,
            grid: false,
            focus: false,
            layout_wait: None,
            live: std::collections::HashMap::new(),
            recording_only: false,
            arrangements: Default::default(),
            window: None,
            window_end: None,
            frame_held: None,
            frame_grip: Default::default(),
            strip: Default::default(),
            frame_moved: false,
            overview: None,
            refresh_glide: None,
            calendar: None,
            zooms: std::collections::HashMap::new(),
            clip_badges: None,
            row_channels: Vec::new(),
            opened: Vec::new(),
            channels: Default::default(),
            channels_inbox: Default::default(),
            channels_asked: Default::default(),
            microphones: Vec::new(),
            listen: None,
            channel_waves: ChannelWaves::default(),
            recording: Vec::new(),
            tiles: Vec::new(),
            parked: Vec::new(),
            ahead: None,
            wake: None,
            quality: Default::default(),
            low_cells: 4,
            two_streams: false,
        };
        playback.two_streams =
            playback.model.tracks.iter().filter(|t| t.video).flat_map(|t| t.clips.first()).any(|c| {
                crate::engine::audio_alignment::stream_variant(&c.path, true)
                    .or_else(|| crate::engine::audio_alignment::stream_variant(&c.path, false))
                    .is_some()
            });
        playback.view = playback.fit_all();
        playback.set_rows();
        playback
    }

    /// Plays the streams `quality` asks for from the next jump on.
    fn set_quality(&mut self, quality: StreamQuality, low_cells: u32) {
        self.quality = quality;
        self.low_cells = low_cells;
        self.video.low = self.low_for(self.shown);
        for i in 0..self.tiles.len() {
            self.tiles[i].lane.low = self.low_for(Some(self.tiles[i].camera));
        }
    }

    /// Whether the main player (`main`) or a grid tile plays the smaller
    /// stream. Adaptive (AQ): cameras of equal cells alike, the smaller
    /// stream from `low_cells` cells on; with one camera large, it the main
    /// stream and the small ones the smaller; one camera alone the main.
    /// The camera the main picture shows.
    pub(super) fn shown_camera(&self) -> Option<usize> {
        self.shown
    }

    /// The camera the grid's layout makes large (focus key): asked for.
    fn large_target(&self) -> Option<usize> {
        (self.grid && self.focus).then_some(self.active)
    }

    /// The camera the grid shows large now: the one asked for, or while
    /// its streams open, the one before (`layout_wait`).
    fn large_shown(&self) -> Option<usize> {
        match self.layout_wait {
            Some((_, large)) => large,
            None => self.large_target(),
        }
    }

    fn low_for(&self, camera: Option<usize>) -> bool {
        match self.quality {
            StreamQuality::High => false,
            StreamQuality::Low => true,
            StreamQuality::Grid if !self.grid => false,
            // Zoomed in: its main stream's detail.
            StreamQuality::Grid if camera.is_some_and(|c| self.zooms.get(&c).is_some_and(|z| z.zoomed())) => false,
            StreamQuality::Grid => {
                let (cameras, arranged) = self.grid_layout();
                // The chosen camera large: it the main stream, the small
                // ones the smaller, whichever player has each (the chosen
                // one is often a grid tile's: the focus key over another
                // camera chooses it; deciding by player gave the large one
                // the smaller stream). Only while it is on screen with
                // others: a camera alone fills the screen.
                if self.focus && cameras.len() > 1 && cameras.contains(&self.active) {
                    return camera != Some(self.active);
                }
                let cells = arranged.map_or(cameras.len(), |a| a.cols as usize * a.rows as usize);
                cells >= self.low_cells.max(1) as usize
            }
        }
    }

    /// Whether some player plays another stream than the quality asks for now.
    fn quality_differs(&self, quality: StreamQuality, low_cells: u32) -> bool {
        if !self.two_streams {
            return false;
        }
        if self.quality != quality || self.low_cells != low_cells {
            return true;
        }
        self.video.low != self.low_for(self.shown)
            || self.tiles.iter().any(|t| t.lane.low != self.low_for(Some(t.camera)))
    }

    fn video_track_of(&self, camera: usize) -> Option<usize> {
        self.cameras.get(camera)?.video
    }

    pub(super) fn camera_track(camera: &Camera) -> Option<usize> {
        camera.video.or(camera.audio)
    }

    /// The cameras in the grid, in order: those with pictures.
    /// The grid's cameras: those with pictures, or with "only recording"
    /// those of them recording now (the chosen camera alone when none is).
    /// A surveillance cameras' sequence (laid out by their clocks), not one
    /// synchronized by sound.
    /// Whether the sequence may be made a time frame of it (its length
    /// chosen, moved along an overview strip): surveillance cameras, and
    /// any sequence longer than a day (events over several days).
    pub(super) fn offers_time_frame(&self) -> bool {
        self.surveillance() || self.model.duration() - self.first_start() > DAY
    }

    pub(super) fn surveillance(&self) -> bool {
        self.model.wall_clock.is_some() && self.model.reference.is_none()
    }

    /// The pictures and sound of `range` for an export, from the program
    /// (`program`, its cuts) or as played (the chosen camera where it
    /// records, else the first shown camera recording), the sound from the
    /// camera heard (or each picture's own, when the sound follows it).
    /// Times on the output count from the range's start.
    pub(super) fn export_pieces(
        &self,
        (from, to): (f64, f64),
        program: bool,
    ) -> (Vec<crate::engine::export::VideoPiece>, Vec<crate::engine::export::AudioPiece>) {
        use crate::engine::export::{AudioPiece, VideoPiece};
        let shown: Vec<usize> = (0..self.cameras.len()).filter(|&i| self.shows(i)).collect();
        let picture_at = |t: f64| -> Option<usize> {
            if program {
                return super::program::camera_at(&self.program.cuts, t);
            }
            let records = |i: usize| self.video_track_of(i).and_then(|tr| self.model.clip_at(tr, t)).is_some();
            if self.shows(self.active) && records(self.active) {
                return Some(self.active);
            }
            self.rows.iter().copied().find(|&i| self.cameras[i].video.is_some() && records(i))
        };
        let fixed_sound = match self.audio {
            AudioSource::Camera(i) => Some(i),
            AudioSource::FollowVideo => None,
        };
        // Every moment something may change: clip ends of the shown
        // cameras, the program's cuts.
        let mut edges = vec![from, to];
        for &i in &shown {
            let camera = &self.cameras[i];
            for track in [camera.video, camera.audio].into_iter().flatten() {
                for clip in &self.model.tracks[track].clips {
                    edges.extend([clip.start, clip.end()]);
                }
            }
        }
        if program {
            edges.extend(self.program.cuts.iter().map(|c| c.at));
        }
        edges.retain(|&e| e >= from && e <= to);
        edges.sort_by(f64::total_cmp);
        edges.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
        let (mut video, mut audio): (Vec<VideoPiece>, Vec<AudioPiece>) = (Vec::new(), Vec::new());
        for pair in edges.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let mid = (a + b) / 2.0;
            let camera = picture_at(mid);
            if let Some(track) = camera.and_then(|c| self.video_track_of(c))
                && let Some(clip) = self.model.clip_at(track, mid).map(|k| &self.model.tracks[track].clips[k])
            {
                let piece = VideoPiece {
                    path: clip.path.clone(),
                    at: a - from,
                    from: clip.file_time(a),
                    length: b - a,
                    lut: crate::engine::color::thumbnail_lut_file(&clip.path),
                };
                match video.last_mut() {
                    Some(last)
                        if last.path == piece.path
                            && (last.at + last.length - piece.at).abs() < 1e-4
                            && (last.from + last.length - piece.from).abs() < 1e-3 =>
                    {
                        last.length += piece.length
                    }
                    _ => video.push(piece),
                }
            }
            let sound = fixed_sound.or(camera);
            let clip = sound.and_then(|c| {
                let camera = self.cameras.get(c)?;
                [camera.audio, camera.video].into_iter().flatten().find_map(|track| {
                    let k = self.model.clip_at(track, mid)?;
                    Some(&self.model.tracks[track].clips[k])
                })
            });
            if let Some(clip) = clip {
                let piece = AudioPiece {
                    path: clip.path.clone(),
                    at: a - from,
                    from: clip.file_time(a),
                    length: b - a,
                    stream: clip.channel.map(|c| c.stream),
                    channel: clip.channel.map(|c| c.channel),
                };
                match audio.last_mut() {
                    Some(last)
                        if last.path == piece.path
                            && last.stream == piece.stream
                            && last.channel == piece.channel
                            && (last.at + last.length - piece.at).abs() < 1e-4
                            && (last.from + last.length - piece.from).abs() < 1e-3 =>
                    {
                        last.length += piece.length
                    }
                    _ => audio.push(piece),
                }
            }
        }
        (video, audio)
    }

    /// Where the shown cameras' recordings begin and end.
    pub(super) fn content_range(&self) -> Option<(f64, f64)> {
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        for i in (0..self.cameras.len()).filter(|&i| self.shows(i)) {
            let camera = &self.cameras[i];
            for track in [camera.video, camera.audio].into_iter().flatten() {
                for clip in &self.model.tracks[track].clips {
                    lo = lo.min(clip.start);
                    hi = hi.max(clip.end());
                }
            }
        }
        (hi > lo).then_some((lo, hi))
    }

    /// Whether camera `i` is shown (at the location chosen).
    fn shows(&self, i: usize) -> bool {
        let Some(camera) = self.cameras.get(i) else { return false };
        match self.location.as_deref() {
            None => true,
            Some(crate::sequence::OTHER_LOCATION) => camera.location.is_none(),
            Some(location) => camera.location.as_deref() == Some(location),
        }
    }

    /// The rows: the cameras shown, each location's together.
    pub(super) fn set_rows(&mut self) {
        let order = self.model.location_names();
        let rank = |c: &Camera| {
            let name = c.location.as_deref().unwrap_or(crate::sequence::OTHER_LOCATION);
            order.iter().position(|o| o == name).unwrap_or(order.len())
        };
        let mut cameras: Vec<usize> = (0..self.cameras.len()).filter(|&i| self.shows(i)).collect();
        // By location, then in the user's order (tracks not in it after, as
        // they come).
        let placed = |c: &Camera| self.track_order.iter().position(|n| *n == c.name).unwrap_or(usize::MAX);
        cameras.sort_by_key(|&i| (rank(&self.cameras[i]), placed(&self.cameras[i])));
        let (mut rows, mut channels) = (Vec::new(), Vec::new());
        for i in cameras {
            rows.push(i);
            channels.push(None);
            if self.opened.contains(&self.cameras[i].name) {
                for channel in self.channels.get(&i).into_iter().flatten() {
                    rows.push(i);
                    channels.push(Some(channel.clone()));
                }
            }
        }
        self.rows = rows;
        self.row_channels = channels;
    }

    /// The channel row `row` shows, if it is one.
    pub(super) fn row_channel(&self, row: usize) -> Option<&ChannelRow> {
        self.row_channels.get(row).and_then(Option::as_ref)
    }

    /// Whether `channel` of camera `camera` is marked "Microphone channel".
    pub(super) fn is_microphone(&self, camera: usize, channel: AudioChannel) -> bool {
        let name = &self.cameras[camera].name;
        self.microphones.iter().any(|(n, c)| n == name && *c == channel)
    }

    /// The camera in row `row` (a channel row's too).
    fn row_camera(&self, row: usize) -> Option<usize> {
        self.rows.get(row).copied()
    }

    /// The row camera `camera` is in.
    fn camera_row(&self, camera: usize) -> Option<usize> {
        self.rows.iter().position(|&c| c == camera)
    }

    /// Where a new location starts among the rows (each location's first row
    /// but the first), when every camera is shown.
    fn location_breaks(&self) -> Vec<usize> {
        if self.location.is_some() || self.model.location_names().is_empty() {
            return Vec::new();
        }
        let at = |row: usize| self.cameras[self.rows[row]].location.clone();
        (1..self.rows.len()).filter(|&row| at(row) != at(row - 1)).collect()
    }

    /// The camera holding the sound to hear at the location shown: its own
    /// reference's, or the sequence's.
    fn reference_camera_here(&self) -> Option<usize> {
        let reference = self.model.reference_at(self.location.as_deref())?;
        let holds = |track: Option<usize>| {
            track.is_some_and(|t| self.model.tracks[t].clips.iter().any(|c| &c.path == reference))
        };
        (0..self.cameras.len())
            .find(|&i| self.shows(i) && (holds(self.cameras[i].audio) || holds(self.cameras[i].video)))
    }

    /// The grid as arranged for the location shown, if the user did.
    fn arrangement(&self) -> Option<&crate::settings::GridArrangement> {
        self.arrangements.get(self.location.as_deref().unwrap_or(""))
    }

    /// The grid's cameras in their order, and, as the user arranged it,
    /// the cell each is in (not while only the cameras recording show:
    /// they keep the arranged order, closed up).
    fn grid_layout(&self) -> (Vec<usize>, Option<super::picture::Arranged>) {
        if let Some(arranged) = self.arrangement() {
            let mut cameras: Vec<usize> = Vec::new();
            let mut slots = [0u8; super::picture::ARRANGED_MAX];
            let cells = arranged.cols as usize * arranged.rows as usize;
            for (cell, name) in arranged.cells.iter().enumerate().take(cells) {
                let Some(name) = name else { continue };
                let found = (0..self.cameras.len())
                    .find(|&i| self.cameras[i].name == *name && self.cameras[i].video.is_some() && self.shows(i));
                if let Some(i) = found.filter(|i| !cameras.contains(i))
                    && cameras.len() < super::picture::ARRANGED_MAX
                {
                    slots[cameras.len()] = cell as u8;
                    cameras.push(i);
                }
            }
            if self.recording_only {
                let now: Vec<usize> = cameras.into_iter().filter(|c| self.recording.contains(c)).collect();
                return (if now.is_empty() { vec![self.active] } else { now }, None);
            }
            if !cameras.is_empty() {
                let shape = super::picture::Arranged { cols: arranged.cols, rows: arranged.rows, slots };
                return (cameras, Some(shape));
            }
        }
        (self.automatic_grid_cameras(), None)
    }

    pub(super) fn grid_cameras(&self) -> Vec<usize> {
        self.grid_layout().0
    }

    /// The grid's cameras as NAVP lays it out by itself: in the tracks'
    /// order.
    fn automatic_grid_cameras(&self) -> Vec<usize> {
        let mut in_order: Vec<usize> = Vec::new();
        for &i in &self.rows {
            if !in_order.contains(&i) {
                in_order.push(i);
            }
        }
        let all = in_order.into_iter().filter(|&i| self.cameras[i].video.is_some() && self.shows(i));
        if self.recording_only {
            let now: Vec<usize> = all.filter(|c| self.recording.contains(c)).take(GRID_MAX).collect();
            return if now.is_empty() { vec![self.active] } else { now };
        }
        all.take(GRID_MAX).collect()
    }

    /// Whether there is more than one camera with pictures to show at once.
    fn has_grid(&self) -> bool {
        self.cameras.iter().enumerate().filter(|(i, c)| c.video.is_some() && self.shows(*i)).count() > 1
    }

    /// The cameras with pictures that record at `t`, or within a second of
    /// it (a camera's next clip a moment after its last doesn't leave the
    /// grid for that moment).
    fn recording_at(&self, t: f64) -> Vec<usize> {
        self.cameras
            .iter()
            .enumerate()
            .filter(|(i, c)| {
                self.shows(*i)
                    && c.video.and_then(|track| self.model.tracks.get(track)).is_some_and(|track| {
                        track.clips.iter().any(|clip| clip.start <= t + 1.0 && clip.end() >= t - 1.0)
                    })
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// The camera to show at `t`: the chosen one if it records then,
    /// otherwise the first that does, otherwise the chosen one. In the grid,
    /// the main player keeps the camera it has: every camera has a cell and
    /// a player of its own, and choosing one moves no picture.
    fn camera_at(&self, t: f64) -> usize {
        if self.grid {
            return self.shown.unwrap_or(self.active);
        }
        let records = |c: &Camera| Self::camera_track(c).and_then(|track| self.model.clip_at(track, t)).is_some();
        if self.cameras.get(self.active).is_some_and(records) {
            return self.active;
        }
        (0..self.cameras.len())
            .find(|&i| self.shows(i) && self.cameras[i].video.is_some() && records(&self.cameras[i]))
            .unwrap_or(self.active)
    }

    /// The track the sound plays from, when it needs a player of its own:
    /// not while its camera is in the main player, which has it. In the
    /// grid, the sound following the picture is the chosen camera's.
    fn sound_track(&self) -> Option<usize> {
        let source = match self.audio {
            AudioSource::Camera(i) => i,
            AudioSource::FollowVideo if self.grid => self.active,
            // The main player came from the grid, without sound.
            AudioSource::FollowVideo if self.video.silent => self.shown?,
            AudioSource::FollowVideo => return None,
        };
        // The picture's player plays its sound, unless one channel of it is heard alone.
        if self.shown == Some(source) && !self.video.silent && self.listen.is_none() {
            return None;
        }
        self.cameras.get(source).and_then(|c| c.audio.or(c.video))
    }

    /// Takes the sound from `source`, only its `channel` if one (a camera's).
    fn set_audio(&mut self, source: AudioSource, channel: Option<AudioChannel>) {
        let channel = channel.filter(|_| matches!(source, AudioSource::Camera(_)));
        self.audio = source;
        self.listen = channel;
        if self.sound.channel != channel {
            // Opened again with the channel (or without).
            self.sound.channel = channel;
            self.sound.loaded = None;
            self.sound.armed = None;
        }
    }

    /// Whether the sound may need a player of its own.
    fn separate_sound(&self) -> bool {
        self.audio != AudioSource::FollowVideo || self.grid || self.video.silent
    }

    /// Tracks whose recordings keep the sequence going: every camera's, and the sound's.
    fn playing_tracks(&self) -> Vec<usize> {
        let shown = || self.cameras.iter().enumerate().filter(|(i, _)| self.shows(*i)).map(|(_, c)| c);
        let mut tracks: Vec<usize> = shown().filter_map(|c| c.video).collect();
        if tracks.is_empty() {
            tracks.extend(shown().filter_map(Self::camera_track));
        }
        tracks.extend(self.sound_track());
        tracks
    }

    /// The range the timeline can show: whole days for a dated sequence, so
    /// a recording at 9:45 sits at 9:45 with the empty morning before it.
    pub(super) fn bounds(&self) -> (f64, f64) {
        let end = self.model.duration().max(1.0);
        if let Some((from, to)) = self.frame() {
            // Up to the latest recording: a little room after it.
            let margin = if self.window_end.is_none() { ((end - from) * 0.02).max(1.0) } else { 0.0 };
            return (from, to + margin);
        }
        if self.content_only {
            let start = self.start();
            let margin = ((end - start) * 0.02).max(1.0);
            return (start - margin, end.max(start + 10.0) + margin);
        }
        match self.model.wall_clock {
            Some(w) => {
                let midnight = -((w as f64).rem_euclid(DAY));
                let last = midnight + ((end - midnight) / DAY).ceil().max(1.0) * DAY;
                (midnight, last)
            }
            None => (0.0, end),
        }
    }

    /// Where the first recording starts (in the time frame, when there is one).
    pub(super) fn start(&self) -> f64 {
        let start = self.first_start();
        self.window_start().map_or(start, |from| start.max(from))
    }

    /// Where the first recording of all starts.
    pub(super) fn first_start(&self) -> f64 {
        let start = self.model.tracks.iter().flat_map(|t| t.clips.first()).map(|c| c.start).fold(f64::MAX, f64::min);
        if start == f64::MAX { 0.0 } else { start }
    }

    /// Where the sequence starts when it is only a stretch of time
    /// (`window` long, see `frame`).
    fn window_start(&self) -> Option<f64> {
        self.frame().map(|(from, _)| from)
    }

    pub(super) fn fit_all(&self) -> (f64, f64) {
        let start = self.start();
        let end = self.model.duration().max(start + 10.0);
        let margin = (end - start) * 0.02;
        self.clamp_view((start - margin, end + margin))
    }

    fn fit_day(&self, t: f64) -> (f64, f64) {
        let (lo, _) = self.bounds();
        let day = lo + ((t - lo) / DAY).floor() * DAY;
        self.clamp_view((day, day + DAY))
    }

    pub(super) fn clamp_view(&self, (a, b): (f64, f64)) -> (f64, f64) {
        let (lo, hi) = self.bounds();
        let span = (b - a).clamp(5.0_f64.min(hi - lo), hi - lo);
        // (Rounding may leave hi - span a hair below lo.)
        let a = a.clamp(lo, (hi - span).max(lo));
        (a, a + span)
    }

    /// The camera whose sound plays: the one picked, or following the
    /// picture, the one shown (in the grid, the chosen one).
    pub(super) fn heard(&self) -> Option<usize> {
        match self.audio {
            AudioSource::Camera(i) => Some(i),
            AudioSource::FollowVideo if self.grid => Some(self.active),
            AudioSource::FollowVideo => self.shown,
        }
    }

    /// The timeline position: the sound's player leads, then the picture's,
    /// then a clip still opening, then the clock.
    fn position(&self, video: &Player) -> f64 {
        if self.backward {
            return self.clock.position();
        }
        // A sound just opened is the one to be brought in step, not the
        // pictures: they lead until it is steady.
        let audio = self.audio_player.as_ref().filter(|_| self.sound.steady() || self.video.loaded.is_none());
        audio
            .and_then(|player| self.sound.position(&self.model, player))
            .or_else(|| self.video.position(&self.model, video))
            .or_else(|| self.sound.pending.or(self.video.pending).map(|(t, _)| t))
            .unwrap_or_else(|| self.clock.position())
    }
}

/// A Resolve clip color as NAVP writes its name.
pub(super) fn clip_color(name: &str) -> Option<u32> {
    Some(match name {
        "Orange" => 0xe8803a,
        "Apricot" => 0xf4a95a,
        "Yellow" => 0xe2c13a,
        "Lime" => 0x9ccc3c,
        "Olive" => 0x6f8f2f,
        "Green" => 0x3fa34d,
        "Teal" => 0x2fa39a,
        "Navy" => 0x2f4f8f,
        "Blue" => 0x3d7fd6,
        "Purple" => 0x8a4fd0,
        "Violet" => 0xb05cd6,
        "Pink" => 0xe05c9e,
        "Tan" => 0xc8a27a,
        "Beige" => 0xd8c8a8,
        "Brown" => 0x8b5a2b,
        "Chocolate" => 0x7a4a2a,
        "Red" => 0xe04848,
        "Cyan" => 0x3cc8d8,
        "Magenta" => 0xd84cc8,
        "White" => 0xe8e8e8,
        "Black" => 0x303030,
        // Resolve's marker colors besides those above.
        "Fuchsia" => 0xd94fd9,
        "Rose" => 0xee8aa8,
        "Lavender" => 0xa79be0,
        "Sky" => 0x8ccdf0,
        "Mint" => 0x6fd6ad,
        "Lemon" => 0xe8e06a,
        "Sand" => 0xc9a86a,
        "Cocoa" => 0x8a6a4f,
        "Cream" => 0xeee2c6,
        _ => return None,
    })
}

/// What a marker color means, for its tooltip (NAVP's surveillance export).
fn marker_meaning(color: &str) -> &'static str {
    match color {
        "Red" => "a person",
        "Blue" => "a vehicle",
        "Green" => "an animal",
        "Yellow" => "motion",
        _ => "an event",
    }
}

/// A clip moving to where a synchronization placed it: where it was drawn
/// before (its start, and its row if it changes), and when the move starts.
struct Slide {
    from: f64,
    from_row: Option<usize>,
    begin: Instant,
}

/// A clip's drift moves its ends by half a frame or more: worth a mark.
fn drift_shows(clip: &Clip, fps: f64) -> bool {
    clip.drift.is_some_and(|(_, error)| error.abs() >= 0.5 / fps.max(1.0))
}

/// What the hover card says about a clip: its file, how it was placed (when
/// not every clip was placed so: `one_way`), its clock's drift. `true`:
/// worth a warning color.
fn clip_lines(clip: &Clip, fps: f64, one_way: bool) -> Vec<(String, bool)> {
    let mut lines = vec![(clip.name.clone(), false)];
    if one_way && clip.timing.as_deref() != Some("audio") {
        return lines;
    }
    let placed = match clip.timing.as_deref() {
        Some("audio") => match clip.confidence {
            Some(c) => format!("Placed by its sound · match {:.0}%", c * 100.0),
            None => "Placed by its sound".to_owned(),
        },
        Some("recording_timestamp") => "Placed by its recording time (approximately)".to_owned(),
        Some("file_name_time") => "Placed by the time in its name".to_owned(),
        Some("island") => match clip.island {
            Some(n) => format!("Synchronized only with island {n}"),
            None => "Synchronized only with its island".to_owned(),
        },
        Some("unmatched") => "Not synchronized".to_owned(),
        Some("camera_clock") => "Not synchronized · in order by its camera's clock".to_owned(),
        _ => return lines,
    };
    lines.push((placed, matches!(clip.timing.as_deref(), Some("unmatched") | Some("camera_clock"))));
    if let Some((ppm, error)) = clip.drift {
        let shows = drift_shows(clip, fps);
        lines.push((format!("Clock drift {ppm:+.1} ppm"), shows));
        let frames = error.abs() * fps;
        lines.push((format!("Its ends {:.0} ms off ({frames:.1} frames)", error.abs() * 1000.0), shows));
    }
    lines
}

/// The row (camera) each clip of `model` is drawn in.
fn clip_rows(seq: &SequencePlayback) -> std::collections::HashMap<PathBuf, usize> {
    let model = &seq.model;
    seq.rows
        .iter()
        .enumerate()
        .filter(|(row, _)| seq.row_channel(*row).is_none())
        .filter_map(|(row, &camera)| Some((row, SequencePlayback::camera_track(&seq.cameras[camera])?)))
        .flat_map(|(row, track)| model.tracks[track].clips.iter().map(move |clip| (clip.path.clone(), row)))
        .collect()
}

/// A picture in a video clip's lane: its row, the clip's extent and the
/// picture's (x, width), all in lane pixels.
struct LaneTile {
    row: usize,
    clip: (f32, f32),
    /// How much of the clip, from its start, shows pictures: while its
    /// sound is analysed, as far as that is (they appear as it goes).
    shown: f32,
    /// How far the picture has faded in (it does when it first comes).
    fade: f32,
    x: f32,
    w: f32,
    image: Arc<RenderImage>,
}

/// The time the view zooms around: a scrub's, else the playhead's.
fn scrub_or(scrub: Option<f64>, playhead: Option<f64>) -> Option<f64> {
    scrub.or(playhead)
}

/// Lanes at least this high show pictures in video clips.
const TILE_LANE: f32 = 30.;
/// The clip's color left around its pictures.
const TILE_FRAME: f32 = 3.;

/// The lanes' scroll bar's width.
const VBAR_W: f32 = 8.;
/// The strip the lanes' scroll bar takes at the right, when they don't all
/// fit: the timeline's time runs left of it.
const VBAR_GUTTER: f32 = VBAR_W + 2.;

/// The lanes' scroll bar's thumb: its top and height, for lanes `total` high
/// shown `shown` high from `top`, scrolled by `scroll`.
fn vbar_thumb(top: f32, shown: f32, total: f32, scroll: f32) -> (f32, f32) {
    let h = (shown * shown / total.max(1.)).clamp(20f32.min(shown), shown);
    let at = if total > shown { (scroll / (total - shown)).clamp(0., 1.) } else { 0. };
    (top + (shown - h) * at, h)
}

/// What `paint_lanes` draws beyond the clips where they are: clips sliding
/// (from where, row too, and how far, eased), and while a synchronization
/// analyses the recordings' sound, how far each is.
struct LaneLook {
    /// For each row, the channel it shows (an opened track's), or none.
    channels: Vec<Option<AudioChannel>>,
    /// The channels' envelopes, by file and channel.
    channel_waves: std::collections::HashMap<(PathBuf, AudioChannel), Wave>,
    /// For each row, whether it is a channel marked "Microphone channel".
    microphones: Vec<bool>,
    /// Waveforms of the upper half only (`Settings::half_waveform`).
    half_wave: bool,
    /// The synchronization colors now (Preferences), over those written.
    sync_colors: crate::engine::audio_alignment::Colors,
    /// The bottom strip of video lanes their sound's envelope takes, below
    /// the pictures (`sequence_wave_strip`), or none.
    wave_strip: f32,
    /// Rows where another location starts: a line above them.
    breaks: Vec<usize>,
    /// Pictures in video clips (tall lanes).
    tiles: Vec<LaneTile>,
    /// Sound envelopes of the files (over each file's length, in seconds).
    waves: std::collections::HashMap<PathBuf, Wave>,
    slides: std::collections::HashMap<PathBuf, (f64, Option<usize>, f32)>,
    analysed: Option<std::collections::HashMap<PathBuf, f32>>,
    /// Kinds of event not shown (`Settings::hidden_event_kinds`), and each
    /// kind's place in the legend (lower drawn over higher).
    hidden: Vec<String>,
    ranks: std::collections::HashMap<String, usize>,
    /// The location shown: its markers and the whole sequence's are drawn.
    marker_location: Option<String>,
    /// Every location shown: the locations with markers, each a row of the
    /// marker strip (the whole sequence's markers across all of them).
    marker_rows: Vec<String>,
    /// "Set sync target": the clip that a click would choose, and the one
    /// chosen, while its synchronization goes on.
    hovered: Option<PathBuf>,
    target: Option<PathBuf>,
    /// Clips with a change of their own to their picture: [`BADGE_FX`]
    /// (Picture settings), [`BADGE_LUT`] (a creative look, a color
    /// transform or exposure).
    badges: ClipBadges,
}

/// Each clip's badges by its file ([`BADGE_FX`], [`BADGE_LUT`]).
type ClipBadges = Rc<std::collections::HashMap<PathBuf, u8>>;

const BADGE_FX: u8 = 1;
const BADGE_LUT: u8 = 2;

/// How long a clip takes to slide to where a synchronization placed it.
const SLIDE: Duration = Duration::from_millis(450);

/// A synchronization by audio under way, its sequence open while it goes
/// (`live_sync_event`): the recordings by camera first, each clip showing
/// how far its sound's analysis is, then each sliding to where it was placed.
pub(super) struct LiveSync {
    /// The sequence's file.
    pub path: PathBuf,
    /// How far each recording's analysis is, 0 to 1.
    pub analysed: std::collections::HashMap<PathBuf, f32>,
    /// Each recording's sound envelope, as far as it is analysed.
    pub sound: std::collections::HashMap<PathBuf, Arc<crate::engine::waveform::Peaks>>,
    /// The clips in the order they were placed (for the slides).
    pub order: Vec<PathBuf>,
    /// The sequence was put in the playlist and opened.
    pub opened: bool,
    /// The clips are where they were placed.
    pub placed: bool,
    /// Its line in the control bar's ring of background tasks.
    pub task: super::background_tasks::TaskId,
    /// How many recordings there are, and how many were read so far.
    pub total: usize,
    pub read: usize,
    /// While the clips are being placed: how many are, of all.
    pub placing: Option<(usize, usize)>,
    /// Synchronizing again to a target in a sequence already open
    /// (`sequence_sync_to_target`): its clips keep their look meanwhile.
    pub resync: bool,
    /// Set to stop it (`sequence_stop_sync`).
    pub stop: Arc<std::sync::atomic::AtomicBool>,
    /// The clip it synchronizes to ("Set sync target"), marked while it goes.
    pub target: Option<PathBuf>,
}

impl LiveSync {
    /// What it does now, and how far it is (0 to 100): reading the
    /// recordings is the first tenth, analysing their sound most of the rest.
    pub fn doing(&self) -> (String, u8) {
        let total = self.total.max(1);
        if self.read < total {
            let n = self.read + 1;
            return (format!("Reading the recordings · {n} of {total}"), (self.read * 10 / total) as u8);
        }
        if self.placed {
            return ("Placing the clips".to_owned(), 99);
        }
        if let Some((n, of)) = self.placing.filter(|(_, of)| *of > 0) {
            return (format!("Placing the clips · {n} of {of}"), (95 + 4 * n / of) as u8);
        }
        let done = self.analysed.values().filter(|d| **d >= 1.0).count();
        if done >= total {
            return ("Placing the clips".to_owned(), 95);
        }
        let part: f32 = self.analysed.values().map(|d| d.clamp(0.0, 1.0)).sum();
        let current = self
            .analysed
            .iter()
            .find(|(_, d)| **d < 1.0)
            .and_then(|(path, _)| path.file_name())
            .map(|name| format!(" · {}", name.to_string_lossy()))
            .unwrap_or_default();
        let percent = 10.0 + 85.0 * part / total as f32;
        (format!("Analysing the sound · {} of {total}{current}", done + 1), percent as u8)
    }
}

/// Ruler steps, in seconds, from a second to a day.
const STEPS: &[f64] =
    &[1., 2., 5., 10., 15., 30., 60., 120., 300., 600., 900., 1800., 3600., 7200., 10800., 21600., 43200., 86400.];

impl PlayerView {
    /// Starts playing the sequence in `path` (a playlist item). Returns
    /// false if it could not be read, after saying why.
    pub(super) fn open_sequence(&mut self, path: &Path, paused: bool, cx: &mut Context<Self>) -> bool {
        let model = match Sequence::load(path) {
            Ok(model) => model,
            Err(err) => {
                self.close_sequence();
                self.player.stop();
                self.osd(format!("⚠ Could not read the sequence · {err:#}"), cx);
                return false;
            }
        };
        self.open_sequence_model(model, path.display().to_string(), Some(path), paused, cx)
    }

    /// Plays a sequence made here (a surveillance camera's file on its own).
    /// `key`: what the sequence's own settings are kept under (its file).
    pub(super) fn open_sequence_model(
        &mut self,
        model: Sequence,
        key: String,
        source: Option<&Path>,
        paused: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        // The user's markers: in the file if NAVP made it, else beside in NAVP's store.
        let mut model = model;
        let writable = model.navp_made && source.is_some();
        let fixed_markers = if writable { Vec::new() } else { model.markers.clone() };
        if !writable {
            model.markers.extend(self.marker_store.get(Path::new(&key)).iter().cloned());
            model.markers.sort_by(|a, b| a.start.total_cmp(&b.start));
        }
        if model.tracks.iter().all(|t| t.clips.is_empty()) {
            self.close_sequence();
            self.player.stop();
            self.osd("⚠ The sequence has no clips", cx);
            return false;
        }
        self.close_sequence();
        // Which camera each file plays as, for the cameras' settings.
        let mut files = std::collections::HashMap::new();
        for camera in model.cameras() {
            for track in [camera.video, camera.audio].into_iter().flatten() {
                for clip in &model.tracks[track].clips {
                    // A file in a later track too (an applause track) stays its camera's.
                    files
                        .entry(clip.path.clone())
                        .or_insert_with(|| crate::media_overrides::camera_key(&key, &camera.name));
                }
            }
        }
        self.media_overrides.write().set_sequence(files);
        let mut playback = SequencePlayback::new(model, self.settings.sequence_skip_gaps);
        playback.key = key;
        playback.source = source.map(Path::to_path_buf);
        playback.program.cuts = super::program::load(&playback.model.program, &playback.cameras);
        playback.fixed_markers = fixed_markers;
        let colors_to_write = writable;
        if !self.settings.sequence_audio_from_reference {
            playback.set_audio(AudioSource::FollowVideo, None);
        }
        playback.clock.paused = paused;
        playback.grid = self.settings.sequence_grid && playback.has_grid();
        playback.focus = self.settings.sequence_grid_focus;
        // Only cameras recording: as last chosen for this sequence, else as last chosen.
        playback.recording_only = self
            .settings
            .sequence_grid_recording_only_in
            .get(&playback.key)
            .copied()
            .unwrap_or(self.settings.sequence_grid_recording_only);
        playback.arrangements = self.settings.sequence_grids.get(&playback.key).cloned().unwrap_or_default();
        playback.track_order = self.settings.sequence_track_order.get(&playback.key).cloned().unwrap_or_default();
        playback.set_rows();
        if playback.offers_time_frame() {
            // As chosen for it (0: every recording); a cameras' folder's
            // sequence starts at its last two days.
            let camera_folder = source.is_some_and(|p| self.is_camera_folder_sequence(p));
            playback.window = match self.settings.surveillance_windows.get(&playback.key).copied() {
                Some(span) => Some(span).filter(|s| *s > 0.0),
                None => camera_folder.then_some(2.0 * 86_400.0),
            };
        }
        playback.content_only = if playback.surveillance() {
            self.settings.surveillance_content_only
        } else {
            self.settings.sequence_content_only
        };
        playback.view = playback.fit_all();
        playback.opened = self.settings.sequence_opened_tracks.get(&playback.key).cloned().unwrap_or_default();
        playback.microphones = self.settings.sequence_microphones.get(&playback.key).cloned().unwrap_or_default();
        playback.set_rows();
        let first = playback.start();
        playback.recording = playback.recording_at(first);
        self.end_channel_waves();
        self.sequence = Some(playback);
        self.sequence_set_audio_player(cx);
        if let Some(seq) = self.sequence.as_mut() {
            seq.shown = Some(seq.camera_at(first));
        }
        self.sequence_set_tiles(first, cx);
        self.sequence_seek(first, cx);
        if colors_to_write {
            self.sequence_colors_changed(cx);
        }
        true
    }

    /// A synchronization's event (see `LiveSync`). The first timeline (the
    /// recordings by camera) is put in the playlist after `after` and opened
    /// paused; the last one (where they were placed) is opened in its place,
    /// at the same time, and the clips slide there.
    pub(super) fn live_sync_event(
        &mut self,
        event: crate::engine::audio_alignment::SyncEvent,
        after: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::engine::audio_alignment::SyncEvent;
        let Some(live) = self.live_sync.as_mut() else { return };
        let task = live.task;
        match event {
            SyncEvent::Reading(n, total) => {
                (live.read, live.total) = (n, total);
            }
            SyncEvent::Analysing(path, done) => {
                live.read = live.total;
                live.analysed.insert(path, done);
            }
            SyncEvent::Placed(order) => live.order = order,
            SyncEvent::Placing(n, of) => {
                // Many a second: the ring's words only when they change.
                if live.placing == Some((n, of)) {
                    return;
                }
                live.placing = Some((n, of));
            }
            // The timeline so far: its clips slide to where they are now.
            SyncEvent::Rewritten if live.opened => {
                let (path, order) = (live.path.clone(), std::mem::take(&mut live.order));
                self.sequence_swap_placed(&path, &order, cx);
            }
            SyncEvent::Rewritten => {}
            SyncEvent::Sound(path, peaks) => {
                live.sound.insert(path, peaks);
            }
            SyncEvent::Written if !live.opened => {
                live.opened = true;
                let path = live.path.clone();
                let source = MediaSource::File(path.clone());
                self.enqueue_at(after, vec![source.clone()], window, cx);
                if let Some(index) = self.playlist.items.iter().rposition(|item| item.source == source) {
                    self.open_playlist_item_paused(index, window, cx);
                    if let Some(seq) = self.sequence.as_mut().filter(|seq| seq.source.as_deref() == Some(&path)) {
                        seq.tall = true;
                    }
                }
            }
            SyncEvent::Written => {
                live.placed = true;
                let (path, order) = (live.path.clone(), std::mem::take(&mut live.order));
                self.sequence_reopen_placed(&path, &order, cx);
            }
        }
        if let Some(live) = self.live_sync.as_ref() {
            let (doing, percent) = live.doing();
            self.background_tasks.set_description(task, doing);
            self.background_tasks.progress(task, percent);
        }
        cx.notify();
    }

    /// The sequence in `path` again (rewritten while it is open): at the same
    /// time and pause, its clips sliding from where they were to where they
    /// are now, one after another in `order`.
    fn sequence_reopen_placed(&mut self, path: &Path, order: &[PathBuf], cx: &mut Context<Self>) {
        /// The first clip moves at once, each next one this much later.
        const STAGGER: Duration = Duration::from_millis(90);
        /// The whole procession is never longer than this.
        const LONGEST: Duration = Duration::from_millis(1800);
        let Some(seq) = self.sequence.as_ref().filter(|seq| seq.source.as_deref() == Some(path)) else { return };
        let before: std::collections::HashMap<PathBuf, f64> =
            seq.model.tracks.iter().flat_map(|t| t.clips.iter().map(|c| (c.path.clone(), c.start))).collect();
        let rows_before = clip_rows(seq);
        let position = self.sequence_position().unwrap_or(0.0);
        let paused = self.sequence_paused();
        let tall = seq.tall;
        let location = seq.location.clone();
        if !self.open_sequence(path, paused, cx) {
            return;
        }
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.tall = tall;
        if location.as_ref().is_some_and(|l| seq.model.location_names().contains(l)) {
            seq.location = location;
            seq.set_rows();
        }
        let now = Instant::now();
        let rows_now = clip_rows(seq);
        let moved: Vec<(&PathBuf, Option<usize>)> = order
            .iter()
            .chain(before.keys().filter(|p| !order.contains(p)))
            .filter_map(|p| {
                let to = seq.model.tracks.iter().flat_map(|t| &t.clips).find(|c| &c.path == p)?.start;
                let from = *before.get(p)?;
                let row = rows_before.get(p).copied().filter(|row| rows_now.get(p) != Some(row));
                ((to - from).abs() > 1e-3 || row.is_some()).then_some((p, row))
            })
            .collect();
        let step = if moved.len() > 1 { STAGGER.min(LONGEST / moved.len() as u32) } else { STAGGER };
        for (i, (p, from_row)) in moved.into_iter().enumerate() {
            seq.slides.insert(p.clone(), Slide { from: before[p], from_row, begin: now + step * i as u32 });
        }
        // The view shows the whole timeline: the clips may go anywhere in it.
        seq.view = seq.fit_all();
        let end = seq.model.duration();
        self.sequence_seek(position.min(end), cx);
        self.sequence_slide_frames(cx);
    }

    /// The timeline so far of a synchronization placing its clips: the new
    /// model in place of the old, its players and pictures kept (reopening
    /// every few seconds would make them flicker), the clips sliding as in
    /// `sequence_reopen_placed`.
    fn sequence_swap_placed(&mut self, path: &Path, order: &[PathBuf], cx: &mut Context<Self>) {
        const STAGGER: Duration = Duration::from_millis(90);
        const LONGEST: Duration = Duration::from_millis(1200);
        let Ok(model) = Sequence::load(path) else { return };
        let position = self.sequence_position().unwrap_or(0.0);
        let Some(seq) = self.sequence.as_mut().filter(|seq| seq.source.as_deref() == Some(path)) else { return };
        let before: std::collections::HashMap<PathBuf, f64> =
            seq.model.tracks.iter().flat_map(|t| t.clips.iter().map(|c| (c.path.clone(), c.start))).collect();
        let rows_before = clip_rows(seq);
        let chosen = seq.cameras.get(seq.active).map(|c| c.name.clone());
        let cameras = model.cameras();
        seq.active = chosen
            .and_then(|name| cameras.iter().position(|c| c.name == name))
            .or_else(|| cameras.iter().position(|c| c.video.is_some()))
            .unwrap_or(0);
        if matches!(seq.audio, AudioSource::Camera(_)) {
            seq.set_audio(model.reference_camera(&cameras).map_or(AudioSource::FollowVideo, AudioSource::Camera), None);
        }
        seq.cameras = cameras;
        seq.model = Arc::new(model);
        if seq.location.as_ref().is_some_and(|l| !seq.model.location_names().contains(l)) {
            seq.location = None;
        }
        seq.set_rows();
        let now = Instant::now();
        let rows_now = clip_rows(seq);
        let moved: Vec<(&PathBuf, Option<usize>)> = order
            .iter()
            .chain(before.keys().filter(|p| !order.contains(p)))
            .filter_map(|p| {
                let to = seq.model.tracks.iter().flat_map(|t| &t.clips).find(|c| &c.path == p)?.start;
                let from = *before.get(p)?;
                let row = rows_before.get(p).copied().filter(|row| rows_now.get(p) != Some(row));
                ((to - from).abs() > 1e-3 || row.is_some()).then_some((p, row))
            })
            .collect();
        let step = if moved.len() > 1 { STAGGER.min(LONGEST / moved.len() as u32) } else { STAGGER };
        for (i, (p, from_row)) in moved.into_iter().enumerate() {
            seq.slides.insert(p.clone(), Slide { from: before[p], from_row, begin: now + step * i as u32 });
        }
        seq.view = seq.fit_all();
        let end = seq.model.duration();
        let grid = seq.grid;
        // Cameras may have changed places: the grid's tiles follow theirs.
        if grid {
            self.sequence_set_tiles(position.min(end), cx);
        }
        self.sequence_seek(position.min(end), cx);
        self.sequence_slide_frames(cx);
    }

    /// The open sequence's file was made again (a cameras' folder got new
    /// recordings): its model is swapped in place, players, the camera
    /// chosen, the view and the playhead kept.
    pub(super) fn sequence_reload_in_place(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut().filter(|seq| seq.source.as_deref() == Some(path)) else { return };
        let Ok(model) = Sequence::load(path) else { return };
        let chosen = seq.cameras.get(seq.active).map(|c| c.name.clone());
        let cameras = model.cameras();
        seq.active = chosen
            .and_then(|name| cameras.iter().position(|c| c.name == name))
            .or_else(|| cameras.iter().position(|c| c.video.is_some()))
            .unwrap_or(0);
        if let AudioSource::Camera(i) = seq.audio
            && i >= cameras.len()
        {
            seq.set_audio(AudioSource::FollowVideo, None);
        }
        let was_latest = seq.window.is_some() && seq.window_end.is_none();
        let (a, b) = seq.view;
        let end_before = seq.model.duration();
        // Where everything stood, for the glide to the new places.
        let frame_before = seq.frame();
        let strip_before = seq.overview.as_ref().map(|o| (o.lo, o.hi));
        seq.cameras = cameras;
        seq.model = Arc::new(model);
        seq.set_rows();
        // A view at the latest recordings moves on with the new ones.
        let grown = seq.model.duration() - end_before;
        let target = if was_latest && b >= end_before - 1.0 {
            seq.clamp_view((a + grown, b + grown))
        } else {
            seq.clamp_view((a, b))
        };
        let glide =
            super::surveillance_frame::RefreshGlide::new(frame_before, seq.frame(), (a, b), target, strip_before);
        seq.refresh_glide = Some(glide);
        // From where it was (the frame still stands there).
        seq.view = seq.clamp_view((a, b));
        if let Some(g) = seq.refresh_glide.as_mut() {
            g.shown = seq.view;
        }
        self.sequence_refresh_frames(cx);
        cx.notify();
    }

    /// Steps the glide after new recordings came in, once per frame.
    fn sequence_refresh_frames(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let going = this.update(cx, |view, cx| {
                    let Some(seq) = view.sequence.as_mut() else { return false };
                    let going = seq.refresh_glide_step();
                    cx.notify();
                    going
                });
                if !matches!(going, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Redraws the timeline each frame while clips slide (`sequence_reopen_placed`).
    fn sequence_slide_frames(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let sliding = this.update(cx, |view, cx| {
                    let Some(seq) = view.sequence.as_mut() else { return false };
                    let now = Instant::now();
                    seq.slides.retain(|_, slide| now < slide.begin + SLIDE);
                    cx.notify();
                    !seq.slides.is_empty()
                });
                if !matches!(sliding, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Where each sliding clip is drawn now: where it was, and how far (0 to
    /// 1, eased) it has gone towards where it is.
    fn sequence_slide_positions(
        seq: &SequencePlayback,
    ) -> std::collections::HashMap<PathBuf, (f64, Option<usize>, f32)> {
        let now = Instant::now();
        seq.slides
            .iter()
            .map(|(path, slide)| {
                let t = now.saturating_duration_since(slide.begin).as_secs_f32() / SLIDE.as_secs_f32();
                let t = t.clamp(0.0, 1.0);
                // Ease in and out.
                let eased = t * t * (3.0 - 2.0 * t);
                (path.clone(), (slide.from, slide.from_row, eased))
            })
            .collect()
    }

    /// What the synchronization making `seq` is doing, for the timeline's header.
    fn live_sync_status(&self, seq: &SequencePlayback) -> Option<String> {
        let live = self.live_sync_of(seq)?;
        (!live.placed).then(|| live.doing().0)
    }

    /// The pictures to draw in the video clips' lanes, when they are tall
    /// enough: one every picture's width along each clip, of the moment at
    /// its middle, from the files' filmstrips. Those not decoded yet come in
    /// the next frames.
    fn sequence_lane_tiles(
        &mut self,
        width: f32,
        (a, b): (f64, f64),
        lane: f32,
        scroll: f32,
        top: f32,
        cx: &mut Context<Self>,
    ) -> Vec<LaneTile> {
        let mut tiles = Vec::new();
        let mode = self.settings.lane_pictures();
        let strip = self.sequence_wave_strip(lane);
        if lane < TILE_LANE || width <= 0. || mode == LaneThumbnails::Off {
            return tiles;
        }
        let (policy, directory) = (self.settings.thumbnail_policy(), self.settings.thumbnail_cache_dir());
        let analysed = self
            .sequence
            .as_ref()
            .and_then(|seq| self.live_sync_of(seq))
            .filter(|live| !live.placed && !live.resync)
            .map(|live| live.analysed.clone());
        let ui_wake = self.player.ui_waker();
        let Some(seq) = self.sequence.as_mut() else { return tiles };
        let span = (b - a).max(1e-3);
        let scale = seq.pixel_scale.get();
        let x_of = |time: f64| pixel_x(time, (a, span), width, scale);
        let inner = lane - 6. - 2. * TILE_FRAME - strip;
        // Device pixels, for a sharp picture on screens up to twice as dense.
        let height = (inner * 2.).round() as u32;
        let (mut budget, mut freed, mut wanting) = (TILES_PER_FRAME, Vec::new(), false);
        let wake = seq.wake.clone().or_else(|| Some(ui_wake.clone()));
        seq.thumbs.frame += 1;
        for row in 0..seq.rows.len() {
            let y = top + row as f32 * lane - scroll;
            let Some(track) = seq.cameras[seq.rows[row]].video.filter(|_| seq.row_channel(row).is_none()) else {
                continue;
            };
            if y + lane < top || y > top + seq.rows_most {
                continue;
            }
            for clip in &seq.model.tracks[track].clips {
                if clip.start > b || clip.end() < a || seq.slides.contains_key(&clip.path) {
                    continue;
                }
                let (x0, x1) = (x_of(clip.start), x_of(clip.end()));
                // No room for a picture (a day of surveillance clips): none
                // asked for, nor read, nor made. A fixed width: clips
                // narrower than a picture show part of one (it is cut to the
                // clip), however tall the lanes.
                if x1 - x0 < TILE_MIN_CLIP {
                    continue;
                }
                let shown = analysed.as_ref().map_or(1., |done| done.get(&clip.path).copied().unwrap_or(0.));
                if shown <= 0. {
                    continue;
                }
                // The pictures' shape, as the file's say (16:9 until one is read).
                let shape = seq.thumbs.shapes.get(&clip.path).copied().unwrap_or(16. / 9.);
                // Whole pixels wide, so pictures along a clip don't shimmer.
                let w = ((inner * shape * scale).round() / scale).max(1.);
                // Measured from the clip's start, which moves by whole pixels
                // with the rest: the same place in the clip is the same
                // moment however it scrolls (from the view's start, pixel
                // rounding moved it across a picture's border and back).
                let time_at = |x: f32| {
                    clip.file_time((clip.start + ((x - x0) / width) as f64 * span).clamp(clip.start, clip.end()))
                };
                // The places: (left edge, the moment wanted).
                let mut places: Vec<(f32, f64)> = Vec::new();
                let narrow = x1 - x0 < w;
                match mode {
                    // Narrower than a picture: one, its middle on the clip's.
                    _ if narrow && !matches!(mode, LaneThumbnails::Off | LaneThumbnails::Waveform) => {
                        let middle = (x0 + x1) / 2.;
                        places.push((middle - w / 2., time_at(middle)));
                    }
                    LaneThumbnails::Off | LaneThumbnails::Waveform => {}
                    LaneThumbnails::ClipEnds | LaneThumbnails::VisibleEnds => {
                        let (from, to) =
                            if mode == LaneThumbnails::VisibleEnds { (x0.max(0.), x1.min(width)) } else { (x0, x1) };
                        // The very first and last pictures of the clip (or
                        // of the part in view).
                        let (first, last) = if mode == LaneThumbnails::VisibleEnds {
                            (time_at(from), time_at(to))
                        } else {
                            (clip.file_time(clip.start), clip.file_time(clip.end()))
                        };
                        if to - from >= 2. * w {
                            places.push((from, first));
                            places.push((to - w, last));
                        } else if from > x0 && to >= x1 {
                            // Room for one, and only the clip's end is its
                            // own (its start is out of view, as it leaves on
                            // the left): the end's picture, not the edge's.
                            places.push((to - w, last));
                        } else {
                            places.push((from, first));
                        }
                    }
                    LaneThumbnails::Along => {
                        let mut k = ((0. - x0) / w).floor().max(0.) as usize;
                        loop {
                            let x = x0 + k as f32 * w;
                            if x >= x1.min(width) {
                                break;
                            }
                            places.push((x, time_at(x + w / 2.)));
                            k += 1;
                        }
                    }
                }
                for (x, at) in places {
                    if x + w <= 0. || x >= width || tiles.len() >= 600 {
                        continue;
                    }
                    // Any picture within the place will do.
                    let range = (time_at(x).min(at), time_at(x + w).max(at));
                    let got = seq.thumbs.tile(
                        &clip.path,
                        (at, range),
                        height,
                        policy,
                        &directory,
                        wake.clone(),
                        &mut budget,
                        &mut freed,
                    );
                    match got {
                        Some((image, _, exact)) => {
                            // A stand-in: the right one is decoded in a next frame.
                            wanting |= !exact;
                            let fade = seq.thumbs.shown(image.id);
                            wanting |= fade < 1.;
                            tiles.push(LaneTile { row, clip: (x0, x1), shown, x, w, image, fade });
                        }
                        None => wanting |= budget == 0,
                    }
                }
                // The shape came with this drawing's pictures: lay them out
                // again by it.
                wanting |= seq.thumbs.shapes.get(&clip.path).is_some_and(|own| (own - shape).abs() > 1e-3);
            }
        }
        // Files of clips with room and no pictures: made in the background
        // (the thumbnail queue), once each.
        let missing = std::mem::take(&mut seq.thumbs.missing);
        let policy_now = self.settings.thumbnail_policy();
        for path in missing {
            if let Some(seq) = self.sequence.as_mut()
                && seq.asked_made.get(&path).is_none_or(|at| at.elapsed() > Duration::from_secs(30))
            {
                seq.asked_made.insert(path.clone(), Instant::now());
                self.playlist_previews.generate_missing(path, None, policy_now);
            }
        }
        for id in freed {
            self.retired.push_back((id, super::player::RETIRE_AFTER));
        }
        if wanting {
            // More to decode: the next frame.
            cx.notify();
        }
        tiles
    }

    /// The sound envelopes the lanes draw: while a synchronization analyses
    /// the recordings, every clip's as far as it is (so it shows how far);
    /// otherwise the sound-only lanes' (and every lane's with "Waveform" for
    /// the lanes' pictures), from the cache playing or synchronizing fills.
    fn sequence_lane_waves(
        &mut self,
        (a, b): (f64, f64),
        seconds_per_pixel: f64,
        cx: &mut Context<Self>,
    ) -> std::collections::HashMap<PathBuf, Wave> {
        let mut waves = std::collections::HashMap::new();
        let Some(seq) = self.sequence.as_ref() else { return waves };
        if let Some(live) = self.live_sync_of(seq).filter(|live| !live.placed && !live.resync) {
            for clip in seq.model.tracks.iter().flat_map(|t| &t.clips) {
                if let Some(peaks) = live.sound.get(&clip.path) {
                    waves.insert(clip.path.clone(), (peaks.clone(), clip.source_start + clip.duration));
                }
            }
            return waves;
        }
        let directory = self.settings.thumbnail_cache_dir();
        let cfg = self.engine_config();
        let Some(seq) = self.sequence.as_mut() else { return waves };
        // Envelopes read or made wake the sequence, which redraws the lanes.
        let wake = Some(Self::sequence_wake(seq, cx));
        let every = self.settings.lane_waveform();
        let paths: Vec<PathBuf> = seq
            .cameras
            .iter()
            .filter(|camera| every || camera.video.is_none())
            .filter_map(SequencePlayback::camera_track)
            .flat_map(|track| &seq.model.tracks[track].clips)
            .filter(|clip| clip.start <= b && clip.end() >= a)
            .map(|clip| clip.path.clone())
            .collect();
        for path in paths {
            if let Some(wave) = seq.waves.get(&path, &directory, wake.clone()) {
                // Zoomed in: the fine envelope (`track_channels::wants_fine`), once made.
                let fine = super::track_channels::wants_fine(wave.1, seconds_per_pixel)
                    .then(|| seq.channel_waves.get((&path, None, true), (&cfg, &directory), wake.clone()))
                    .flatten();
                waves.insert(path, fine.unwrap_or(wave));
            }
        }
        // Sound files of the lanes without a waveform: made in the background
        // (the waveform queue; playing makes only the main player's).
        let missing = std::mem::take(&mut seq.waves.missing);
        for path in missing {
            if seq.waves.asked.get(&path).is_none_or(|at| at.elapsed() > Duration::from_secs(30)) {
                seq.waves.asked.insert(path.clone(), Instant::now());
                self.thumbnails.waveform.enqueue(path, None, &self.settings, false);
            }
        }
        waves
    }

    /// The synchronization under way that makes `seq`, if any.
    fn live_sync_of(&self, seq: &SequencePlayback) -> Option<&LiveSync> {
        self.live_sync.as_ref().filter(|live| seq.source.as_deref() == Some(live.path.as_path()))
    }

    pub(super) fn close_sequence(&mut self) {
        self.end_channel_waves();
        self.player.set_speed_nudge(0.0);
        if let Some(seq) = self.sequence.take() {
            for tile in seq.tiles.into_iter().chain(seq.parked.into_iter().map(|(tile, _)| tile)) {
                if let Some(old) = tile.frame
                    && tile.painted
                {
                    self.retired.push_back((old.id, super::player::RETIRE_AFTER));
                }
            }
            self.player.set_next(None);
            self.player.set_hushed(false);
            self.player.set_in_step(false);
            self.media_overrides.write().set_sequence(Default::default());
        }
    }

    /// Makes or drops the second player as the sound's source asks.
    fn sequence_set_audio_player(&mut self, cx: &mut Context<Self>) {
        let config = self.engine_config();
        let Some(seq) = self.sequence.as_mut() else { return };
        let separate = seq.separate_sound();
        if !separate {
            self.player.set_hushed(false);
            seq.audio_player = None;
            seq.sound = Lane::blind();
            return;
        }
        if seq.audio_player.is_some() {
            return;
        }
        let wake = Self::sequence_wake(seq, cx);
        seq.audio_player = Some(Player::new(config, move || wake()));
    }

    /// The wake-up shared by the sequence's own players (sound and grid).
    pub(super) fn sequence_wake(seq: &mut SequencePlayback, cx: &mut Context<Self>) -> Wake {
        if let Some(wake) = &seq.wake {
            return wake.clone();
        }
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        let pending = Arc::new(AtomicBool::new(false));
        let flag = pending.clone();
        let wake: Wake = Arc::new(move || {
            if !flag.swap(true, Ordering::AcqRel) {
                let _ = tx.unbounded_send(());
            }
        });
        seq.wake = Some(wake.clone());
        cx.spawn(async move |this, cx| {
            while rx.next().await.is_some() {
                pending.store(false, Ordering::Release);
                if this.update(cx, |view, cx| view.on_sequence_audio_wake(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        wake
    }

    /// Makes, reuses or drops the grid's players so every camera but the
    /// chosen one has one, and starts them at `t`.
    /// Redraws once [`DIM_AFTER`] has passed, for pictures still waited for
    /// then to dim (no frame or tick would come in time otherwise).
    fn sequence_dim_later(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DIM_AFTER + Duration::from_millis(10)).await;
            let _ = this.update(cx, |v, cx| {
                if v.sequence
                    .as_ref()
                    .is_some_and(|seq| seq.video.waiting() || seq.tiles.iter().any(|tile| tile.lane.waiting()))
                {
                    v.picture.update(cx, |_, cx| cx.notify());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn sequence_set_tiles(&mut self, t: f64, cx: &mut Context<Self>) {
        self.sequence_dim_later(cx);
        let config = self.engine_config();
        let Some(seq) = self.sequence.as_mut() else { return };
        let wanted: Vec<usize> = if seq.grid {
            seq.grid_cameras().into_iter().filter(|c| Some(*c) != seq.shown).collect()
        } else {
            Vec::new()
        };
        let mut spare: Vec<Tile> = Vec::new();
        let mut kept: Vec<Tile> = Vec::new();
        for tile in seq.tiles.drain(..) {
            if wanted.contains(&tile.camera) { kept.push(tile) } else { spare.push(tile) }
        }
        let model = seq.model.clone();
        let paused = seq.clock.paused;
        if wanted.is_empty() {
            // The grid goes off: its cameras wait, with their pictures. While
            // the sequence plays they play on for a while (see
            // `PARKED_PLAYING`), with no pictures made for the screen.
            let speed = self.player.speed();
            for mut tile in spare.drain(..) {
                tile.wait = None;
                tile.player.set_video_hidden(true);
                if paused || tile.lane.loaded.is_none() {
                    tile.player.set_paused(true);
                } else {
                    tile.player.set_speed(speed);
                }
                seq.parked.push((tile, Instant::now()));
            }
        } else {
            for (mut tile, _) in std::mem::take(&mut seq.parked) {
                if !wanted.contains(&tile.camera) || kept.iter().any(|k| k.camera == tile.camera) {
                    spare.push(tile);
                    continue;
                }
                let track = seq.cameras[tile.camera].video;
                tile.player.set_video_hidden(false);
                // The sequence stood still: as it was (also a little off, as
                // the grid showed it); while it plays, only if still in step.
                let here = tile.lane.track == track
                    && track.and_then(|track| model.clip_at(track, t)) == tile.lane.loaded
                    && tile.lane.position(&model, &tile.player).is_some_and(|p| paused || (p - t).abs() < 0.5);
                if here {
                    tile.player.set_paused(paused);
                } else {
                    tile.lane.go(&model, &mut tile.player, track, t, paused);
                }
                kept.push(tile);
            }
        }
        for camera in wanted {
            if kept.iter().any(|tile| tile.camera == camera) {
                continue;
            }
            let mut tile = match spare.pop() {
                Some(mut tile) => {
                    if let Some(old) = tile.frame.take()
                        && tile.painted
                    {
                        self.retired.push_back((old.id, super::player::RETIRE_AFTER));
                    }
                    tile.camera = camera;
                    tile.lane = Lane { low: seq.low_for(Some(camera)), ..Lane::silent() };
                    tile
                }
                None => {
                    let wake = Self::sequence_wake(seq, cx);
                    let player = Player::new(config.clone(), move || wake());
                    Tile {
                        camera,
                        player,
                        lane: Lane { low: seq.low_for(Some(camera)), ..Lane::silent() },
                        frame: None,
                        size: (0, 0),
                        shape: 0.0,
                        pad: 0,
                        backdrop: None,
                        look: None,
                        frames_taken: 0,
                        painted: false,
                        corrected: Instant::now(),
                        wait: None,
                    }
                }
            };
            let track = seq.cameras[camera].video;
            tile.lane.go(&model, &mut tile.player, track, t, paused);
            kept.push(tile);
        }
        for tile in spare {
            if let Some(old) = tile.frame
                && tile.painted
            {
                self.retired.push_back((old.id, super::player::RETIRE_AFTER));
            }
        }
        seq.tiles = kept;
    }

    /// Shows every camera at once, or only the chosen one.
    /// W: the grid off with the camera under the pointer shown (as for
    /// the focus key), or back on.
    pub(super) fn sequence_grid_key(&mut self, window: &Window, cx: &mut Context<Self>) {
        let hovered = if window.is_window_hovered() {
            self.sequence_camera_under(window.mouse_position(), window.is_fullscreen())
        } else {
            None
        };
        if let Some(camera) = hovered
            && self.sequence.as_ref().is_some_and(|s| s.grid && s.active != camera)
        {
            self.sequence_set_camera(camera, cx);
        }
        self.sequence_toggle_grid(cx);
    }

    pub(super) fn sequence_toggle_grid(&mut self, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_mut() else { return };
        if !seq.grid && !seq.has_grid() {
            return self.osd("The sequence has only one camera", cx);
        }
        seq.grid = !seq.grid;
        self.settings.sequence_grid = seq.grid;
        let grid = seq.grid;
        if !grid {
            self.sequence_take_tile(t);
        }
        self.sequence_set_audio_player(cx);
        self.sequence_switch_picture(t, cx);
        self.osd(if grid { "All cameras" } else { "One camera" }, cx);
    }

    /// The grid goes off: the camera to show becomes the main player's by
    /// trading players with its tile, when that plays where the timeline is.
    /// No file opens, nothing is sought, and no other camera's picture shows
    /// while it would. The main player's camera goes where the tile was
    /// (and is parked with the rest).
    fn sequence_take_tile(&mut self, t: f64) {
        let Some(seq) = self.sequence.as_mut() else { return };
        if seq.backward {
            return;
        }
        let camera = seq.camera_at(t);
        let model = seq.model.clone();
        let paused = seq.clock.paused;
        let Some(i) = seq.tiles.iter().position(|tile| {
            tile.camera == camera
                && tile.frame.is_some()
                && tile.lane.awaiting.is_none()
                && tile.lane.position(&model, &tile.player).is_some_and(|p| paused || (p - t).abs() < 0.5)
        }) else {
            return;
        };
        let mut tile = seq.tiles.remove(i);
        log::debug!("sequence: camera {camera}'s player from the grid becomes the main one");
        let old_camera = seq.shown.filter(|c| *c != camera);
        std::mem::swap(&mut self.player, &mut tile.player);
        self.player.swap_wake(&tile.player);
        std::mem::swap(&mut seq.video, &mut tile.lane);
        seq.shown = Some(camera);
        // The main player's controls go with the place: the tile's speed
        // was nudged to keep it in step, and only the main one is adjusted.
        self.player.set_speed(tile.player.speed());
        self.player.set_volume(tile.player.volume());
        self.player.set_muted(tile.player.muted());
        self.player.set_audio_delay(tile.player.audio_delay());
        self.player.set_video_adjust(self.video_adjust.clone());
        self.player.set_video_hidden(self.video_hidden);
        tile.player.set_video_hidden(false);
        tile.player.set_hushed(true);
        // The pictures trade places too.
        let main_frame = std::mem::replace(&mut self.frame, tile.frame.take());
        let main_painted = std::mem::replace(&mut self.frame_painted, tile.painted);
        let main_size = std::mem::replace(&mut self.frame_size, tile.size);
        let main_shape = std::mem::replace(&mut self.frame_shape, tile.shape);
        let main_pad = std::mem::replace(&mut self.frame_pad, tile.pad);
        let main_backdrop = std::mem::replace(&mut self.frame_backdrop, tile.backdrop);
        let main_look = std::mem::replace(&mut self.frame_look, tile.look.take());
        self.frame_session = 0;
        self.fps_meter.reset();
        match old_camera {
            Some(old) if seq.video_track_of(old).is_some() => {
                tile.camera = old;
                tile.frame = main_frame;
                tile.painted = main_painted;
                tile.size = main_size;
                tile.shape = main_shape;
                tile.pad = main_pad;
                tile.backdrop = main_backdrop;
                tile.look = main_look;
                tile.frames_taken = 0;
                tile.wait = None;
                // From now on it opens files as a tile does, without sound.
                tile.lane.silent = true;
                seq.tiles.push(tile);
            }
            _ => {
                if let Some(old) = main_frame
                    && main_painted
                {
                    self.retired.push_back((old.id, super::player::RETIRE_AFTER));
                }
                tile.player.stop();
            }
        }
    }

    /// Opens the clip the picture goes to within [`OPEN_AHEAD`] (another
    /// camera's) in the `ahead` player, paused at its start, so it plays at
    /// once when the picture gets there (`sequence_take_ahead`). Only with
    /// the sound from a player of its own (a reference recording, a chosen
    /// camera): the picture's player is then silent, and can trade places.
    fn sequence_open_ahead(&mut self, t: f64, cx: &mut Context<Self>) {
        let config = self.engine_config();
        let base = self.player.speed();
        let speed = base.max(1.0);
        let (target, room) = self.player.sizes();
        let Some(seq) = self.sequence.as_mut() else { return };
        if seq.backward || seq.clock.paused || !seq.separate_sound() || matches!(seq.audio, AudioSource::FollowVideo) {
            return;
        }
        // Its clip starts a frame from now: it plays from its first picture
        // as the timeline gets there, and the picture goes to it in step.
        if let Some(a) = seq.ahead.as_mut()
            && let Some(clip) = a.lane.clip(&seq.model)
            && t >= clip.start - 0.04
            && a.player.paused()
            && a.player.duration() > 0.0
        {
            a.player.set_paused(false);
        }
        let at = t + OPEN_AHEAD * speed;
        let camera = seq.camera_at(at);
        if seq.tiles.iter().any(|tile| tile.camera == camera) {
            return;
        }
        let Some(track) = seq.cameras.get(camera).and_then(SequencePlayback::camera_track) else { return };
        let model = seq.model.clone();
        let Some(index) = model.clip_at(track, at) else { return };
        if seq.shown == Some(camera) && seq.video.track == Some(track) && seq.video.loaded == Some(index) {
            return;
        }
        let clip = &model.tracks[track].clips[index];
        // Already there: the switch opens it as before.
        if clip.start <= t + 0.1 {
            return;
        }
        if seq
            .ahead
            .as_ref()
            .is_some_and(|a| a.camera == camera && a.lane.track == Some(track) && a.lane.loaded == Some(index))
        {
            return;
        }
        let mut tile = match seq.ahead.take() {
            Some(tile) => tile,
            None => {
                let wake = Self::sequence_wake(seq, cx);
                let player = Player::new(config, move || wake());
                Tile {
                    camera,
                    player,
                    lane: Lane::silent(),
                    frame: None,
                    size: (0, 0),
                    shape: 0.0,
                    pad: 0,
                    backdrop: None,
                    look: None,
                    frames_taken: 0,
                    painted: false,
                    corrected: Instant::now(),
                    wait: None,
                }
            }
        };
        tile.camera = camera;
        tile.lane = Lane { low: seq.low_for(Some(camera)), ..Lane::silent() };
        tile.player.set_hushed(true);
        tile.player.set_speed(base);
        (tile.player.sizes_setter())(target, room);
        log::debug!("sequence: opening {} {:.1} s before the picture goes to it", clip.name, clip.start - t);
        tile.lane.go(&model, &mut tile.player, Some(track), clip.start, true);
        seq.ahead = Some(tile);
    }

    /// The picture goes to the clip opened ahead: its player becomes the
    /// main one and plays on from its first picture, which is there already;
    /// the old main one is kept for the next. Returns whether it did.
    fn sequence_take_ahead(&mut self, t: f64) -> bool {
        let Some(seq) = self.sequence.as_mut() else { return false };
        let camera = seq.camera_at(t);
        let Some(track) = seq.cameras.get(camera).and_then(SequencePlayback::camera_track) else { return false };
        let model = seq.model.clone();
        let Some(index) = model.clip_at(track, t) else { return false };
        let start = model.tracks[track].clips[index].start;
        let ready = seq.ahead.as_ref().is_some_and(|a| {
            a.camera == camera
                && a.lane.track == Some(track)
                && a.lane.loaded == Some(index)
                && a.player.duration() > 0.0
                && (start - 0.1..start + 0.5).contains(&t)
        });
        if seq.backward || !ready || !seq.separate_sound() {
            return false;
        }
        let Some(mut tile) = seq.ahead.take() else { return false };
        log::debug!("sequence: camera {camera}'s clip opened ahead becomes the picture");
        std::mem::swap(&mut self.player, &mut tile.player);
        self.player.swap_wake(&tile.player);
        std::mem::swap(&mut seq.video, &mut tile.lane);
        seq.shown = Some(camera);
        self.player.set_speed(tile.player.speed());
        self.player.set_speed_nudge(0.0);
        self.player.set_volume(tile.player.volume());
        self.player.set_muted(tile.player.muted());
        self.player.set_audio_delay(tile.player.audio_delay());
        self.player.set_video_adjust(self.video_adjust.clone());
        self.player.set_video_hidden(self.video_hidden);
        self.player.set_paused(seq.clock.paused);
        // The last picture stays until the new player's first one is taken.
        self.frame_session = 0;
        self.fps_meter.reset();
        tile.player.set_speed_nudge(0.0);
        tile.player.stop();
        tile.lane = Lane::silent();
        seq.ahead = Some(tile);
        true
    }

    /// A picture came from the main player, `position` seconds into its file.
    /// Returns whether the chrome must change ("Seeking…" goes).
    pub(super) fn sequence_saw_frame(&mut self, position: f64) -> bool {
        let arrived = self.sequence.as_mut().is_some_and(|seq| seq.video.saw(position));
        if arrived {
            self.sequence_release_hold();
        }
        arrived
    }

    /// Starts playing after a jump (see `hold`) once every camera shows its
    /// picture there, or after [`HOLD_MAX`] (a file that brings none).
    /// The grid's layout changed (`before`: the camera large on screen
    /// until now): when that makes adaptive quality open other streams,
    /// the old layout stays until their pictures come
    /// (`sequence_release_layout`).
    fn sequence_layout_changed(&mut self, before: Option<usize>, cx: &mut Context<Self>) {
        let (quality, low_cells) = (self.settings.stream_quality, self.settings.adaptive_low_cells);
        let Some(seq) = self.sequence.as_mut() else { return };
        if seq.layout_wait.is_none()
            && seq.grid
            && before != seq.large_target()
            && seq.quality_differs(quality, low_cells)
        {
            seq.layout_wait = Some((Instant::now(), before));
        }
        self.sequence_tick(cx);
    }

    /// The grid's new layout once every camera shows a picture from the
    /// stream it asks for (or after `LAYOUT_WAIT_MAX`).
    fn sequence_release_layout(&mut self, cx: &mut Context<Self>) {
        let (quality, low_cells) = (self.settings.stream_quality, self.settings.adaptive_low_cells);
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some((since, _)) = seq.layout_wait else { return };
        let ready = |lane: &Lane| lane.loaded.is_none() || lane.awaiting.is_none();
        let all = !seq.quality_differs(quality, low_cells)
            && ready(&seq.video)
            && seq.tiles.iter().all(|tile| ready(&tile.lane));
        if all || since.elapsed() > LAYOUT_WAIT_MAX || !seq.grid {
            log::debug!("sequence: grid layout after {:.0} ms", since.elapsed().as_secs_f64() * 1000.0);
            seq.layout_wait = None;
            cx.notify();
        }
    }

    fn sequence_release_hold(&mut self) {
        let Some(seq) = self.sequence.as_ref() else { return };
        let Some(since) = seq.hold else { return };
        let ready = |lane: &Lane| lane.loaded.is_none() || lane.awaiting.is_none();
        if since.elapsed() < HOLD_MAX && !(ready(&seq.video) && seq.tiles.iter().all(|tile| ready(&tile.lane))) {
            return;
        }
        log::debug!("sequence: pictures ready {:.0} ms after the jump", since.elapsed().as_secs_f64() * 1000.0);
        self.sequence_set_paused(false);
    }

    /// Whether the single picture shown is from before a jump still under way.
    pub(super) fn sequence_picture_waiting(&self) -> bool {
        self.sequence_dims_waits()
            && self.sequence.as_ref().is_some_and(|s| !s.grid && s.video.loaded.is_some() && s.video.waiting())
    }

    /// The camera the frame rate meter measures when the main player shows
    /// nothing (the grid's chosen camera not recording): the first one in
    /// the grid with a picture. Its player, pictures taken, and camera.
    pub(super) fn sequence_measured(&self) -> Option<(&Player, u64, usize)> {
        let seq = self.sequence.as_ref()?;
        if seq.video.loaded.is_some() {
            return None;
        }
        seq.tiles
            .iter()
            .find(|t| t.lane.loaded.is_some() && t.frame.is_some())
            .map(|t| (&t.player, t.frames_taken, t.camera))
    }

    /// Whether a camera waiting for its picture is shown dimmed, with
    /// "Seeking…": not in backward play, which is one seek after another
    /// (a slow camera, such as software-decoded 4K, would flicker with it);
    /// it holds its last picture.
    pub(super) fn sequence_dims_waits(&self) -> bool {
        self.shown_speed() >= 0.0
    }

    /// The grid for the picture view, or `None` for a single picture.
    pub(super) fn sequence_grid_paint(&self) -> Option<super::picture::Grid> {
        let seq = self.sequence.as_ref().filter(|s| s.grid)?;
        let cameras = seq.grid_cameras();
        let cell = |camera: usize| cameras.iter().position(|c| *c == camera);
        let dims = self.sequence_dims_waits();
        let mut tiles = Vec::new();
        if let (Some(frame), Some(i)) = (self.frame.clone(), seq.shown.and_then(cell))
            && seq.video.loaded.is_some()
        {
            tiles.push(super::picture::GridTile {
                cell: i,
                dimmed: dims && seq.video.waiting(),
                frame,
                size: self.frame_size,
                shape: self.frame_shape,
                pad: self.frame_pad,
                backdrop: self.frame_backdrop,
                look: super::picture_luts::gpu_look(self.frame_look.as_ref()),
                zoom: seq.shown.and_then(|c| seq.zooms.get(&c)).copied().unwrap_or_default(),
                glass: None,
            });
        }
        for tile in &seq.tiles {
            if let (Some(frame), Some(i)) = (tile.frame.clone(), cell(tile.camera))
                && tile.lane.loaded.is_some()
            {
                tiles.push(super::picture::GridTile {
                    cell: i,
                    dimmed: dims && tile.lane.waiting(),
                    frame,
                    size: tile.size,
                    shape: tile.shape,
                    pad: tile.pad,
                    backdrop: tile.backdrop,
                    look: super::picture_luts::gpu_look(tile.look.as_ref()),
                    zoom: seq.zooms.get(&tile.camera).copied().unwrap_or_default(),
                    glass: None,
                });
            }
        }
        let focus = seq.large_shown().and_then(cell);
        Some(super::picture::Grid {
            cells: cameras.len(),
            tiles,
            highlight: cell(seq.active),
            focus,
            inset: Default::default(),
        })
    }

    /// How much of the picture's bottom the fullscreen controls cover now
    /// (the timeline and the control bar), for the grid's small cells.
    pub(super) fn sequence_grid_inset(&self, fullscreen: bool) -> super::picture::Corner {
        let layout =
            if fullscreen { self.settings.sequence_small_grid_fullscreen } else { self.settings.sequence_small_grid };
        let Some(seq) = self.sequence.as_ref() else {
            return super::picture::Corner { inset: 0.0, layout, arranged: None };
        };
        let inset = if !fullscreen || !self.controls_visible() || self.controls_beside() {
            0.0
        } else {
            self.sequence_overlay_h(seq)
        };
        super::picture::Corner { inset, layout, arranged: seq.grid_layout().1 }
    }

    /// The lanes' height, as the user set it.
    pub(super) fn sequence_lane_h(&self) -> f32 {
        if let Some(seq) = self.sequence.as_ref().filter(|seq| seq.tall) {
            // As tall as they fit, many of them lower, never too low for pictures.
            let rows = seq.rows.len().max(1) as f32;
            return (seq.rows_most / rows).floor().clamp(TILE_LANE, SYNC_LANE);
        }
        let surveillance = self.sequence.as_ref().is_some_and(|seq| seq.model.wall_clock.is_some());
        let height =
            if surveillance { self.settings.surveillance_lane_height } else { self.settings.sequence_lane_height };
        (height as f32).clamp(LANE_MIN, self.sequence_lane_most())
    }

    /// The tallest a lane may be made: as tall as lets every lane show
    /// within the most the lanes take, so making them taller never makes
    /// them scroll (with very many, they scroll at the least height anyway).
    pub(super) fn sequence_lane_most(&self) -> f32 {
        let rows = self.sequence.as_ref().map_or(1, |seq| seq.rows.len().max(1)) as f32;
        let most = self.sequence.as_ref().map_or(LANES_MAX_H, |seq| seq.rows_most);
        (most / rows).floor().clamp(LANE_MIN, LANE_MAX)
    }

    /// Alt and the wheel over the tracks' names: `by` pixels taller (or
    /// lower), kept in step with the wheel's fine steps.
    fn sequence_lane_wheel(&mut self, lane: f32, by: f32, cx: &mut Context<Self>) {
        let most = self.sequence_lane_most();
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.lane_wheel += by;
        let steps = seq.lane_wheel.trunc();
        if steps == 0. {
            return;
        }
        seq.lane_wheel -= steps;
        // The user's height from now on, not a synchronization's.
        seq.tall = false;
        let to = (lane + steps).clamp(LANE_MIN, most);
        if to != lane {
            self.set_sequence_lane_h(to.round() as u32);
            self.settings.save();
            cx.notify();
        }
    }

    /// Sets the lanes' height the user chose, for the kind of sequence open
    /// (surveillance cameras keep theirs apart).
    pub(super) fn set_sequence_lane_h(&mut self, height: u32) {
        if self.sequence.as_ref().is_some_and(|seq| seq.model.wall_clock.is_some()) {
            self.settings.surveillance_lane_height = height;
        } else {
            self.settings.sequence_lane_height = height;
        }
    }

    /// The height the lanes take on screen (at most `rows_most`, and never
    /// less than one lane).
    fn sequence_rows_h(seq: &SequencePlayback, lane: f32) -> f32 {
        let most = if seq.tall { seq.rows_most } else { seq.rows_most.max(3. * lane) };
        (seq.rows.len().max(1) as f32 * lane).min(most)
    }

    /// The most the lanes scroll.
    /// The middle button drags the timeline: the view follows the pointer.
    fn sequence_pan_move(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some((last_x, last, speed, moved)) = seq.pan else { return };
        // A left press moves the timeline only once the hand does: not by
        // the pointer's tremble in a click.
        if !moved && (x - last_x).abs() < 5. {
            return;
        }
        let w = f32::from(seq.lanes.get().size.width).max(1.);
        let (a, b) = seq.view;
        let shift = -f64::from(x - last_x) / f64::from(w) * (b - a);
        let dt = last.elapsed().as_secs_f64().max(0.001);
        let now_speed = shift / dt;
        // Smoothed, so the last jerk of the hand doesn't decide the glide.
        let speed = if dt > 0.1 { now_speed } else { speed * 0.35 + now_speed * 0.65 };
        seq.pan = Some((x, Instant::now(), speed, true));
        seq.view = seq.clamp_view((a + shift, b + shift));
        seq.panned = Some(Instant::now());
        cx.notify();
    }

    /// While the timeline is dragged, the pointer anywhere in the window
    /// (not only over the lanes) moves it, and letting go anywhere ends it.
    /// Called from the lanes' paint, each frame while dragging.
    fn sequence_pan_pointer(window: &mut Window, view: gpui::WeakEntity<Self>) {
        let moved = view.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
            if phase != gpui::DispatchPhase::Bubble {
                return;
            }
            let _ = moved.update(cx, |this, cx| {
                if matches!(ev.pressed_button, Some(MouseButton::Middle | MouseButton::Left)) {
                    this.sequence_pan_move(f32::from(ev.position.x), cx);
                } else if let Some(seq) = this.sequence.as_mut() {
                    // Let go where no one saw it.
                    seq.pan = None;
                    cx.notify();
                }
            });
        });
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
            if phase != gpui::DispatchPhase::Bubble || !matches!(ev.button, MouseButton::Middle | MouseButton::Left) {
                return;
            }
            let _ = view.update(cx, |this, cx| {
                let Some((.., moved)) = this.sequence.as_ref().and_then(|s| s.pan) else { return };
                if moved {
                    return this.sequence_pan_release(cx);
                }
                // A press on the lanes that didn't move: a jump there.
                if let Some(seq) = this.sequence.as_mut() {
                    seq.pan = None;
                }
                if let Some(time) = this.sequence_time_at(ev.position.x) {
                    this.sequence_seek_exact(time, cx);
                }
                cx.notify();
            });
        });
    }

    /// The middle button let go: the timeline glides on and slows down.
    fn sequence_pan_release(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some((_, last, speed, _)) = seq.pan.take() else { return };
        // Held still before letting go: no glide.
        if last.elapsed() > Duration::from_millis(100) || speed == 0.0 {
            return;
        }
        seq.gliding = Some((speed, Instant::now(), seq.view));
        cx.notify();
    }

    /// A glide's step for this frame, by the time since the last one (each
    /// frame drawn moves it once: an even glide, the whole timeline at once).
    /// Whether it goes on.
    fn sequence_glide_step(&mut self) -> bool {
        let Some(seq) = self.sequence.as_mut() else { return false };
        let Some((mut speed, last, left)) = seq.gliding.take() else { return false };
        let (a, b) = seq.view;
        // Something else moved it, or a press: it ends.
        if (a, b) != left || seq.pan.is_some() {
            return false;
        }
        let dt = last.elapsed().as_secs_f64().min(0.05);
        speed *= (-3.0 * dt).exp();
        // Stops when it barely moves (2% of the view a second) or at an end.
        if speed.abs() < (b - a) * 0.02 {
            return false;
        }
        let view = seq.clamp_view((a + speed * dt, b + speed * dt));
        if (view.0 - a).abs() < 1e-12 && dt > 0.0 {
            return false;
        }
        seq.view = view;
        seq.panned = Some(Instant::now());
        seq.gliding = Some((speed, Instant::now(), view));
        true
    }

    /// The lanes' most height: the control bar with them takes up to half
    /// the screen. The rest of the bar is as it was last laid out.
    pub(super) fn sequence_fit_rows(&mut self, window: &Window, cx: &mut Context<Self>) {
        // In the controls' own window, the lanes may take all of it.
        let own_window =
            self.controls_detached() && window.window_handle().window_id() != self.windows.main.window_id();
        let screen = if own_window {
            2. * f32::from(window.viewport_size().height)
        } else {
            f32::from(super::player::screen_size(window, cx).height)
        };
        let lane = self.sequence_lane_h();
        let bar = f32::from(self.control_bounds.get().size.height);
        let Some(seq) = self.sequence.as_mut() else { return };
        let rest = if bar > 0. {
            bar - Self::sequence_rows_h(seq, lane)
        } else {
            // Not laid out yet: the header, ruler, seek bar and buttons.
            28. + lanes_top(seq) + BAR_H + super::render::FULLSCREEN_CONTROL_BAR_H
        };
        let most = (screen / 2. - rest).floor().max(LANES_MIN_MOST);
        if (most - seq.rows_most).abs() >= 1. {
            seq.rows_most = most;
            cx.notify();
        }
    }

    fn sequence_scroll_max(seq: &SequencePlayback, lane: f32) -> f32 {
        (seq.rows.len() as f32 * lane - Self::sequence_rows_h(seq, lane)).max(0.)
    }

    /// The fullscreen controls' height with the sequence's timeline.
    fn sequence_overlay_h(&self, seq: &SequencePlayback) -> f32 {
        let rows_h = Self::sequence_rows_h(seq, self.sequence_lane_h());
        let seek_bar = if self.seek_bar_hidden() { 0. } else { BAR_H + 4. };
        super::render::FULLSCREEN_CONTROL_BAR_H + 28. + lanes_top(seq) + rows_h + seek_bar
    }

    /// Whether the seek bar gives way to a sequence's timeline.
    pub(super) fn seek_bar_hidden(&self) -> bool {
        self.sequence.is_some() && self.settings.hide_seek_bar_with_timeline
    }

    /// How much of the bottom the fullscreen controls cover while they show.
    pub(super) fn fullscreen_overlay_h(&self) -> f32 {
        // Beside the picture, exactly the room the bar took (measured
        // without the fade above it over the picture, so it is right from
        // the first frame either way); worked out until it is laid out.
        if self.in_fullscreen && self.controls_beside() {
            let measured = f32::from(self.control_bounds.get().size.height);
            if measured > 0. {
                return measured;
            }
        }
        if let Some(seq) = self.sequence.as_ref() {
            return self.sequence_overlay_h(seq);
        }
        super::render::FULLSCREEN_CONTROL_BAR_H
            + if self.player.with_state(|st| self.thumbnails.has_previews(st, &self.settings, true)) {
                self.settings.visualization_height(true) as f32 + 2.
            } else {
                0.
            }
            + self.track_strips_h()
    }

    /// The grid's large cell, if the chosen camera is shown large.
    pub(super) fn sequence_grid_focus(&self) -> Option<usize> {
        let seq = self.sequence.as_ref().filter(|s| s.grid)?;
        let large = seq.large_shown()?;
        seq.grid_cameras().iter().position(|c| *c == large)
    }

    /// The grid's large cell as asked for: the cameras' pictures are made
    /// for it while the old layout still shows (`layout_wait`), so the
    /// first ones of the new layout fit their cells.
    pub(super) fn sequence_grid_focus_target(&self) -> Option<usize> {
        let seq = self.sequence.as_ref().filter(|s| s.grid)?;
        let large = seq.large_target()?;
        seq.grid_cameras().iter().position(|c| *c == large)
    }

    /// The chosen camera large, the others small in a corner (or back to equal cells).
    /// The grid camera under the pointer (window coordinates), if any; a
    /// small cell before the large one beneath it.
    /// Camera `camera`'s cell in the grid, and its picture's shape.
    pub(super) fn sequence_cell_of(&self, camera: usize, fullscreen: bool) -> Option<(Bounds<Pixels>, f64)> {
        let seq = self.sequence.as_ref().filter(|s| s.grid)?;
        let cameras = seq.grid_cameras();
        let i = cameras.iter().position(|c| *c == camera)?;
        let cell = super::picture::grid_cell(
            self.video_bounds.get(),
            cameras.len(),
            self.sequence_grid_focus(),
            self.sequence_grid_inset(fullscreen),
            i,
        );
        let shape = if seq.shown == Some(camera) && seq.video.loaded.is_some() {
            self.frame_shape
        } else {
            seq.tiles.iter().find(|t| t.camera == camera).map_or(16.0 / 9.0, |t| t.shape)
        };
        Some((cell, shape))
    }

    pub(super) fn sequence_camera_under(&self, at: gpui::Point<Pixels>, fullscreen: bool) -> Option<usize> {
        let seq = self.sequence.as_ref().filter(|s| s.grid)?;
        let cameras = seq.grid_cameras();
        let area = self.video_bounds.get();
        let focus = self.sequence_grid_focus();
        let inset = self.sequence_grid_inset(fullscreen);
        let mut cells: Vec<usize> = (0..cameras.len()).collect();
        cells.sort_by_key(|i| Some(*i) == focus);
        cells
            .into_iter()
            .find(|&i| super::picture::grid_cell(area, cameras.len(), focus, inset, i).contains(&at))
            .map(|i| cameras[i])
    }

    /// Whether the controls hide by themselves, for what plays.
    pub(super) fn controls_autohide(&self) -> bool {
        let own = match self.sequence.as_ref().map(|seq| seq.model.wall_clock.is_some()) {
            Some(true) => self.settings.surveillance_controls_autohide,
            Some(false) => self.settings.sequence_controls_autohide,
            None => None,
        };
        own.unwrap_or(self.settings.controls_autohide)
    }

    /// Whether the fullscreen controls take their own room, for what plays.
    pub(super) fn controls_beside(&self) -> bool {
        let own = match self.sequence.as_ref().map(|seq| seq.model.wall_clock.is_some()) {
            Some(true) => self.settings.surveillance_controls_beside,
            Some(false) => self.settings.sequence_controls_beside,
            None => None,
        };
        own.unwrap_or(self.settings.fullscreen_controls_beside)
    }

    /// Sets the controls' autohide or beside for what plays: a sequence
    /// keeps its kind's, videos the general setting.
    fn set_controls(&mut self, autohide: Option<bool>, beside: Option<bool>) {
        let s = &mut self.settings;
        match self.sequence.as_ref().map(|seq| seq.model.wall_clock.is_some()) {
            Some(true) => {
                s.surveillance_controls_autohide = autohide.or(s.surveillance_controls_autohide);
                s.surveillance_controls_beside = beside.or(s.surveillance_controls_beside);
            }
            Some(false) => {
                s.sequence_controls_autohide = autohide.or(s.sequence_controls_autohide);
                s.sequence_controls_beside = beside.or(s.sequence_controls_beside);
            }
            None => {
                s.controls_autohide = autohide.unwrap_or(s.controls_autohide);
                s.fullscreen_controls_beside = beside.unwrap_or(s.fullscreen_controls_beside);
            }
        }
        s.save();
    }

    /// The lanes' pictures: none, at the clips' ends, at the ends in view,
    /// or all along (`Settings::sequence_lane_thumbnails`).
    fn open_lane_thumbnails_menu(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        use super::menu::MenuItem as M;
        use crate::settings::LaneThumbnails as L;
        let now = self.settings.lane_pictures();
        let mut items: Vec<M> = [
            ("Don't show", L::Off),
            ("At the clip's start and end", L::ClipEnds),
            ("At the start and end in view", L::VisibleEnds),
            ("All along the clip", L::Along),
        ]
        .into_iter()
        .map(|(label, choice)| {
            M::action(label.to_string(), move |this, _, cx| {
                this.settings.sequence_lane_waveform = this.settings.lane_waveform();
                this.settings.sequence_lane_thumbnails = choice;
                this.settings.save();
                cx.notify();
            })
            .selected(now == choice)
        })
        .collect();
        items.push(M::Separator);
        items.push(
            M::action("Audio waveform", |this, _, cx| {
                this.settings.sequence_lane_waveform = !this.settings.lane_waveform();
                this.settings.sequence_lane_thumbnails = this.settings.lane_pictures();
                this.settings.save();
                cx.notify();
            })
            .checked(self.settings.lane_waveform()),
        );
        self.open_menu_above(items, at, cx);
    }

    /// The height kept at the bottom of video lanes for the sound's
    /// envelope, below pictures all along the clip.
    fn sequence_wave_strip(&self, lane: f32) -> f32 {
        let along = self.settings.lane_pictures() == LaneThumbnails::Along && lane >= TILE_LANE;
        if along && self.settings.lane_waveform() { ((lane - 6.) * 0.3).round().max(5.) } else { 0. }
    }

    /// Whether the card over the timeline shows the picture under the
    /// pointer, and not while scrolling.
    fn open_hover_picture_menu(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        use super::menu::MenuItem as M;
        use crate::settings::HoverPicture as S;
        let now = self.settings.sequence_hover_picture;
        let items =
            [("Show", S::Show), ("Show, except during kinetic scrolling", S::NotWhileScrolling), ("Hide", S::Hide)]
                .into_iter()
                .map(|(label, choice)| {
                    M::action(label.to_string(), move |this, _, cx| {
                        this.settings.sequence_hover_picture = choice;
                        this.settings.save();
                        cx.notify();
                    })
                    .selected(now == choice)
                })
                .collect();
        self.open_menu_above(items, at, cx);
    }

    /// A menu from a button in the control bar: above it, so it covers the
    /// picture rather than the controls. `at` is the press.
    fn open_menu_above(&mut self, items: Vec<super::menu::MenuItem>, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        self.open_menu(items, gpui::point(at.x - px(12.), at.y - px(14.)), None, cx);
        if let Some(menu) = self.menu.as_mut() {
            menu.above = true;
        }
    }

    /// Fullscreen controls beside the picture or over it (a button, a key
    /// and the control bar's right-click menu).
    pub(super) fn toggle_controls_beside(&mut self, cx: &mut Context<Self>) {
        let on = !self.controls_beside();
        self.set_controls(None, Some(on));
        self.osd(if on { "Controls don't cover the picture: on" } else { "Controls don't cover the picture: off" }, cx);
        cx.notify();
    }

    /// Whether the controls hide by themselves (a button and a key).
    pub(super) fn toggle_controls_autohide(&mut self, cx: &mut Context<Self>) {
        let on = !self.controls_autohide();
        self.set_controls(Some(on), None);
        self.osd(if on { "Autohide controls: on" } else { "Autohide controls: off" }, cx);
        cx.notify();
    }

    /// Notes the grid camera under the pointer; true when it changed while
    /// Adaptive full resolution prepares that one large (sizes to redo).
    pub(super) fn sequence_pointer_moved(&mut self, at: gpui::Point<Pixels>, fullscreen: bool) -> bool {
        if self.settings.full_resolution_multicam != crate::settings::MulticamFullResolution::Adaptive {
            return false;
        }
        let under = self.sequence_camera_under(at, fullscreen);
        let Some(seq) = self.sequence.as_mut() else { return false };
        std::mem::replace(&mut seq.pointer_camera, under) != under
    }

    /// The key for one camera large: the camera under the pointer, or the
    /// chosen one when the pointer is elsewhere (or outside the window).
    /// Pressed again over the large picture or elsewhere, all cameras alike;
    /// over a small one, that one large instead.
    pub(super) fn sequence_focus_key(&mut self, window: &Window, cx: &mut Context<Self>) {
        let hovered = if window.is_window_hovered() {
            self.sequence_camera_under(window.mouse_position(), window.is_fullscreen())
        } else {
            None
        };
        let Some(seq) = self.sequence.as_ref() else { return };
        let large = seq.grid && seq.focus;
        match hovered {
            Some(camera) if camera != seq.active || !large => {
                self.sequence_set_camera(camera, cx);
                if !large {
                    self.sequence_toggle_focus(cx);
                }
            }
            _ => self.sequence_toggle_focus(cx),
        }
    }

    /// The grid as it stands now, as an arrangement: the user's, or the
    /// one NAVP lays out by itself (its columns and rows for this area).
    fn sequence_current_arrangement(&self) -> Option<crate::settings::GridArrangement> {
        let seq = self.sequence.as_ref()?;
        if let Some(arranged) = seq.arrangement() {
            let mut arranged = arranged.clone();
            arranged.cells.resize(arranged.cols as usize * arranged.rows as usize, None);
            return Some(arranged);
        }
        let cameras = seq.automatic_grid_cameras();
        let (cols, rows) = super::picture::grid_shape(self.video_bounds.get(), cameras.len());
        let mut cells: Vec<Option<String>> = cameras.iter().map(|&i| Some(seq.cameras[i].name.clone())).collect();
        cells.resize(cols * rows, None);
        Some(crate::settings::GridArrangement { cols: cols as u8, rows: rows as u8, cells })
    }

    /// The grid as `arranged` from now on (none: as NAVP lays it out),
    /// for the location shown; kept for the sequence.
    fn sequence_arrange(&mut self, arranged: Option<crate::settings::GridArrangement>, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_mut() else { return };
        let location = seq.location.clone().unwrap_or_default();
        match arranged {
            Some(arranged) => drop(seq.arrangements.insert(location, arranged)),
            None => drop(seq.arrangements.remove(&location)),
        }
        if seq.arrangements.is_empty() {
            self.settings.sequence_grids.remove(&seq.key);
        } else {
            self.settings.sequence_grids.insert(seq.key.clone(), seq.arrangements.clone());
        }
        self.settings.save();
        self.sequence_set_tiles(t, cx);
        cx.notify();
    }

    /// `camera` (none: nothing) in the grid's cell `cell`; where it was,
    /// what was in that cell goes (they swap).
    fn sequence_put_in_cell(&mut self, cell: usize, camera: Option<usize>, cx: &mut Context<Self>) {
        let Some(mut arranged) = self.sequence_current_arrangement() else { return };
        let Some(seq) = self.sequence.as_ref() else { return };
        let name = camera.map(|i| seq.cameras[i].name.clone());
        if cell >= arranged.cells.len() {
            return;
        }
        if let Some(name) = &name
            && let Some(was) = arranged.cells.iter().position(|c| c.as_ref() == Some(name))
        {
            arranged.cells[was] = arranged.cells[cell].clone();
        }
        arranged.cells[cell] = name;
        self.sequence_arrange(Some(arranged), cx);
    }

    /// The grid `cols` × `rows`: each camera keeps its column and row where
    /// they still are, the others take the first empty cells, in order.
    fn sequence_grid_size(&mut self, (cols, rows): (usize, usize), cx: &mut Context<Self>) {
        let Some(arranged) = self.sequence_current_arrangement() else { return };
        let mut cells: Vec<Option<String>> = vec![None; cols * rows];
        let mut left_out = Vec::new();
        for (k, name) in arranged.cells.into_iter().enumerate() {
            let Some(name) = name else { continue };
            let (c, r) = (k % arranged.cols.max(1) as usize, k / arranged.cols.max(1) as usize);
            if c < cols && r < rows {
                cells[r * cols + c] = Some(name);
            } else {
                left_out.push(name);
            }
        }
        for name in left_out {
            if let Some(empty) = cells.iter_mut().find(|c| c.is_none()) {
                *empty = Some(name);
            }
        }
        self.sequence_arrange(Some(crate::settings::GridArrangement { cols: cols as u8, rows: rows as u8, cells }), cx);
    }

    /// The grid's menu for the cell at `at` (window coordinates): the camera
    /// in it, and the grid's size. Only while every camera shows alike, as
    /// arranged (not one large, nor only those recording).
    pub(super) fn sequence_grid_menu(&self, at: gpui::Point<Pixels>) -> Option<Vec<super::menu::MenuItem>> {
        use super::menu::MenuItem as M;
        let seq = self.sequence.as_ref().filter(|s| s.grid && s.large_shown().is_none() && !s.recording_only)?;
        let arranged = self.sequence_current_arrangement()?;
        let shape = (arranged.cols as usize, arranged.rows as usize);
        let cell = super::picture::cell_at(self.video_bounds.get(), shape, at)?;
        let here = arranged.cells.get(cell).cloned().flatten();
        let mut cameras: Vec<M> = (0..seq.cameras.len())
            .filter(|&i| seq.cameras[i].video.is_some() && seq.shows(i))
            .map(|i| {
                let name = seq.cameras[i].name.clone();
                let on = here.as_deref() == Some(name.as_str());
                M::action(name, move |this, _, cx| this.sequence_put_in_cell(cell, Some(i), cx)).checked(on)
            })
            .collect();
        cameras.push(M::Separator);
        cameras.push(
            M::action("Empty", move |this, _, cx| this.sequence_put_in_cell(cell, None, cx)).checked(here.is_none()),
        );
        let custom = seq.arrangement().is_some();
        let mut sizes =
            vec![M::action("Automatic", |this, _, cx| this.sequence_arrange(None, cx)).checked(!custom), M::Separator];
        for (cols, rows) in [(2, 1), (2, 2), (3, 2), (3, 3), (4, 3), (4, 4)] {
            let on = custom && shape == (cols, rows);
            sizes.push(
                M::action(format!("{cols} × {rows}"), move |this, _, cx| this.sequence_grid_size((cols, rows), cx))
                    .checked(on),
            );
        }
        Some(vec![M::submenu("Camera in This Cell", cameras), M::submenu("Grid Size", sizes), M::Separator])
    }

    /// The grid with only the cameras recording at the moment, or all.
    pub(super) fn sequence_toggle_recording_only(&mut self, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.recording_only = !(seq.grid && seq.recording_only);
        seq.recording = seq.recording_at(t);
        self.settings.sequence_grid_recording_only = seq.recording_only;
        self.settings.sequence_grid_recording_only_in.insert(seq.key.clone(), seq.recording_only);
        self.settings.save();
        let on = seq.recording_only;
        if !seq.grid {
            return self.sequence_toggle_grid(cx);
        }
        self.osd(if on { "Only cameras recording" } else { "Every camera" }, cx);
        self.sequence_set_tiles(t, cx);
        cx.notify();
    }

    pub(super) fn sequence_toggle_focus(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        if seq.cameras.get(seq.active).is_none_or(|c| c.video.is_none()) {
            return self.osd("The chosen track has no pictures", cx);
        }
        let before = seq.large_shown();
        seq.focus = !(seq.grid && seq.focus);
        self.settings.sequence_grid_focus = seq.focus;
        let focus = seq.focus;
        if !seq.grid {
            return self.sequence_toggle_grid(cx);
        }
        self.sequence_layout_changed(before, cx);
        self.osd(if focus { "Chosen camera large" } else { "All cameras alike" }, cx);
        cx.notify();
    }

    /// The grid's cells for the chrome: camera index, name, whether it records now,
    /// and the size setter of the player drawing it.
    #[allow(clippy::type_complexity)]
    /// The camera heard now, for the grid's labels.
    /// The player of the chosen camera (its tile's in the grid), for what
    /// shows information about "what plays" (Media Information).
    pub(super) fn sequence_chosen_player(&self) -> &Player {
        self.sequence_chosen().1
    }

    /// The camera `sequence_chosen_player` plays: the chosen one, or the
    /// one on screen while the chosen one has no player (nothing recorded).
    fn sequence_chosen(&self) -> (Option<usize>, &Player) {
        let Some(seq) = self.sequence.as_ref() else { return (None, &self.player) };
        if seq.shown != Some(seq.active)
            && let Some(tile) = seq.tiles.iter().find(|tile| tile.camera == seq.active)
        {
            return (Some(seq.active), &tile.player);
        }
        (seq.shown.or(Some(seq.active)), &self.player)
    }

    /// Which clips have a change of their own to their picture (file,
    /// folder or camera level): "fx" for Picture settings, "LUT" for a
    /// creative look, a color transform set by hand, or exposure.
    fn sequence_clip_badges(&mut self) -> ClipBadges {
        let generation = crate::engine::media_settings::generation();
        let store = self.media_overrides.clone();
        let Some(seq) = self.sequence.as_mut() else { return Rc::default() };
        let model_key = Arc::as_ptr(&seq.model) as usize;
        if let Some((g, m, made)) = &seq.clip_badges
            && *g == generation
            && *m == model_key
        {
            return made.clone();
        }
        let store = store.read();
        let mut out = std::collections::HashMap::new();
        for clip in seq.model.tracks.iter().flat_map(|t| &t.clips) {
            if out.contains_key(&clip.path) {
                continue;
            }
            let own = store.clip_own(&clip.path);
            let mut kinds = 0;
            if own.picture.as_ref().is_some_and(|p| !p.is_neutral()) {
                kinds |= BADGE_FX;
            }
            let transform = own.color.as_ref().is_some_and(|c| {
                !matches!(c, crate::engine::color::ColorTransform::Off | crate::engine::color::ColorTransform::Auto)
            });
            let look = own.style.as_ref().is_some_and(|s| !matches!(s, crate::engine::color::Style::Off));
            if transform || look || own.exposure.is_some_and(|e| e.abs() > 1e-3) {
                kinds |= BADGE_LUT;
            }
            if kinds != 0 {
                out.insert(clip.path.clone(), kinds);
            }
        }
        let made = Rc::new(out);
        seq.clip_badges = Some((generation, model_key, made.clone()));
        made
    }

    /// A creative look set at once on the chosen camera when its picture is
    /// a grid tile's (drawn by the GPU); false when the main picture is it.
    pub(super) fn sequence_set_chosen_tile_look(&mut self, look: Option<Arc<crate::engine::color::LookTable>>) -> bool {
        let Some(camera) = self.sequence_chosen().0 else { return false };
        let main = self.sequence.as_ref().is_some_and(|s| s.shown == Some(camera));
        let Some(seq) = self.sequence.as_mut().filter(|_| !main) else { return false };
        match seq.tiles.iter_mut().find(|tile| tile.camera == camera) {
            Some(tile) => {
                tile.look = look;
                true
            }
            None => false,
        }
    }

    /// The name of the camera `sequence_chosen_player` plays.
    pub(super) fn sequence_chosen_name(&self) -> Option<String> {
        let seq = self.sequence.as_ref()?;
        let camera = self.sequence_chosen().0?;
        Some(format!("{} · {}", camera + 1, seq.cameras.get(camera)?.name))
    }

    pub(super) fn sequence_heard_camera(&self) -> Option<usize> {
        self.sequence.as_ref()?.heard()
    }

    /// What a camera's label shows besides its name, from the file its
    /// player plays: its color transform (LUT), a surveillance camera's
    /// stream (HQ/LQ), and with "Show extended info" what the file is.
    fn cell_badges(&self, camera: usize, player: &Player, records: bool) -> CellBadges {
        let lut = player.color_transform().map(|r| r.label);
        let path = player
            .with_state(|s| match &s.source {
                Some(crate::engine::MediaSource::File(path)) => Some(path.clone()),
                _ => None,
            })
            .filter(|_| records);
        // A surveillance camera's stream shown (HQ/LQ), from the file playing.
        let stream = path
            .as_deref()
            .and_then(crate::engine::audio_alignment::is_low_stream)
            .map(|low| if low { "LQ" } else { "HQ" });
        // What the file is, then how it plays now (decoding, measured
        // pictures a second and bitrate: a camera's two streams may differ,
        // and a rate may vary).
        let info = path
            .filter(|_| self.sequence_track_info())
            .and_then(|path| crate::engine::probe::cached_details(&path))
            .map(|(video, audio)| {
                let meter = self.sequence.as_ref().and_then(|seq| seq.live.get(&camera));
                (video, audio, super::live_info::live(player, meter))
            })
            .filter(|(video, audio, live)| video.is_some() || audio.is_some() || live.is_some());
        (lut, stream, info)
    }

    /// Samples each shown camera's playback for "Show extended info".
    fn sequence_measure_live(&mut self) {
        if !self.sequence_track_info() {
            return;
        }
        let Some(seq) = self.sequence.as_mut() else { return };
        let paused = seq.clock.paused || seq.backward;
        if let Some(camera) = seq.shown {
            seq.live.entry(camera).or_default().sample(&self.player, paused);
        }
        for tile in &seq.tiles {
            seq.live.entry(tile.camera).or_default().sample(&tile.player, paused);
        }
    }

    /// Whether "Show extended info" is on for this kind of sequence.
    pub(super) fn sequence_track_info(&self) -> bool {
        match &self.sequence {
            Some(seq) if seq.surveillance() => self.settings.surveillance_track_info,
            Some(_) => self.settings.sequence_track_info,
            None => false,
        }
    }

    fn sequence_toggle_track_info(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_ref() else { return };
        if seq.surveillance() {
            self.settings.surveillance_track_info = !self.settings.surveillance_track_info;
        } else {
            self.settings.sequence_track_info = !self.settings.sequence_track_info;
        }
        self.settings.save();
        cx.notify();
    }

    /// A file playing (no sequence) with Video › Extended Info on: what it
    /// is and how it plays, over its picture.
    pub(super) fn file_info_label(&self) -> Option<(usize, String, CellBadges)> {
        if self.sequence.is_some() || !self.settings.video_track_info {
            return None;
        }
        let (path, video) = self.player.with_state(|s| {
            let path = match &s.source {
                Some(crate::engine::MediaSource::File(path)) => Some(path.clone()),
                _ => None,
            };
            (path, s.video.is_some())
        });
        if !video {
            return None;
        }
        let (details_video, details_audio) =
            path.as_deref().and_then(crate::engine::probe::cached_details).unwrap_or((None, None));
        let live = super::live_info::live(&self.player, Some(&self.file_live));
        Some((0, String::new(), (None, None, Some((details_video, details_audio, live)))))
    }

    /// Samples the file playing for its extended info.
    pub(super) fn file_measure_live(&mut self) {
        if self.sequence.is_some() || !self.settings.video_track_info {
            return;
        }
        let paused = self.player.with_state(|s| s.status != crate::engine::Status::Playing);
        self.file_live.sample(&self.player, paused);
    }

    /// With one camera shown (no grid) and "Show extended info" on: its
    /// label, over the whole picture.
    pub(super) fn sequence_single_label(&self) -> Option<(usize, String, CellBadges)> {
        let seq = self.sequence.as_ref().filter(|s| !s.grid)?;
        if !self.sequence_track_info() {
            return None;
        }
        let (camera, player) = self.sequence_chosen();
        let camera = camera?;
        let t = seq.position(&self.player);
        let records = seq.cameras[camera].video.and_then(|track| seq.model.clip_at(track, t)).is_some();
        let badges = self.cell_badges(camera, player, records);
        badges.2.as_ref()?;
        Some((camera, seq.cameras[camera].name.clone(), badges))
    }

    pub(super) fn sequence_grid_cells(&self) -> Option<Vec<GridCell>> {
        let seq = self.sequence.as_ref().filter(|s| s.grid)?;
        let t = seq.position(&self.player);
        let dims = self.sequence_dims_waits();
        Some(
            seq.grid_cameras()
                .into_iter()
                .map(|camera| {
                    let records = seq.cameras[camera].video.and_then(|track| seq.model.clip_at(track, t)).is_some();
                    let waiting = if !dims {
                        false
                    } else if seq.shown == Some(camera) && seq.video.loaded.is_some() {
                        seq.video.waiting()
                    } else {
                        seq.tiles
                            .iter()
                            .any(|tile| tile.camera == camera && tile.lane.loaded.is_some() && tile.lane.waiting())
                    };
                    let player = match seq.tiles.iter().find(|tile| tile.camera == camera) {
                        Some(tile) => &tile.player,
                        None => &self.player,
                    };
                    let setter: SizeSetter = Box::new(player.sizes_setter());
                    let badges = self.cell_badges(camera, player, records);
                    (camera, seq.cameras[camera].name.clone(), records, waiting, badges, setter)
                })
                .collect(),
        )
    }

    /// Marks the grid's pictures as drawn (called as the window renders).
    pub(super) fn sequence_mark_painted(&mut self) {
        if let Some(seq) = self.sequence.as_mut() {
            for tile in &mut seq.tiles {
                tile.painted |= tile.frame.is_some();
            }
        }
    }

    /// Events from the sound's own player.
    fn on_sequence_audio_wake(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let mut drawn = false;
        let mut arrived = seq.thumbs.loaded()
            || seq.channel_waves.has_arrivals()
            || seq.waves.has_arrivals()
            || !seq.channels_inbox.lock().is_empty();
        for tile in &mut seq.tiles {
            if let Some(f) = tile.player.take_frame()
                && let position = f.position
                && let Some(buf) = image::RgbaImage::from_raw(f.width + 2 * f.pad, f.height + 2 * f.pad, f.bgra)
            {
                arrived |= tile.lane.saw(position);
                let img = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buf)]));
                if let Some(old) = tile.frame.replace(img)
                    && tile.painted
                {
                    self.retired.push_back((old.id, super::player::RETIRE_AFTER));
                }
                tile.painted = false;
                tile.size = (f.width, f.height);
                tile.shape = f.shape;
                tile.pad = f.pad;
                tile.backdrop = f.backdrop;
                tile.look = f.look.clone().or_else(|| tile.player.gpu_look());
                tile.frames_taken += 1;
                drawn = true;
            }
            for event in tile.player.drain_events() {
                match event {
                    PlayerEvent::EndOfFile | PlayerEvent::Error(_) => tile.lane.loaded = None,
                    PlayerEvent::Advanced(src) => tile.lane.advanced(&seq.model, &src),
                    _ => {}
                }
            }
        }
        // Parked cameras playing on: no pictures, but their ends count.
        for (tile, _) in &mut seq.parked {
            for event in tile.player.drain_events() {
                match event {
                    PlayerEvent::EndOfFile | PlayerEvent::Error(_) => tile.lane.loaded = None,
                    PlayerEvent::Advanced(src) => tile.lane.advanced(&seq.model, &src),
                    _ => {}
                }
            }
        }
        if drawn {
            self.picture.update(cx, |_, cx| cx.notify());
        }
        if arrived {
            cx.notify();
        }
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some(player) = seq.audio_player.as_mut() else {
            return self.sequence_tick(cx);
        };
        // It plays sound only; pictures would be decoded for nothing.
        let _ = player.take_frame();
        for event in player.drain_events() {
            match event {
                PlayerEvent::EndOfFile => seq.sound.loaded = None,
                PlayerEvent::Advanced(src) => seq.sound.advanced(&seq.model, &src),
                PlayerEvent::Error(error) => {
                    if let Some(clip) = seq.sound.clip(&seq.model) {
                        log::warn!("sequence: could not play {}: {error}", clip.path.display());
                    }
                    seq.sound.loaded = None;
                }
                _ => {}
            }
        }
        self.sequence_tick(cx);
    }

    /// The timeline position, while a sequence plays.
    pub(super) fn sequence_position(&self) -> Option<f64> {
        Some(self.sequence.as_ref()?.position(&self.player))
    }

    /// Whether the sound comes from a player of its own (the picture's is
    /// silenced), also where that source has no recording: silence there,
    /// so what the track holds (an applause track's applause) is heard
    /// alone.
    pub(super) fn sequence_owns_audio(&self) -> bool {
        self.sequence.as_ref().is_some_and(|s| s.sound.loaded.is_some() || s.sound_track().is_some())
    }

    /// Whether the sequence is paused, while one plays.
    pub(super) fn sequence_paused_state(&self) -> Option<bool> {
        self.sequence.as_ref().map(|s| s.clock.paused && s.hold.is_none())
    }

    pub(super) fn sequence_paused(&self) -> bool {
        self.sequence.as_ref().is_some_and(|s| s.clock.paused && s.hold.is_none())
    }

    pub(super) fn sequence_set_paused(&mut self, paused: bool) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.hold = None;
        seq.picture_wait = None;
        seq.clock.set(t);
        seq.clock.paused = paused;
        if seq.video.loaded.is_some() {
            self.player.set_paused(paused);
        }
        if let Some(player) = seq.audio_player.as_mut()
            && seq.sound.loaded.is_some()
        {
            player.set_paused(paused);
        }
        for tile in &mut seq.tiles {
            tile.wait = None;
            if tile.lane.loaded.is_some() {
                tile.player.set_paused(paused);
            }
        }
        for (tile, since) in &mut seq.parked {
            if tile.lane.loaded.is_some() && (paused || since.elapsed() < PARKED_PLAYING) {
                tile.player.set_paused(paused);
            }
        }
    }

    pub(super) fn sequence_toggle_pause(&mut self, cx: &mut Context<Self>) {
        let paused = self.sequence_paused();
        self.sequence_set_paused(!paused);
        cx.notify();
    }

    /// Goes to timeline time `t`: the picture of the camera to show then, and the sound.
    pub(super) fn sequence_seek(&mut self, t: f64, cx: &mut Context<Self>) {
        // A stretch being recorded ends where a jump leaves it (a camera
        // switch opens the camera where it is: no jump).
        if self.sequence.as_ref().is_some_and(|s| s.program.pass_open())
            && let Some(now) = self.sequence_position()
            && (t - now).abs() > 0.5
        {
            self.program_end_pass(now, cx);
        }
        let speed = self.player.speed();
        let wait_on_jump = self.settings.sequence_wait_on_jump;
        let follow = self.settings.sequence_follow;
        self.sequence_dim_later(cx);
        let (quality, low_cells) = (self.settings.stream_quality, self.settings.adaptive_low_cells);
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.set_quality(quality, low_cells);
        let model = seq.model.clone();
        let (lo, hi) = seq.bounds();
        let t = t.clamp(lo, hi);
        if seq.page_to(t, follow, true) {
            cx.notify();
        }
        let camera = seq.camera_at(t);
        let video_track = seq.cameras.get(camera).and_then(SequencePlayback::camera_track);
        let shown_before = seq.shown;
        seq.shown = Some(camera);
        let sound_track = seq.sound_track();
        // Playing (or already waiting from a jump before), with the setting
        // on: wait again, paused, until every camera shows its picture
        // there. Otherwise everything starts at once, and slower pictures
        // join as they catch up (their players are kept in step, see
        // `Lane::go`); one that comes in ahead of the sound stands still
        // until the sound gets there (`sequence_tick`).
        let holding = wait_on_jump && (!seq.clock.paused || seq.hold.is_some());
        let paused = holding || (seq.clock.paused && seq.hold.is_none());
        seq.hold = holding.then(Instant::now);
        seq.picture_wait = None;
        seq.clock = Clock { at: t, since: Instant::now(), paused, speed };
        let pictures = model.clip_at_opt(video_track, t).is_some() && seq.cameras[camera].video.is_some();
        let has_video = seq.video.go(&model, &mut self.player, video_track, t, paused);
        let has_sound = match seq.audio_player.as_mut() {
            Some(player) => seq.sound.go(&model, player, sound_track, t, paused),
            None => false,
        };
        // Another track chosen for the sound: the picture's own stays quiet,
        // even where that track has no recording (silence there, not some
        // other camera's sound).
        self.player.set_hushed(has_sound || sound_track.is_some());
        for tile in &mut seq.tiles {
            let track = seq.cameras[tile.camera].video;
            tile.wait = None;
            tile.lane.go(&model, &mut tile.player, track, t, paused);
        }
        seq.jumped = Instant::now();
        let has_video = has_video || seq.tiles.iter().any(|tile| tile.lane.loaded.is_some());
        if !has_video && !has_sound {
            if seq.skip_gaps
                // (Only within the bounds: one past them would be brought
                // back to the same place, for ever.)
                && let Some(next) =
                    model.next_recording(&seq.playing_tracks(), t).filter(|next| *next > t && *next <= hi)
            {
                return self.sequence_seek(next, cx);
            }
            // Past the last recording there is nothing to wait for.
            if t >= model.duration() || t >= hi {
                seq.hold = None;
                seq.clock.paused = true;
            }
        }
        // No picture to show (a gap, or a recorder): don't leave the last one on screen.
        if !pictures || shown_before != Some(camera) && !has_video {
            let old = self.frame.take();
            self.retire_frame(old);
        }
        // Nothing to wait for (only sound, or a gap): play on at once.
        self.sequence_release_hold();
        cx.notify();
    }

    /// Shows camera `index` (an index into the sequence's cameras) from the current moment.
    /// The cut on the program lane under `position` (a few pixels either side).
    fn program_cut_at(&self, position: gpui::Point<Pixels>) -> Option<usize> {
        let seq = self.sequence.as_ref()?;
        seq.source.as_ref()?;
        let bounds = seq.lanes.get();
        let y = f32::from(position.y - bounds.top());
        if !(RULER_H + MARKER_H..RULER_H + MARKER_H + PROGRAM_H).contains(&y) {
            return None;
        }
        let w = f32::from(bounds.size.width).max(1.);
        let (a, b) = seq.view;
        let x = f32::from(position.x - bounds.left());
        let x_of = |t: f64| ((t - a) / (b - a).max(1e-3)) as f32 * w;
        seq.program
            .cuts
            .iter()
            .enumerate()
            .skip(1)
            .map(|(i, c)| (i, (x_of(c.at) - x).abs()))
            .filter(|(_, d)| *d <= 4.)
            .min_by(|p, q| p.1.total_cmp(&q.1))
            .map(|(i, _)| i)
    }

    pub(super) fn sequence_set_camera(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let lane = self.sequence_lane_h();
        let Some(seq) = self.sequence.as_mut() else { return };
        if index >= seq.cameras.len() {
            return;
        }
        if !seq.shows(index) {
            let name = seq.cameras[index].name.clone();
            return self.osd(format!("{name} isn't at the location shown"), cx);
        }
        if !self.program_switching {
            self.program_camera_chosen(index, t, cx);
        }
        let Some(seq) = self.sequence.as_mut() else { return };
        let before = seq.large_shown();
        seq.active = index;
        // Its lane in sight.
        let rows_h = Self::sequence_rows_h(seq, lane);
        let top = seq.camera_row(index).unwrap_or(0) as f32 * lane;
        seq.lane_scroll = seq.lane_scroll.min(top).max(top + lane - rows_h).max(0.);
        let name = seq.cameras[index].name.clone();
        if seq.grid {
            // Only the frame and the sound move: `sequence_tick` brings the sound over.
            let records = seq.cameras[index].video.and_then(|track| seq.model.clip_at(track, t)).is_some();
            let note = if records { "" } else { " · not recording now" };
            if !self.program_switching {
                self.osd(format!("Camera {} · {name}{note}", index + 1), cx);
            }
            self.sequence_layout_changed(before, cx);
            self.sequence_tick(cx);
            cx.notify();
            return;
        }
        if self.program_switching {
        } else if seq.camera_at(t) != index {
            self.osd(format!("Camera {} · {name} · not recording now", index + 1), cx);
        } else {
            self.osd(format!("Camera {} · {name}", index + 1), cx);
        }
        self.sequence_switch_picture(t, cx);
    }

    /// Changes only the picture at `t`; the sound plays on undisturbed.
    fn sequence_switch_picture(&mut self, t: f64, cx: &mut Context<Self>) {
        self.sequence_dim_later(cx);
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.shown = Some(seq.camera_at(t));
        self.sequence_set_tiles(t, cx);
        let Some(seq) = self.sequence.as_mut() else { return };
        if !seq.separate_sound() {
            return self.sequence_seek(t, cx);
        }
        let model = seq.model.clone();
        let camera = seq.camera_at(t);
        seq.shown = Some(camera);
        let track = seq.cameras.get(camera).and_then(SequencePlayback::camera_track);
        if seq.video.loaded.is_some() && !seq.video.stale(&model, t, track) {
            // Already playing there: leave the picture alone.
            cx.notify();
            return;
        }
        if self.sequence_take_ahead(t) {
            cx.notify();
            return;
        }
        let Some(seq) = self.sequence.as_mut() else { return };
        let paused = seq.clock.paused;
        // The sound plays on while the picture's file opens: aim where it will be by then.
        let lead = if paused || seq.sound.loaded.is_none() { 0.0 } else { seq.lead };
        let has_video = seq.video.go(&model, &mut self.player, track, t + lead, paused);
        if !has_video || seq.cameras[camera].video.is_none() {
            let old = self.frame.take();
            self.retire_frame(old);
        }
        cx.notify();
    }

    /// Alt+number: the sound from track `index` of the panel.
    pub(super) fn sequence_audio_key(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_ref() else { return };
        if index < seq.cameras.len() {
            self.sequence_set_audio(AudioSource::Camera(index), cx);
        }
    }

    /// Takes the sound from camera `index`, or from the camera on screen.
    pub(super) fn sequence_set_audio(&mut self, source: AudioSource, cx: &mut Context<Self>) {
        self.sequence_listen(source, None, cx);
    }

    /// Takes the sound from camera `index` (only its `channel`, if one), or
    /// from the camera on screen.
    pub(super) fn sequence_listen(
        &mut self,
        source: AudioSource,
        channel: Option<AudioChannel>,
        cx: &mut Context<Self>,
    ) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_mut() else { return };
        if seq.audio == source && seq.listen == channel {
            return;
        }
        seq.set_audio(source, channel);
        self.settings.sequence_audio_from_reference = source != AudioSource::FollowVideo;
        let label = match source {
            AudioSource::FollowVideo => "Audio follows video".to_owned(),
            AudioSource::Camera(i) => {
                match seq.channels.get(&i).and_then(|c| c.iter().find(|c| Some(c.channel) == channel)) {
                    Some(c) => format!("Audio from {} · {} alone", seq.cameras[i].name, c.label),
                    None => format!("Audio from {}", seq.cameras[i].name),
                }
            }
        };
        self.sequence_set_audio_player(cx);
        self.sequence_seek(t, cx);
        self.osd(label, cx);
    }

    /// The timeline only where there are recordings, or whole days.
    fn sequence_toggle_content_only(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.content_only = !seq.content_only;
        if seq.surveillance() {
            self.settings.surveillance_content_only = seq.content_only;
        } else {
            self.settings.sequence_content_only = seq.content_only;
        }
        seq.view = seq.clamp_view(seq.view);
        if seq.content_only {
            seq.view = seq.fit_all();
        }
        self.settings.save();
        cx.notify();
    }

    /// Shows the cameras of `location` only (again: every camera), with the
    /// sound of its own reference when the sound comes from the reference.
    pub(super) fn sequence_show_location(&mut self, location: String, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_mut() else { return };
        let location = (seq.location.as_ref() != Some(&location)).then_some(location);
        seq.location = location.clone();
        seq.set_rows();
        seq.lane_scroll = 0.;
        if !seq.shows(seq.active) {
            let first = seq.rows.iter().copied().find(|&i| seq.cameras[i].video.is_some());
            seq.active = first.or(seq.rows.first().copied()).unwrap_or(seq.active);
        }
        if matches!(seq.audio, AudioSource::Camera(i) if !seq.shows(i))
            || (matches!(seq.audio, AudioSource::Camera(_)) && seq.reference_camera_here().is_some())
        {
            let here = seq.reference_camera_here().map_or(AudioSource::FollowVideo, AudioSource::Camera);
            seq.set_audio(here, None);
        }
        seq.recording = seq.recording_at(t);
        let (active, grid) = (seq.active, seq.grid);
        if grid {
            self.sequence_set_tiles(t, cx);
        }
        let was = self.program_switching;
        self.program_switching = true;
        self.sequence_set_camera(active, cx);
        self.program_switching = was;
        self.sequence_set_audio_player(cx);
        self.sequence_seek(t, cx);
        self.osd(location.map_or_else(|| "Every location".to_owned(), |l| format!("Location · {l}")), cx);
    }

    /// Jumps to the next or previous recording of the camera on screen.
    pub(super) fn sequence_step_recording(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_ref() else { return };
        let model = seq.model.clone();
        let Some(track) = seq.cameras.get(seq.active).and_then(SequencePlayback::camera_track) else { return };
        let clips = &model.tracks[track].clips;
        let target = if forward {
            model.next_clip(track, t).map(|i| clips[i].start)
        } else {
            // Within the first seconds of a clip, the one before; otherwise its start.
            let current = model.clip_at(track, t).filter(|&i| t - clips[i].start > 2.0);
            current.map(|i| clips[i].start).or_else(|| {
                let before = model.clip_at(track, t).map_or(t, |i| clips[i].start - 0.001);
                model.clip_at(track, before).or_else(|| model.previous_clip(track, before)).map(|i| clips[i].start)
            })
        };
        match target {
            Some(t) => self.sequence_seek(t, cx),
            None => self.osd(if forward { "No later recording" } else { "No earlier recording" }, cx),
        }
    }

    /// The kinds of event in a sequence (`Marker::kind`) with their colors,
    /// in the order the user put them (`Settings::event_order`), then as
    /// they first come.
    fn event_legend(&self, model: &Sequence) -> Vec<(String, String)> {
        let mut legend: Vec<(String, String)> = Vec::new();
        for marker in &model.markers {
            let kind = marker.kind();
            if !legend.iter().any(|(k, _)| *k == kind) {
                legend.push((kind, marker.color.clone()));
            }
        }
        let order = &self.settings.event_order;
        legend.sort_by_key(|(kind, _)| order.iter().position(|k| k == kind).unwrap_or(usize::MAX));
        legend
    }

    /// Each kind of event's place in the legend: lower is drawn over higher.
    fn event_ranks(&self, model: &Sequence) -> std::collections::HashMap<String, usize> {
        self.event_legend(model).into_iter().enumerate().map(|(i, (kind, _))| (kind, i)).collect()
    }

    /// While a track's name is held: the pointer anywhere moves it, and
    /// letting go ends it.
    fn track_pointer(window: &mut Window, view: gpui::WeakEntity<Self>) {
        let moved = view.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
            if phase != gpui::DispatchPhase::Bubble {
                return;
            }
            let _ = moved.update(cx, |this, cx| {
                if ev.pressed_button != Some(MouseButton::Left) {
                    if let Some(seq) = this.sequence.as_mut() {
                        seq.track_held = None;
                    }
                    return cx.notify();
                }
                this.track_move(f32::from(ev.position.y), cx);
            });
        });
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
            if phase != gpui::DispatchPhase::Bubble || ev.button != MouseButton::Left {
                return;
            }
            let _ = view.update(cx, |this, cx| {
                if let Some(seq) = this.sequence.as_mut()
                    && let Some((_, _, moved)) = seq.track_held.take()
                {
                    if moved {
                        seq.track_moved = Some(Instant::now());
                    }
                    cx.notify();
                }
            });
        });
    }

    /// The tracks back in the timeline's own order.
    fn sequence_reset_track_order(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.track_order.clear();
        seq.set_rows();
        self.settings.sequence_track_order.remove(&seq.key);
        self.settings.save();
        if seq.grid
            && seq.arrangement().is_none()
            && let Some(t) = self.sequence_position()
        {
            self.sequence_set_tiles(t, cx);
        }
        cx.notify();
    }

    /// The held track goes to the row under the pointer (once it has moved
    /// a few pixels): before the track there going up, after it going down.
    /// Only among its own location's tracks; kept for the sequence.
    fn track_move(&mut self, y: f32, cx: &mut Context<Self>) {
        let lane = self.sequence_lane_h();
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some((held, from, moved)) = seq.track_held else { return };
        if !moved && (y - from).abs() < 4. {
            return;
        }
        seq.track_held = Some((held, from, true));
        let top = f32::from(seq.names_bounds.get().origin.y);
        if seq.rows.is_empty() {
            return;
        }
        let row = (((y - top + seq.lane_scroll) / lane).floor().max(0.) as usize).min(seq.rows.len() - 1);
        let target = seq.rows[row];
        if target == held || seq.cameras[target].location != seq.cameras[held].location {
            return;
        }
        // Every track in the order shown now (those of locations not
        // shown too), then the held one moved.
        let order = seq.model.location_names();
        let rank = |c: &Camera| {
            let name = c.location.as_deref().unwrap_or(crate::sequence::OTHER_LOCATION);
            order.iter().position(|o| o == name).unwrap_or(order.len())
        };
        let placed = |c: &Camera| seq.track_order.iter().position(|n| *n == c.name).unwrap_or(usize::MAX);
        let mut all: Vec<usize> = (0..seq.cameras.len()).collect();
        all.sort_by_key(|&i| (rank(&seq.cameras[i]), placed(&seq.cameras[i])));
        let (Some(a), Some(b)) = (all.iter().position(|&i| i == held), all.iter().position(|&i| i == target)) else {
            return;
        };
        all.remove(a);
        all.insert(b, held);
        seq.track_order = all.iter().map(|&i| seq.cameras[i].name.clone()).collect();
        seq.set_rows();
        self.settings.sequence_track_order.insert(seq.key.clone(), seq.track_order.clone());
        self.settings.save();
        if seq.grid
            && seq.arrangement().is_none()
            && let Some(t) = self.sequence_position()
        {
            self.sequence_set_tiles(t, cx);
        }
        cx.notify();
    }

    /// While a legend entry is held: moved past half its neighbour's width,
    /// they swap places; let go without a swap, it was a click (hide/show).
    fn legend_pointer(window: &mut Window, view: gpui::WeakEntity<Self>) {
        let moved = view.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
            if phase != gpui::DispatchPhase::Bubble {
                return;
            }
            let _ = moved.update(cx, |this, cx| {
                if ev.pressed_button != Some(MouseButton::Left) {
                    if let Some(seq) = this.sequence.as_mut() {
                        seq.legend_held = None;
                    }
                    return cx.notify();
                }
                this.legend_move(f32::from(ev.position.x), cx);
            });
        });
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
            if phase != gpui::DispatchPhase::Bubble || ev.button != MouseButton::Left {
                return;
            }
            let _ = view.update(cx, |this, cx| {
                if this.sequence.as_mut().and_then(|s| s.legend_held.take()).is_some() {
                    cx.notify();
                }
            });
        });
    }

    /// The held entry follows the pointer through the legend: past a
    /// neighbour's middle they swap places, past the next one's too, and
    /// back again the other way. Places are worked out from the entries'
    /// widths, not from a layout that may not have caught up yet.
    fn legend_move(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_ref() else { return };
        let Some((kind, last)) = seq.legend_held.clone() else { return };
        let mut legend: Vec<String> = self.event_legend(&seq.model).into_iter().map(|(k, _)| k).collect();
        let shown = legend.len().min(6);
        let bounds = seq.legend_bounds.borrow().clone();
        let mut widths = Vec::with_capacity(shown);
        for k in &legend[..shown] {
            let Some(b) = bounds.get(k) else { return };
            widths.push((k.clone(), f32::from(b.size.width)));
        }
        let start =
            legend[..shown].iter().filter_map(|k| bounds.get(k)).map(|b| f32::from(b.left())).fold(f32::MAX, f32::min);
        // The gap between entries, as laid out.
        let gap = match (legend.first().and_then(|k| bounds.get(k)), legend.get(1).and_then(|k| bounds.get(k))) {
            (Some(a), Some(b)) if shown > 1 => (f32::from(b.left()) - f32::from(a.right())).abs().min(16.),
            _ => 4.,
        };
        let lefts = |order: &[(String, f32)]| {
            let mut at = start;
            order
                .iter()
                .map(|(k, w)| {
                    let left = at;
                    at += w + gap;
                    (k.clone(), left)
                })
                .collect::<std::collections::HashMap<_, _>>()
        };
        let before = lefts(&widths);
        let mut moved = false;
        let mut swapped = last;
        loop {
            let Some(i) = widths.iter().position(|(k, _)| *k == kind) else { return };
            let now = lefts(&widths);
            // A quarter into a neighbour swaps; back the way it last
            // swapped only once the pointer has come back 8 px (a narrow
            // entry beside a wide one would swap to and fro otherwise).
            let into = |j: usize, dir: f32| {
                let (left, w) = (now[&widths[j].0], widths[j].1);
                if dir < 0. { x < left + w * 0.75 } else { x > left + w * 0.25 }
            };
            let back_ok = |dir: i8| last.is_none_or(|(lx, ld)| ld != -dir || (x - lx) * f32::from(dir) >= 8.);
            if i > 0 && into(i - 1, -1.) && back_ok(-1) {
                widths.swap(i, i - 1);
                swapped = Some((x, -1));
            } else if i + 1 < widths.len() && into(i + 1, 1.) && back_ok(1) {
                widths.swap(i, i + 1);
                swapped = Some((x, 1));
            } else {
                break;
            }
            moved = true;
        }
        if !moved {
            return;
        }
        let after = lefts(&widths);
        let order: Vec<String> = widths.iter().map(|(k, _)| k.clone()).collect();
        legend.splice(..shown, order);
        // Kinds of other sequences keep their places after these.
        let kept = &mut self.settings.event_order;
        kept.retain(|k| !legend.contains(k));
        legend.append(kept);
        *kept = legend;
        self.settings.save();
        let Some(seq) = self.sequence.as_mut() else { return };
        let now = Instant::now();
        for (k, left) in &after {
            let shift = before[k] - left;
            if shift.abs() > 0.5 {
                // From where it shows now (mid-slide, perhaps) to its place.
                let showing = seq.legend_slides.get(k).map_or(0., |(from, at)| {
                    let t = (at.elapsed().as_secs_f32() / LEGEND_SLIDE.as_secs_f32()).min(1.);
                    from * (1. - t) * (1. - t)
                });
                seq.legend_slides.insert(k.clone(), (shift + showing, now));
            }
        }
        seq.legend_held = Some((kind, swapped));
        cx.notify();
    }

    /// Hides or shows a kind of event on timelines.
    fn toggle_event_kind(&mut self, kind: &str, cx: &mut Context<Self>) {
        let hidden = &mut self.settings.hidden_event_kinds;
        match hidden.iter().position(|k| k == kind) {
            Some(i) => {
                hidden.remove(i);
            }
            None => hidden.push(kind.to_owned()),
        }
        if let Some(seq) = self.sequence.as_mut() {
            seq.hover_marker = None;
        }
        self.settings.save();
        cx.notify();
    }

    /// Jumps to the next or previous event (events starting within 3 s of
    /// each other count as one: a person and a car seen together).
    pub(super) fn sequence_step_marker(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_ref() else { return };
        let hidden = &self.settings.hidden_event_kinds;
        let location = seq.location.as_deref();
        let markers: Vec<&crate::sequence::Marker> = seq
            .model
            .markers
            .iter()
            .filter(|m| !hidden.contains(&m.kind()) && super::marking::marker_shown(m, location))
            .collect();
        // Without events, the cuts between recordings.
        if markers.is_empty() {
            return self.sequence_step_recording(forward, cx);
        }
        let found = if forward {
            markers.iter().position(|m| m.start > t + 3.0)
        } else {
            // Back to the start of the event playing, unless it just began.
            markers.iter().rposition(|m| m.start < t - 3.0).map(|mut i| {
                while i > 0 && markers[i].start - markers[i - 1].start <= 3.0 {
                    i -= 1;
                }
                i
            })
        };
        match found {
            Some(i) => {
                let start = markers[i].start;
                let names: Vec<&str> = markers[i..]
                    .iter()
                    .take_while(|m| m.start - start <= 3.0)
                    .map(|m| m.name.as_str())
                    .fold(Vec::new(), |mut names, name| {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                        names
                    });
                let label = format!("{} · {}", names.join(" + "), seq.model.clock_label(start));
                self.sequence_seek_exact(start, cx);
                self.osd(label, cx);
            }
            None => self.osd(if forward { "No later event" } else { "No earlier event" }, cx),
        }
    }

    /// One frame on or back for every camera together, paused: from the
    /// frame last stepped to (the pictures' own times differ by camera).
    pub(super) fn sequence_frame_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(position) = self.sequence_position() else { return };
        if !self.sequence_paused() {
            self.sequence_set_paused(true);
        }
        let Some(seq) = self.sequence.as_ref() else { return };
        let fps = if seq.model.fps > 1.0 { seq.model.fps } else { 25.0 };
        // Paused, the clock holds where the last step (or jump) went.
        let at = if seq.clock.paused && seq.hold.is_none() { seq.clock.at } else { position };
        let frame = (at * fps).round() + if forward { 1.0 } else { -1.0 };
        self.sequence_seek_exact(frame / fps, cx);
    }

    /// Where a marker set now goes: the playhead, on the sequence's frames.
    pub(super) fn sequence_marker_time(&self) -> Option<f64> {
        let position = self.sequence_position()?;
        let seq = self.sequence.as_ref()?;
        let fps = if seq.model.fps > 1.0 { seq.model.fps } else { 25.0 };
        let at = if seq.clock.paused && seq.hold.is_none() { seq.clock.at } else { position };
        Some((at * fps).round() / fps)
    }

    /// Whether `marker` came with a file NAVP doesn't change.
    pub(super) fn sequence_marker_fixed(&self, marker: &crate::sequence::Marker) -> bool {
        self.sequence.as_ref().is_some_and(|seq| seq.fixed_markers.contains(marker))
    }

    /// The sequence's markers are now `markers`: saved into its file (NAVP's),
    /// or the user's own of them into NAVP's store.
    pub(super) fn sequence_set_markers(&mut self, markers: Vec<crate::sequence::Marker>) -> anyhow::Result<()> {
        let Some(seq) = self.sequence.as_mut() else { return Ok(()) };
        Arc::make_mut(&mut seq.model).markers = markers.clone();
        match &seq.source {
            Some(source) if seq.model.navp_made && seq.fixed_markers.is_empty() => {
                crate::sequence::write_markers(source, &markers, seq.model.fps)
            }
            _ => {
                let own = markers.into_iter().filter(|m| !seq.fixed_markers.contains(m)).collect();
                self.marker_store.set(Path::new(&seq.key), own);
                Ok(())
            }
        }
    }

    /// Whether the sequence open is a surveillance one (by the wall clock, no reference sound).
    pub(super) fn sequence_is_surveillance(&self) -> bool {
        self.sequence.as_ref().is_some_and(SequencePlayback::surveillance)
    }

    /// Where the first recording starts.
    pub(super) fn sequence_start(&self) -> f64 {
        self.sequence.as_ref().map_or(0.0, SequencePlayback::start)
    }

    /// Goes to exactly `t`, even between recordings (a click, an event, a typed time).
    /// Backward play at timeline time `t`, `rate` times real time: each
    /// camera plays backward in its own player (decoding whole GOPs ahead,
    /// as a file does) rather than being sought picture by picture. Here a
    /// camera is opened at the clip it has at `t`, started backward once
    /// there, and brought back if it drifted; one without a clip stops.
    pub(super) fn sequence_reverse_tick(&mut self, t: f64, rate: f64, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.backward = true;
        seq.hold = None;
        seq.picture_wait = None;
        seq.clock.set(t);
        seq.clock.paused = true;
        let model = seq.model.clone();
        // The camera on screen, as at that time.
        let camera = seq.camera_at(t);
        seq.shown = Some(camera);
        let track = seq.cameras.get(camera).and_then(SequencePlayback::camera_track);
        if !reverse_lane(&mut seq.video, &model, &mut self.player, track, t, rate) {
            // Nothing recorded there: no picture.
            let old = self.frame.take();
            self.retire_frame(old);
        }
        let Some(seq) = self.sequence.as_mut() else { return };
        let cameras = seq.cameras.clone();
        for tile in &mut seq.tiles {
            let track = cameras.get(tile.camera).and_then(SequencePlayback::camera_track);
            reverse_lane(&mut tile.lane, &model, &mut tile.player, track, t, rate);
        }
        cx.notify();
    }

    /// Backward play is over at timeline time `t`: the cameras stop where
    /// they are (each goes to the picture it showed), and the sound, which
    /// stood still, goes there.
    pub(super) fn sequence_end_backward(&mut self) {
        let Some(seq) = self.sequence.as_mut() else { return };
        if !seq.backward {
            return;
        }
        seq.backward = false;
        let t = seq.clock.position();
        if self.player.reversing() {
            self.player.set_reverse(None);
        }
        for tile in &mut seq.tiles {
            if tile.player.reversing() {
                tile.player.set_reverse(None);
            }
        }
        let model = seq.model.clone();
        if let Some(player) = seq.audio_player.as_mut()
            && seq.sound.loaded.is_some()
        {
            let track = seq.sound.track;
            seq.sound.go(&model, player, track, t, true);
        }
    }

    /// Drops the sound made for another speed: the player it comes from
    /// goes back to where it is; the cameras are left alone.
    pub(super) fn sequence_flush_sound(&mut self) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let sound = seq.audio_player.as_mut().unwrap_or(&mut self.player);
        let t = sound.position();
        sound.seek(t, false, true);
    }

    pub(super) fn sequence_seek_exact(&mut self, t: f64, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let skip = seq.skip_gaps;
        seq.skip_gaps = false;
        self.sequence_seek(t, cx);
        if let Some(seq) = self.sequence.as_mut() {
            seq.skip_gaps = skip;
        }
    }

    /// Goes to the first recording.
    pub(super) fn sequence_go_to_start(&mut self, cx: &mut Context<Self>) {
        let Some(start) = self.sequence.as_ref().map(SequencePlayback::start) else { return };
        self.sequence_seek(start, cx);
    }

    /// Jump to Time in a sequence: a time of day (on the playhead's day) or a timecode.
    pub(super) fn sequence_jump_to_clock(&mut self, seconds: f64, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_ref() else { return };
        let target = match seq.model.wall_clock {
            Some(w) => {
                let day_start = ((w as f64 + t) / DAY).floor() * DAY - w as f64;
                day_start + seconds
            }
            None => seconds - seq.model.start_timecode,
        };
        let label = seq.model.clock_label(target);
        self.sequence_seek_exact(target, cx);
        self.osd(label, cx);
    }

    /// The Jump to Time field's starting text.
    pub(super) fn sequence_clock_text(&self) -> Option<String> {
        let seq = self.sequence.as_ref()?;
        Some(seq.model.clock_label(self.sequence_position()?))
    }

    pub(super) fn sequence_seek_relative(&mut self, secs: f64, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        self.sequence_seek(t + secs, cx);
        if let Some(seq) = self.sequence.as_ref() {
            let label = seq.model.clock_label(t + secs);
            self.osd(label, cx);
        }
    }

    pub(super) fn sequence_toggle_skip_gaps(&mut self, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.skip_gaps = !seq.skip_gaps;
        self.settings.sequence_skip_gaps = seq.skip_gaps;
        let skip = seq.skip_gaps;
        if skip && seq.video.loaded.is_none() && seq.sound.loaded.is_none() && !seq.clock.paused {
            self.sequence_seek(t, cx);
        }
        self.osd(if skip { "Skip gaps: on" } else { "Skip gaps: off" }, cx);
    }

    /// Keeps the sequence moving: ends trimmed clips, crosses gaps, switches
    /// back to the chosen camera when it starts recording, keeps the picture
    /// in step with the sound and queues the next clip of a continuous
    /// recording. Called on every engine wake and from the UI tick.
    pub(super) fn sequence_tick(&mut self, cx: &mut Context<Self>) {
        // Backward play keeps the cameras itself.
        if self.sequence.as_ref().is_some_and(|s| s.backward) {
            return;
        }
        // Another stream chosen (Preferences, the panel), or the grid
        // changed so that it asks for another: open it where we are.
        let (quality, low_cells) = (self.settings.stream_quality, self.settings.adaptive_low_cells);
        if self.sequence.as_ref().is_some_and(|s| s.quality_differs(quality, low_cells))
            && let Some(t) = self.sequence_position()
        {
            self.sequence_seek_exact(t, cx);
        }
        self.sequence_release_layout(cx);
        self.sequence_release_hold();
        self.sequence_frame_tick();
        self.sequence_measure_live();
        self.program_tick(cx);
        // Only cameras recording: the grid follows them as they start and stop.
        if let Some(t) = self.sequence_position()
            && let Some(seq) = self.sequence.as_mut()
            && seq.recording_only
        {
            let now = seq.recording_at(t);
            if now != seq.recording {
                seq.recording = now;
                if seq.grid {
                    self.sequence_set_tiles(t, cx);
                    cx.notify();
                }
            }
        }
        if let Some(seq) = self.sequence.as_mut() {
            for (tile, since) in &mut seq.parked {
                if since.elapsed() > PARKED_PLAYING && !tile.player.paused() {
                    tile.player.set_paused(true);
                }
            }
        }
        if let Some(seq) = self.sequence.as_mut()
            && seq.parked.iter().any(|(_, since)| since.elapsed() > PARKED_FOR)
        {
            let (old, keep): (Vec<_>, Vec<_>) =
                std::mem::take(&mut seq.parked).into_iter().partition(|(_, since)| since.elapsed() > PARKED_FOR);
            seq.parked = keep;
            for (tile, _) in old {
                if let Some(frame) = tile.frame
                    && tile.painted
                {
                    self.retired.push_back((frame.id, super::player::RETIRE_AFTER));
                }
            }
        }
        let Some(seq) = self.sequence.as_mut() else { return };
        let model = seq.model.clone();
        seq.video.settle(&model, &self.player);
        if let Some(player) = seq.audio_player.as_mut() {
            seq.sound.settle(&model, player);
            // The sound's player follows the main one's controls.
            player.set_volume(self.player.volume());
            player.set_muted(self.player.muted());
            if (player.speed() - self.player.speed()).abs() > 1e-6 {
                player.set_speed(self.player.speed());
            }
        }
        let hushed = seq.sound.loaded.is_some() || seq.sound_track().is_some();
        if self.player.hushed() && !hushed && seq.video.loaded.is_some() && !seq.clock.paused {
            // Its own sound is heard again, and drives its clock again (see
            // `SessionCtx::audio_is_master`): bring the two together.
            self.player.seek(self.player.position(), false, true);
        }
        self.player.set_hushed(hushed);
        let t = seq.position(&self.player);
        if seq.clock.paused {
            seq.clock.set(t);
            // The grid's cameras still settle where they were sent (exact
            // seeks while paused, backward play): until then they count as
            // seeking, and backward play waits for them.
            for tile in &mut seq.tiles {
                tile.lane.settle(&model, &tile.player);
            }
            // Paused, the position still shifts a little by itself (a seek
            // lands on its frame's time, another player leads, a picture is
            // redone): only a jump asked for pages the view
            // (`sequence_seek`).
            seq.followed = Some(t);
            return;
        }
        seq.clock.set(t);
        seq.clock.speed = self.player.speed();
        let (_, hi) = seq.bounds();
        // The picture: the camera to show now and its clip.
        let camera = seq.camera_at(t);
        let video_track = seq.cameras.get(camera).and_then(SequencePlayback::camera_track);
        self.sequence_open_ahead(t, cx);
        let Some(seq) = self.sequence.as_mut() else { return };
        if seq.shown != Some(camera) || seq.video.stale(&model, t, video_track) {
            if !seq.separate_sound() {
                return self.sequence_seek(t, cx);
            }
            self.sequence_switch_picture(t, cx);
        }
        let Some(seq) = self.sequence.as_mut() else { return };
        // The sound.
        let sound_track = seq.sound_track();
        if let Some(player) = seq.audio_player.as_mut()
            && seq.sound.stale(&model, t, sound_track)
        {
            let paused = seq.clock.paused;
            // The pictures play on while the sound's file opens.
            let lead = if paused || seq.video.loaded.is_none() { 0.0 } else { seq.lead };
            seq.sound.go(&model, player, sound_track, t + lead, paused);
        }
        // Between recordings.
        if seq.video.loaded.is_none() && seq.sound.loaded.is_none() && seq.tiles.iter().all(|t| t.lane.loaded.is_none())
        {
            let next = model.next_recording(&seq.playing_tracks(), t);
            match next {
                Some(next) if next <= t + 0.02 => return self.sequence_seek(next, cx),
                Some(next) if seq.skip_gaps => return self.sequence_seek(next, cx),
                None if t >= model.duration() || t >= hi => {
                    seq.clock.paused = true;
                }
                _ => {}
            }
        }
        // The picture a little ahead of the sound (by the time the sound
        // takes to come out): it stands still that long, a frame or two,
        // rather than be sought. Its clock is its own while the sound is
        // another player's (`SessionCtx::audio_is_master`).
        if let Some(player) = seq.audio_player.as_ref()
            && self.player.hushed()
            && seq.picture_wait.is_none()
            && let (Some(sound), Some(video)) =
                (seq.sound.position(&model, player), seq.video.position(&model, &self.player))
            && (HOLD_FROM..AHEAD_MAX).contains(&(video - sound))
            && seq.video.steady()
            && seq.sound.steady()
            && seq.last_correction.elapsed() > Duration::from_secs(2)
        {
            seq.last_correction = Instant::now();
            let wait = hold_for(video - sound, self.player.speed());
            log::debug!("sequence: picture {:+.0} ms ahead of the sound; holding it", (video - sound) * 1000.0);
            seq.picture_wait = Some(Instant::now());
            self.player.set_paused(true);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |v, _| {
                    if let Some(seq) = v.sequence.as_mut()
                        && seq.picture_wait.take().is_some()
                        && !seq.clock.paused
                        && seq.video.loaded.is_some()
                    {
                        v.player.set_paused(false);
                    }
                });
            })
            .detach();
        }
        // A picture a little behind the sound (a file just opened whose
        // decoder took a moment: software 4K 4:2:2 from the A7 IV) plays a
        // little faster until it is there. A seek would stand it still for
        // longer than it is behind: decoding from the keyframe before.
        let behind = match (seq.audio_player.as_ref(), seq.picture_wait) {
            (Some(player), None) if !seq.clock.paused && seq.video.steady() && seq.sound.steady() => {
                match (seq.sound.position(&model, player), seq.video.position(&model, &self.player)) {
                    (Some(sound), Some(video)) => Some(sound - video),
                    _ => None,
                }
            }
            _ => None,
        };
        let nudge = match behind {
            Some(behind) if (0.02..NUDGE_MAX).contains(&behind) => (behind / 2.0).min(0.12),
            _ => 0.0,
        };
        self.player.set_speed_nudge(nudge);
        // Picture and sound come from two players: keep them together.
        if let Some(player) = seq.audio_player.as_ref()
            && seq.picture_wait.is_none()
            && let (Some(sound), Some(video)) =
                (seq.sound.position(&model, player), seq.video.position(&model, &self.player))
            && (video - sound > 0.08 || video - sound < -NUDGE_MAX)
            && seq.video.steady()
            && seq.sound.steady()
            && seq.last_correction.elapsed() > Duration::from_secs(2)
            && let Some(clip) = seq.video.clip(&model)
        {
            let recheck = seq.last_correction.elapsed() < Duration::from_secs(3);
            seq.last_correction = Instant::now();
            // A sound that came in while the pictures played on (another
            // camera's, in the grid, or its next file) is moved to them. A
            // jump opens or moves the sound with the pictures, and from then
            // on it is the clock: moving it would be heard as a step back.
            if seq.sound.opened > seq.video.opened
                && seq.sound.opened.is_some_and(|o| o > seq.jumped && o.elapsed() < Duration::from_secs(3))
                && let Some(sound_clip) = seq.sound.clip(&model)
            {
                log::debug!("sequence: sound {:+.0} ms off the picture; seeking it", (sound - video) * 1000.0);
                let at = sound_clip.file_time(video);
                if seq.sound.opened.is_some_and(|o| o.elapsed() < Duration::from_secs(3)) {
                    seq.lead = (seq.lead + 0.6 * (video - sound)).clamp(0.0, 0.6);
                }
                if let Some(player) = seq.audio_player.as_mut() {
                    player.seek(at, false, true);
                }
            } else {
                log::debug!("sequence: picture {:+.0} ms off the sound; seeking it", (video - sound) * 1000.0);
                // Just sent there: send it that much further ahead next time.
                if seq.video.opened.is_some_and(|o| o.elapsed() < Duration::from_secs(3)) {
                    seq.lead = (seq.lead + 0.6 * (sound - video)).clamp(0.0, 0.6);
                } else if recheck {
                    // Still off right after the last correction: its seek
                    // lands that much behind; aim further ahead next time.
                    seq.picture_lead = (seq.picture_lead + 0.8 * (sound - video)).clamp(0.0, 0.8);
                }
                self.player.seek(seq.video.file_time(clip, sound + seq.picture_lead), false, true);
            }
        }
        // The grid's other cameras: their clips, in step with the timeline.
        let mut went = false;
        let mut holds = Vec::new();
        // Fast (surveillance at 8×), a seek lands seconds behind: one is
        // sought only when further off than that, and aimed that far ahead
        // (it then stands still for the timeline, which doesn't jerk back);
        // sought each time it landed behind, it went back and forth.
        let fast = self.player.speed().max(1.0);
        let behind_max = NUDGE_MAX.max(SEEK_TAKES * fast);
        let ahead_max = AHEAD_MAX.max(2.0 * SEEK_TAKES * fast);
        let aim = if fast > 1.5 { SEEK_TAKES * fast } else { 0.0 };
        for tile in &mut seq.tiles {
            tile.lane.settle(&model, &tile.player);
            let track = seq.cameras[tile.camera].video;
            // Seeking back or ahead shows as a jerk, which looks like a
            // fault. A camera ahead stands still until the timeline gets
            // there (as if it joined a moment later); one a little behind
            // plays a little faster (the tiles are silent). Only one far
            // behind is sought.
            let off = tile
                .lane
                .position(&model, &tile.player)
                .filter(|_| tile.lane.steady() && tile.wait.is_none())
                .map(|at| at - t);
            let nudge = match off {
                Some(off) if off > 0.02 && off <= HOLD_FROM => -0.02,
                Some(off) if (-behind_max..-0.02).contains(&off) => (-off / 2.0).min(0.12),
                _ => 0.0,
            };
            let speed = self.player.speed() * (1.0 + nudge);
            if (tile.player.speed() - speed).abs() > 1e-6 {
                tile.player.set_speed(speed);
            }
            if tile.lane.stale(&model, t, track) {
                tile.wait = None;
                // Opened where the timeline will be once it shows (fast:
                // its next file, not the last moment of this one).
                tile.lane.go(&model, &mut tile.player, track, t + aim, false);
                went = true;
            } else if let Some(off) = off
                && off > HOLD_FROM
                && off <= ahead_max
                && tile.corrected.elapsed() > Duration::from_secs(1)
            {
                tile.corrected = Instant::now();
                log::debug!("sequence: camera {} {:+.0} ms ahead; holding it", tile.camera, off * 1000.0);
                let since = Instant::now();
                tile.wait = Some(since);
                tile.player.set_paused(true);
                holds.push((tile.camera, since, hold_for(off, self.player.speed())));
            } else if let Some(at) = tile.lane.position(&model, &tile.player)
                && tile.lane.steady()
                && tile.wait.is_none()
                && (at - t < -behind_max || at - t > ahead_max)
                && tile.corrected.elapsed() > Duration::from_secs(2)
                && let Some(clip) = tile.lane.clip(&model)
            {
                tile.corrected = Instant::now();
                log::debug!(
                    "sequence: camera {} {:+.0} ms off; seeking {} to {:.2} (at {:.2})",
                    tile.camera,
                    (at - t) * 1000.0,
                    clip.name,
                    tile.lane.file_time(clip, t + aim),
                    tile.player.position()
                );
                let end = clip.end() - CLIP_END;
                tile.player.seek(tile.lane.file_time(clip, (t + aim).min(end)), false, true);
            }
            tile.lane.arm(&model, &mut tile.player);
        }
        seq.video.arm(&model, &mut self.player);
        if let Some(player) = seq.audio_player.as_mut() {
            seq.sound.arm(&model, player);
        }
        for (camera, since, wait) in holds {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |v, _| {
                    let Some(seq) = v.sequence.as_mut() else { return };
                    let playing = !seq.clock.paused;
                    if let Some(tile) = seq.tiles.iter_mut().find(|t| t.camera == camera && t.wait == Some(since)) {
                        tile.wait = None;
                        if playing && tile.lane.loaded.is_some() {
                            tile.player.set_paused(false);
                        }
                    }
                });
            })
            .detach();
        }
        self.sequence_follow(cx);
        if went {
            self.sequence_dim_later(cx);
        }
    }

    /// Pages the view along with the playhead, unless it was just moved by hand.
    fn sequence_follow(&mut self, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let follow = self.settings.sequence_follow;
        let Some(seq) = self.sequence.as_mut() else { return };
        // A playhead standing still stays where it is, also outside the view
        // (resizing redid paused pictures, and the view jumped back to it).
        if seq.followed.is_some_and(|was| (was - t).abs() < 1e-6) {
            return;
        }
        if seq.page_to(t, follow, false) {
            cx.notify();
        }
    }

    /// The picture's clip ended.
    pub(super) fn sequence_end_of_file(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let end = seq.video.clip(&seq.model).map(Clip::end);
        seq.video.loaded = None;
        if seq.audio == AudioSource::FollowVideo
            && let Some(end) = end
        {
            seq.clock.set(end);
        }
        self.sequence_tick(cx);
    }

    pub(super) fn sequence_advanced(&mut self, src: &MediaSource) {
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.video.advanced(&seq.model, src);
    }

    /// The picture's clip could not be opened: go on without it.
    pub(super) fn sequence_failed(&mut self, error: &str, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some(clip) = seq.video.clip(&seq.model).cloned() else { return };
        log::warn!("sequence: could not play {}: {error}", clip.path.display());
        seq.video.loaded = None;
        if seq.audio == AudioSource::FollowVideo {
            seq.clock.set(clip.end() + 1e-3);
        }
        self.osd(format!("⚠ Skipped {} · {error}", clip.name), cx);
        self.sequence_tick(cx);
    }

    /// What the picture area says when there is no picture.
    pub(super) fn sequence_gap_message(&self) -> Option<(String, Option<String>)> {
        let seq = self.sequence.as_ref()?;
        if seq.grid {
            // The cells say it each.
            return None;
        }
        if seq.video.loaded.is_some() && seq.cameras.get(seq.shown?)?.video.is_some() {
            return None;
        }
        let t = seq.position(&self.player);
        let model = &seq.model;
        let sound = seq.sound.clip(model).map(|_| match seq.audio {
            AudioSource::Camera(i) => format!("sound from {}", seq.cameras[i].name),
            AudioSource::FollowVideo => String::new(),
        });
        let next = model.next_recording(&seq.playing_tracks(), t + 0.01);
        let detail = match (sound, next) {
            (Some(sound), _) => sound,
            (None, Some(next)) => format!(
                "next recording at {}{}",
                model.clock_label(next),
                if seq.skip_gaps { String::new() } else { " · N skips to it".to_owned() }
            ),
            (None, None) => "no later recordings".to_owned(),
        };
        let title = if seq.sound.loaded.is_some() { "No picture" } else { "No recording" };
        Some((format!("{title} · {}", model.clock_label(t)), Some(detail)))
    }

    /// The control bar's title: the camera shown and its clip.
    pub(super) fn sequence_title(&self) -> Option<String> {
        let seq = self.sequence.as_ref()?;
        if seq.grid {
            // Every camera is on screen: name the chosen one, and its clip.
            let camera = seq.cameras.get(seq.active)?;
            let t = seq.position(&self.player);
            let clip = camera.video.and_then(|track| seq.model.clip_at(track, t).map(|i| (track, i)));
            return Some(match clip {
                Some((track, i)) => {
                    format!("{} · {} · {}", seq.model.name, camera.name, seq.model.tracks[track].clips[i].name)
                }
                None => format!("{} · {}", seq.model.name, camera.name),
            });
        }
        let camera = seq.cameras.get(seq.shown.unwrap_or(seq.active))?;
        let clip = seq.video.clip(&seq.model).map(|c| c.name.clone());
        Some(match clip {
            Some(clip) => format!("{} · {} · {clip}", seq.model.name, camera.name),
            None => format!("{} · {}", seq.model.name, camera.name),
        })
    }

    /// The control bar's times: the clock at the playhead and the sequence's end.
    pub(super) fn sequence_times(&self) -> Option<(String, String)> {
        let seq = self.sequence.as_ref()?;
        let t = seq.scrub.or_else(|| self.sequence_position())?;
        Some((seq.model.clock_label(t), seq.model.clock_label(seq.model.duration())))
    }

    /// The timeline: a ruler, the events, and a row per camera.
    /// The timeline above the control bar. `overlay`: over the picture in
    /// fullscreen, as see-through as the control bar there.
    pub(super) fn sequence_panel(&mut self, overlay: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = if overlay { super::theme::overlay_theme(&self.theme) } else { self.theme };
        let position = self.sequence_position().unwrap_or(0.0);
        let paused = self.sequence_paused();
        let gliding = self.sequence_glide_step();
        let badges = self.sequence_clip_badges();
        let Some(seq) = self.sequence.as_ref() else { return div().into_any_element() };
        let model = seq.model.clone();
        let playhead = seq.scrub.unwrap_or(position);
        let (a, b) = seq.view;
        let lane = self.sequence_lane_h();
        let rows_h = Self::sequence_rows_h(seq, lane);
        let scroll = seq.lane_scroll.clamp(0., Self::sequence_scroll_max(seq, lane));
        let top = lanes_top(seq);
        let lanes_h = top + rows_h;
        let lane_bounds = seq.lanes.clone();
        let pixel_scale = seq.pixel_scale.clone();
        let glide_view = cx.entity().downgrade();
        let panning = seq.pan.is_some();
        let pan_view = glide_view.clone();
        let width = f32::from(lane_bounds.get().size.width).max(100.);
        let date = model.date_label(playhead);
        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .h(px(28.))
            .child(div().text_size(px(13.)).text_color(t.text).truncate().child(model.name.clone()))
            .child(div().text_size(px(13.)).text_color(t.text).child(format!(
                "{}{}",
                date.map(|d| format!("{d} · ")).unwrap_or_default(),
                model.clock_label(playhead)
            )))
            .when(paused, |d| d.child(div().text_size(px(11.)).text_color(t.text_dim).child("paused")))
            .when_some(self.live_sync_status(seq), |d, status| {
                d.child(div().text_size(px(11.)).text_color(t.accent).child(status))
            })
            .child(div().flex_1())
            // A sequence synchronized location by location: a switch each,
            // showing only its cameras (again: all of them).
            // Joined by a line beneath: one switch of the view.
            .when(!model.location_names().is_empty(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_1()
                        .pb(px(1.))
                        .border_b_2()
                        .border_color(t.accent_soft)
                        .children(model.location_names().into_iter().enumerate().map(|(i, name)| {
                let on = seq.location.as_ref() == Some(&name);
                let tip = if name == crate::sequence::OTHER_LOCATION {
                    "Show only the cameras of no location (between the locations). Again: every camera".to_owned()
                } else {
                    format!("Show only the cameras at {name}, with its own reference's sound. Again: every camera")
                };
                let chosen = name.clone();
                div()
                    .id(("seq-location", i))
                    .flex_none()
                    .px_2()
                    .py(px(2.))
                    .rounded(px(5.))
                    .text_size(px(11.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(t.accent_soft).text_color(t.text))
                    .when(!on, |d| d.text_color(t.text_dim).hover(|s| s.bg(t.hover)))
                    .child(name)
                    .tooltip(tooltip(tip, t))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus);
                        this.sequence_show_location(chosen.clone(), cx)
                    }))
                        })),
                )
            })
            // A sequence NAVP synchronized: the clip to synchronize the
            // ones not in step yet to, by their sound or the camera's clock.
            .when(seq.source.is_some() && model.reference.is_some() && self.live_sync.is_none(), |d| {
                let picking = seq.picking_target;
                d.child(self.sequence_icon_chip(
                    "seq-sync-target",
                    Icon::SyncTarget,
                    picking == Some(TargetBy::Sound),
                    "Set sync target: click a clip, and the clips not synchronized yet are synchronized to it by their sound · Esc or a click beside the clips cancels",
                    cx,
                    |this, cx| this.sequence_pick_target(TargetBy::Sound, cx),
                ))
                .child(self.sequence_icon_chip(
                    "seq-clock-target",
                    Icon::ClockTarget,
                    picking == Some(TargetBy::Clock),
                    "Set sync target by camera time: click a clip, and its camera's clips not synchronized yet are placed by the camera's clock from it (approximately) · Esc or a click beside the clips cancels",
                    cx,
                    |this, cx| this.sequence_pick_target(TargetBy::Clock, cx),
                ))
            })
            // A synchronization of this sequence under way: stop it.
            .when_some(self.live_sync_of(seq).map(|live| live.resync), |d, resync| {
                d.child(self.sequence_icon_chip(
                    "seq-sync-stop",
                    Icon::Stop,
                    false,
                    if resync {
                        "Stop synchronizing: the clips go back to where they were"
                    } else {
                        "Stop synchronizing: the recordings stay on the timeline by camera"
                    },
                    cx,
                    |this, cx| this.sequence_stop_sync(cx),
                ))
            })
            .child(self.sequence_icon_chip(
                "seq-skip",
                Icon::SkipGaps,
                seq.skip_gaps,
                &format!("Skip gaps (G): {}", if seq.skip_gaps { "on" } else { "off" }),
                cx,
                |this, cx| this.sequence_toggle_skip_gaps(cx),
            ))
            .child(self.sequence_icon_chip(
                "seq-content-only",
                Icon::ContentOnly,
                seq.content_only,
                "Only show the part of the timeline with recordings (its times stay the real ones)",
                cx,
                |this, cx| this.sequence_toggle_content_only(cx),
            ))
            .when(model.wall_clock.is_some() && !seq.content_only && !seq.surveillance(), |d| {
                d.child(self.sequence_chip("seq-day", "Day", false, "Show the whole day", cx, |this, cx| {
                    let p = this.sequence_position().unwrap_or(0.0);
                    if let Some(seq) = this.sequence.as_mut() {
                        seq.view = seq.fit_day(p);
                        seq.panned = Some(Instant::now());
                    }
                    cx.notify();
                }))
            })
            .when(seq.has_grid(), |d| {
                d.child(self.sequence_icon_chip(
                    "seq-grid",
                    Icon::CameraGrid,
                    seq.grid,
                    "All cameras: show every camera at once (W) · click a picture to choose it, double-click to show it alone",
                    cx,
                    |this, cx| this.sequence_toggle_grid(cx),
                ))
                .child(self.sequence_icon_chip(
                    "seq-focus",
                    Icon::Pip,
                    seq.grid && seq.focus,
                    "Picture in picture (`): the chosen camera large, the others small in a corner",
                    cx,
                    |this, cx| this.sequence_toggle_focus(cx),
                ))
                .child(self.sequence_icon_chip(
                    "seq-recording-only",
                    Icon::GridRecording,
                    seq.grid && seq.recording_only,
                    "Only cameras recording: the grid shows only the cameras that record at the moment, and changes as they start and stop (kept for this sequence)",
                    cx,
                    |this, cx| this.sequence_toggle_recording_only(cx),
                ))
            })
            .child(self.sequence_icon_chip(
                "seq-track-info",
                Icon::TrackInfo,
                self.sequence_track_info(),
                if seq.surveillance() {
                    "Show extended info: under each camera's name, its file's video (codec, size, frame rate, bit depth, chroma, gamma and color space, bitrate) and sound (for surveillance cameras' sequences)"
                } else {
                    "Show extended info: under each camera's name, its file's video (codec, size, frame rate, bit depth, chroma, gamma and color space, bitrate) and sound (for synchronized sequences)"
                },
                cx,
                |this, cx| this.sequence_toggle_track_info(cx),
            ))
            .when(seq.two_streams, |d| {
                let (label, what) = quality_label(self.settings.stream_quality);
                d.child(
                    div()
                        .id("seq-quality")
                        .flex_none()
                        .px_1()
                        .py(px(2.))
                        .rounded(px(5.))
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .cursor_pointer()
                        .hover(|s| s.bg(t.hover))
                        .child(label)
                        .tooltip(tooltip(
                            format!("{what}\nWhich stream plays: the main one, or a smaller copy (easier to decode)"),
                            t,
                        ))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.open_stream_quality_menu(ev.position, cx);
                            }),
                        ),
                )
            })
            .child(self.sequence_icon_chip(
                "seq-follow",
                Icon::AudioFollowsVideo,
                seq.audio == AudioSource::FollowVideo,
                "Audio follows video (Alt+0): the sound of the camera on screen · off, it stays with the source marked by the speaker",
                cx,
                |this, cx| {
                    let source = match this.sequence.as_ref() {
                        Some(seq) if seq.audio == AudioSource::FollowVideo => {
                            seq.model.reference_camera(&seq.cameras).unwrap_or(seq.active)
                        }
                        _ => return this.sequence_set_audio(AudioSource::FollowVideo, cx),
                    };
                    this.sequence_set_audio(AudioSource::Camera(source), cx)
                },
            ))
            .when(!seq.surveillance(), |d| {
                d.child(self.sequence_chip(
                    "seq-all",
                    "All",
                    false,
                    "Show every recording · the wheel zooms, Shift+wheel scrolls",
                    cx,
                    |this, cx| {
                        if let Some(seq) = this.sequence.as_mut() {
                            seq.view = seq.fit_all();
                            seq.panned = Some(Instant::now());
                        }
                        cx.notify();
                    },
                ))
            })
            // Surveillance (and long sequences with a clock): the days with
            // recordings, to move the time frame to.
            .when(seq.surveillance() || seq.offers_time_frame() && seq.model.wall_clock.is_some(), |d| {
                d.child(
                    div()
                        .relative()
                        .flex_none()
                        .child(self.sequence_icon_chip(
                            "seq-calendar",
                            Icon::Calendar,
                            seq.calendar.is_some(),
                            "Calendar: the days with recordings · a click on a day moves the time frame there",
                            cx,
                            |this, cx| this.sequence_toggle_calendar(cx),
                        ))
                        // Measured: the calendar opens above it.
                        .child(
                            gpui::canvas(
                                |bounds, _, _| {
                                    if let Ok(mut b) = super::surveillance_frame::CALENDAR_BUTTON.lock() {
                                        *b = Some(bounds);
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        ),
                )
            })
            // Surveillance and sequences longer than a day: how much of the
            // time up to the last recording the timeline shows, from a menu.
            .when(seq.offers_time_frame(), |d| {
                d.child(
                    div()
                        .id("seq-window")
                        .flex_none()
                        .size(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.hover))
                        .child(super::widgets::icon(Icon::TimeWindow, px(14.), t.text_dim))
                        .tooltip(tooltip(
                            "How long the time frame is: hours or days (move it along the strip below or pick a day in the calendar), or every recording (kept for this sequence) · the wheel zooms, Shift+wheel scrolls".to_owned(),
                            t,
                        ))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.open_time_window_menu(ev.position, cx);
                            }),
                        ),
                )
            })
            // Whether the card over the timeline shows the picture under the pointer.
            .child({
                let t = self.theme;
                let hidden = self.settings.sequence_hover_picture == crate::settings::HoverPicture::Hide;
                div()
                    .id("seq-thumbnails-shown")
                    .flex_none()
                    .size(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.hover))
                    .child(super::widgets::icon(
                        Icon::HoverPicture,
                        px(14.),
                        if hidden { t.text_dim.opacity(0.6) } else { t.text },
                    ))
                    .tooltip(tooltip("Picture on hover".to_owned(), t))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_hover_picture_menu(ev.position, cx);
                        }),
                    )
            })
            // Where the lanes' pictures go, as in Preferences.
            .child({
                let t = self.theme;
                let on = self.settings.lane_pictures() != crate::settings::LaneThumbnails::Off
                    || self.settings.lane_waveform();
                div()
                    .id("seq-thumbnails")
                    .flex_none()
                    .size(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.hover))
                    .child(super::widgets::icon(Icon::Filmstrip, px(14.), if on { t.text } else { t.text_dim }))
                    .tooltip(tooltip("Pictures in the timeline".to_owned(), t))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_lane_thumbnails_menu(ev.position, cx);
                        }),
                    )
            })
            // The chosen camera's picture adjustments (the looks window's
            // Picture tab), lit while it shows.
            .child({
                use super::looks_window::Tab;
                let on = self.looks.as_ref().is_some_and(|w| w.tab == Tab::Picture);
                self.sequence_icon_chip(
                    "seq-picture-adjust",
                    Icon::PictureAdjust,
                    on,
                    "Picture adjustments of the chosen camera",
                    cx,
                    |this, cx| this.show_looks_tab(Tab::Picture, cx),
                )
            });
        // What the event colors mean: a click hides or shows a kind; moved
        // sideways far enough, it swaps places with its neighbour (the one
        // further left is drawn over those to its right where they overlap).
        let legend = self.event_legend(&model);
        let hidden = self.settings.hidden_event_kinds.clone();
        let legend_bounds = seq.legend_bounds.clone();
        let (held, sliding) = (seq.legend_held.is_some(), !seq.legend_slides.is_empty());
        let slides = seq.legend_slides.clone();
        let legend_view = cx.entity().downgrade();
        let header = header.when(!legend.is_empty(), |d| {
            d.child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(legend.into_iter().take(6).enumerate().map(|(i, (kind, color))| {
                        let off = hidden.contains(&kind);
                        let swatch: Hsla = rgb(clip_color(&color).unwrap_or(0x3d7fd6)).into();
                        let switch_tip = format!("{} {kind}", if off { "Show" } else { "Hide" });
                        let toggled = kind.clone();
                        // Sliding to its new place: eased out over LEGEND_SLIDE.
                        let offset = slides.get(&kind).map_or(0., |(from, at)| {
                            let t = (at.elapsed().as_secs_f32() / LEGEND_SLIDE.as_secs_f32()).min(1.);
                            from * (1. - t) * (1. - t)
                        });
                        let measured = legend_bounds.clone();
                        let at_kind = kind.clone();
                        let held_kind = kind.clone();
                        div()
                            .id(("seq-legend", i))
                            .relative()
                            .left(px(offset))
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(11.))
                            // The swatch hides and shows the kind.
                            .child(
                                div()
                                    .id(("seq-legend-switch", i))
                                    .p(px(3.))
                                    .rounded(px(3.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.hover))
                                    .child(legend_swatch(swatch, off, t))
                                    .tooltip(tooltip(switch_tip, t))
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                                        this.toggle_event_kind(&toggled, cx);
                                    })),
                            )
                            // The name, held, moves it among the others.
                            .child(
                                div()
                                    .id(("seq-legend-name", i))
                                    .pr_1()
                                    .rounded(px(3.))
                                    .cursor(gpui::CursorStyle::ResizeLeftRight)
                                    .hover(|s| s.bg(t.hover))
                                    .text_color(if off { t.text_dim.opacity(0.5) } else { t.text_dim })
                                    .when(off, |d| d.line_through())
                                    .child(kind.clone())
                                    .tooltip(tooltip(
                                        "Move sideways to change which are drawn over which".to_owned(),
                                        t,
                                    ))
                                    .on_mouse_down(
                                        gpui::MouseButton::Left,
                                        cx.listener(move |this, _: &gpui::MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            if let Some(seq) = this.sequence.as_mut() {
                                                seq.legend_held = Some((held_kind.clone(), None));
                                                cx.notify();
                                            }
                                        }),
                                    ),
                            )
                            .child(
                                canvas(
                                    move |b, _, _| {
                                        // Where it stands, without the slide.
                                        let b = Bounds::new(point(b.left() - px(offset), b.top()), b.size);
                                        measured.borrow_mut().insert(at_kind.clone(), b);
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .size_full(),
                            )
                    }))
                    // While one is held, the pointer anywhere moves it; while
                    // they slide, a frame after each.
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |_, _, window, _| {
                                if held {
                                    Self::legend_pointer(window, legend_view.clone());
                                    // Its cursor wherever the pointer goes until let go.
                                    window.set_window_cursor_style(gpui::CursorStyle::ResizeLeftRight);
                                }
                                if sliding {
                                    let view = legend_view.clone();
                                    window.on_next_frame(move |_, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            if let Some(seq) = this.sequence.as_mut() {
                                                seq.legend_slides.retain(|_, (_, at)| at.elapsed() < LEGEND_SLIDE);
                                            }
                                            cx.notify();
                                        });
                                    });
                                }
                            },
                        )
                        .absolute()
                        .size_full(),
                    ),
            )
        });
        // Things done once to a sequence (an applause track, …), in a menu
        // rather than always on screen: the header's last button.
        let tools = {
            let t = self.theme;
            div()
                .id("seq-processes")
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .child(super::widgets::icon(Icon::More, px(14.), t.text_dim))
                .tooltip(tooltip("Sequence tools".to_owned(), t))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_sequence_processes(ev.position, cx);
                    }),
                )
        };
        // Fullscreen: whether the controls hide by themselves, and whether
        // they cover the picture, at hand before the tools.
        let toggle =
            |id: &'static str, icon: Icon, on: bool, what: &str, key: &str, act: fn(&mut Self, &mut Context<Self>)| {
                let tip = format!("{what} ({}){}", if on { "on" } else { "off" }, key);
                div()
                    .id(id)
                    .flex_none()
                    .size(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(t.accent.opacity(0.25)))
                    .hover(|s| s.bg(t.hover))
                    .child(super::widgets::icon(icon, px(14.), if on { t.text } else { t.text_dim }))
                    .tooltip(tooltip(tip, t))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            act(this, cx);
                        }),
                    )
            };
        let key = |action: &dyn gpui::Action| {
            super::keymap::shortcut_for(action).map(|k| format!(" · {k}")).unwrap_or_default()
        };
        let fullscreen_toggles = self.in_fullscreen.then(|| {
            [
                toggle(
                    "seq-autohide",
                    Icon::ControlsAutohide,
                    self.controls_autohide(),
                    "Autohide controls",
                    &key(&super::actions::ToggleControlsAutohide),
                    Self::toggle_controls_autohide,
                ),
                toggle(
                    "seq-beside",
                    Icon::ControlsBeside,
                    self.controls_beside(),
                    "Controls don't cover the picture",
                    &key(&super::actions::ToggleControlsBeside),
                    Self::toggle_controls_beside,
                ),
            ]
        });
        let header = header.children(fullscreen_toggles.into_iter().flatten()).child(tools);

        let has_program = seq.source.is_some() && (seq.program.recording || !seq.program.cuts.is_empty());
        // Camera names: click to switch, the shown one highlighted; held
        // and moved, the track goes up or down.
        let held_track = seq.track_held.filter(|h| h.2).map(|h| h.0);
        let held_here = |i: usize| held_track == Some(i);
        let mut names = div().absolute().left_0().right_0().top(px(-scroll)).flex().flex_col();
        let breaks = seq.location_breaks();
        for (row, &i) in seq.rows.iter().enumerate() {
            let camera = &seq.cameras[i];
            if let Some(channel) = seq.row_channel(row) {
                names = names.child(self.sequence_channel_name(seq, (row, i), channel, (lane, t), cx));
                continue;
            }
            let opened = seq.opened.contains(&camera.name);
            let disclose = div()
                .id(("seq-open", i))
                .flex_none()
                .w(px(10.))
                .text_size(px(9.))
                .text_color(t.text_dim)
                .hover(|s| s.text_color(t.text))
                .child(if opened { "▾" } else { "▸" })
                .tooltip(tooltip(
                    if opened {
                        "Close the track's channels".to_owned()
                    } else {
                        "Open the track into its sound's channels: hear one alone, mark the stage's microphones, make an applause track from one".to_owned()
                    },
                    t,
                ))
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.focus);
                    cx.stop_propagation();
                    this.sequence_toggle_channels(i, cx)
                }));
            let active = i == seq.active;
            // On screen in place of the chosen camera, which isn't recording.
            let standing_in = seq.shown == Some(i) && !active;
            let hearing = seq.heard() == Some(i) && seq.listen.is_none();
            let kind = if camera.video.is_some() { "" } else { "♪ " };
            let speaker = div()
                .id(("seq-audio", i))
                .flex_none()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .hover(|s| s.bg(t.hover))
                .child(super::widgets::icon(
                    if hearing { Icon::VolumeHigh } else { Icon::VolumeMuted },
                    px(12.),
                    if hearing { t.text } else { t.text_disabled },
                ))
                .tooltip(tooltip(
                    if i < 9 {
                        format!("Take the sound from {} (Alt+{})", camera.name, i + 1)
                    } else {
                        format!("Take the sound from {}", camera.name)
                    },
                    t,
                ))
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.focus);
                    cx.stop_propagation();
                    this.sequence_set_audio(AudioSource::Camera(i), cx)
                }));
            names = names.child(
                div()
                    .id(("seq-camera", i))
                    .h(px(lane))
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .cursor_pointer()
                    .text_size(px(11.))
                    .when(breaks.contains(&row), |d| d.border_t_1().border_color(t.text_dim))
                    .when(active, |d| d.bg(t.accent_soft).text_color(t.text))
                    .when(standing_in, |d| d.bg(t.hover).text_color(t.text))
                    .when(!active && !standing_in, |d| d.text_color(t.text_dim).hover(|s| s.bg(t.hover)))
                    .child(disclose)
                    .child(speaker)
                    .child(
                        div()
                            .flex_none()
                            .w(px(12.))
                            .when(camera.video.is_some() && has_program, |d| {
                                d.border_b_2().border_color(rgb(camera_color(i)))
                            })
                            .child(if i < 9 { format!("{}", i + 1) } else { String::new() }),
                    )
                    .child(div().truncate().child(format!("{kind}{}", camera.name)))
                    .tooltip(tooltip(
                        if standing_in {
                            format!("{} is on screen while the chosen camera isn't recording", camera.name)
                        } else {
                            format!("Show {} (key {})", camera.name, i + 1)
                        },
                        t,
                    ))
                    // Held and moved up or down: the track goes there.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            if let Some(seq) = this.sequence.as_mut() {
                                seq.track_held = Some((i, f32::from(ev.position.y), false));
                                cx.notify();
                            }
                        }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus);
                        // Let go after moving it: no click (seen before or
                        // after the window's own let-go).
                        if let Some(seq) = this.sequence.as_mut() {
                            let moved = seq.track_held.is_some_and(|h| h.2)
                                || seq.track_moved.take().is_some_and(|at| at.elapsed() < Duration::from_millis(500));
                            if moved {
                                return;
                            }
                        }
                        this.sequence_set_camera(i, cx)
                    }))
                    .when(held_here(i), |d| d.bg(t.hover).text_color(t.text).cursor(gpui::CursorStyle::ResizeUpDown))
                    .on_mouse_down(MouseButton::Right, {
                        let name = camera.name.clone();
                        let applause = camera.video.is_none() && camera.name.starts_with("Applause · ");
                        // A track with sound (not applause, nor a surveillance
                        // camera's: no audience) can have its applause found.
                        let find_applause =
                            !applause && camera.audio.is_some() && seq.source.is_some() && !seq.surveillance();
                        let reordered = !seq.track_order.is_empty();
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let mut items = vec![
                                super::menu::MenuItem::action("Original track order", |this, _, cx| {
                                    this.sequence_reset_track_order(cx)
                                })
                                .enabled(reordered),
                            ];
                            if find_applause {
                                items.push(super::menu::MenuItem::Separator);
                                items.push(super::menu::MenuItem::action(
                                    "Make applause track",
                                    move |this, window, cx| this.make_applause_track_from(i, None, window, cx),
                                ));
                            }
                            if applause {
                                let name = name.clone();
                                items.push(super::menu::MenuItem::Separator);
                                items.push(super::menu::MenuItem::action(
                                    "Remove applause track",
                                    move |this, window, cx| this.remove_applause_track(&name, window, cx),
                                ));
                            }
                            this.open_menu(items, ev.position, None, cx);
                        })
                    }),
            );
        }

        // The names scroll with the lanes (the wheel over them).
        let program_label = seq.source.is_some().then(|| {
            let (recording, follow) = (seq.program.recording, seq.program.follow);
            div()
                .id("seq-program")
                .h(px(PROGRAM_H))
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .text_size(px(10.))
                .cursor_pointer()
                .text_color(if recording || follow { t.text } else { t.text_dim })
                .hover(|s| s.bg(t.hover))
                .child(div().size(px(7.)).rounded_full().when(recording, |d| d.bg(rgb(0xe0453a))).when(!recording, |d| {
                    d.border_1().border_color(if follow { t.accent } else { t.text_disabled })
                }))
                .child(if recording {
                    "Program · recording"
                } else if follow {
                    "Program · playing"
                } else {
                    "Program"
                })
                .tooltip(tooltip(
                    "The rough cut. Alt+R records cuts as you choose cameras while it plays (again over a stretch replaces it); Alt+P plays it; Ctrl+1…9 gives the part here another camera; Ctrl+Backspace removes its cut; drag a cut to move it; Alt+Z undoes. It is saved into the timeline file (NAVP's copy of another's) as a Program track for editors".to_owned(),
                    t,
                ))
                .on_click(cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus);
                    this.program_toggle_record(cx)
                }))
        });
        let label_w = self.settings.sequence_label_width.clamp(LABEL_MIN, LABEL_MAX);
        let resize = div()
            .id("seq-names-resize")
            .absolute()
            .top_0()
            .bottom_0()
            .right(px(-3.))
            .w(px(6.))
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    let start_x = f32::from(ev.position.x);
                    let viewport = window.viewport_size();
                    this.drag = Some(super::player::Drag {
                        shield: Some(gpui::CursorStyle::ResizeLeftRight),
                        bounds: std::rc::Rc::new(std::cell::Cell::new(Bounds::new(
                            gpui::point(px(0.), px(0.)),
                            viewport,
                        ))),
                        vertical: false,
                        last: 0.,
                        on_change: std::rc::Rc::new(move |this, fraction, _, _| {
                            let x = fraction * f32::from(viewport.width);
                            this.settings.sequence_label_width = (label_w + x - start_x).clamp(LABEL_MIN, LABEL_MAX);
                        }),
                        on_release: Some(std::rc::Rc::new(|this, _, _, _| this.settings.save())),
                    });
                    cx.notify();
                    cx.stop_propagation();
                }),
            );
        let labels = div()
            .w(px(label_w))
            .relative()
            .flex_none()
            .flex()
            .flex_col()
            .child(div().h(px(RULER_H + MARKER_H)))
            .children(program_label)
            .child(
                div()
                    .id("seq-names")
                    .relative()
                    .h(px(rows_h))
                    .overflow_hidden()
                    .child(names)
                    .child({
                        let cell = seq.names_bounds.clone();
                        let view = cx.entity().downgrade();
                        let held = seq.track_held.is_some();
                        canvas(
                            move |bounds, _, _| cell.set(bounds),
                            move |_, _, window, _| {
                                if held {
                                    Self::track_pointer(window, view.clone());
                                }
                            },
                        )
                        .absolute()
                        .size_full()
                    })
                    .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                        let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
                        let lane = this.sequence_lane_h();
                        // Alt: the lanes' height, 4 px a notch.
                        if ev.modifiers.alt {
                            cx.stop_propagation();
                            this.sequence_lane_wheel(lane, dy / 5., cx);
                            return;
                        }
                        let Some(seq) = this.sequence.as_mut() else { return };
                        let max = Self::sequence_scroll_max(seq, lane);
                        let to = (seq.lane_scroll - dy).clamp(0., max);
                        cx.stop_propagation();
                        if to != seq.lane_scroll {
                            seq.lane_scroll = to;
                            cx.notify();
                        }
                    })),
            )
            .child(resize);

        // Ruler labels at round times of day (or of timecode).
        let span = (b - a).max(1e-3);
        let step = STEPS.iter().copied().find(|s| s / span * width as f64 >= 80.0).unwrap_or(DAY);
        let origin = model.wall_clock.map_or(model.start_timecode, |w| w as f64);
        let first = ((a + origin) / step).ceil() * step - origin;
        let mut ruler = div().absolute().top_0().left_0().right_0().h(px(RULER_H));
        let mut x_at = first;
        let mut count = 0;
        while x_at <= b && count < 60 {
            let x = pixel_x(x_at, (a, span), width, seq.pixel_scale.get());
            let label = model.clock_label(x_at);
            let label = if step >= 60.0 { label[..5].to_owned() } else { label };
            let midnight = model.wall_clock.is_some() && ((x_at + origin).rem_euclid(DAY)).abs() < 0.5;
            let label = match (midnight, model.date_label(x_at)) {
                (true, Some(date)) => date,
                _ => label,
            };
            ruler = ruler.child(
                div()
                    .absolute()
                    .left(px(x + 3.))
                    .top(px(2.))
                    .text_size(px(10.))
                    .text_color(if midnight { t.text } else { t.text_dim })
                    .child(label),
            );
            x_at += step;
            count += 1;
        }

        // What the event under the pointer is.
        let hover_label = seq.hover_marker.and_then(|(i, x)| {
            let marker = model.markers.get(i)?;
            let same: Vec<&str> = model
                .markers
                .iter()
                .filter(|m| !self.settings.hidden_event_kinds.contains(&m.kind()))
                .filter(|m| super::marking::marker_shown(m, seq.location.as_deref()))
                .filter(|m| {
                    m.start < marker.start + marker.duration.max(1.0) && m.start + m.duration.max(1.0) > marker.start
                })
                .map(|m| m.name.as_str())
                .fold(Vec::new(), |mut v, n| {
                    if !v.contains(&n) {
                        v.push(n);
                    }
                    v
                });
            // "… detected" only for a camera's detections; the user's own
            // markers (a schedule's) carry their note instead.
            let detection = marker.kind() == marker.name;
            let extra = if same.len() != 1 {
                String::new()
            } else if detection {
                format!(" · {} detected", marker_meaning(&marker.color))
            } else if !marker.note.is_empty() {
                format!(" · {}", marker.note)
            } else {
                String::new()
            };
            // Every location shown: whose program it is.
            let whose = match (&seq.location, &marker.location) {
                (None, Some(location)) if same.len() == 1 => format!("{location} · "),
                _ => String::new(),
            };
            let text = format!(
                "{whose}{} · {} · {}{}",
                same.join(" + "),
                model.clock_label(marker.start),
                if marker.duration >= 60. {
                    super::widgets::format_time(marker.duration)
                } else {
                    format!("{:.0} s", marker.duration)
                },
                extra
            );
            Some(
                div()
                    .absolute()
                    .top(px(top))
                    .left(px((x + 8.).min(width - 220.).max(0.)))
                    .px_2()
                    .py(px(2.))
                    .rounded(px(4.))
                    .bg(t.popup)
                    .border_1()
                    .border_color(t.border)
                    .text_size(px(11.))
                    .text_color(t.text)
                    .child(text),
            )
        });
        // Where the pointer is on the timeline: a line, the time there, and
        // the picture of the camera under it (or the chosen one's).
        let lanes_w = f32::from(seq.lanes.get().size.width);
        let hover_thumb = seq.hover_x.filter(|_| lanes_w > 0.).map(|x| {
            let at = a + (x / lanes_w).clamp(0., 1.) as f64 * (b - a);
            let row = ((seq.hover_y - top + scroll) / lane).floor();
            let on_row = if row >= 0. { seq.row_camera(row as usize) } else { None };
            (at, on_row.unwrap_or(seq.active), on_row.is_some())
        });
        // The clip under the pointer: how it was placed, and its clock's drift.
        let clip_info = hover_thumb.filter(|(_, _, on_row)| *on_row).and_then(|(at, row, _)| {
            let track = SequencePlayback::camera_track(seq.cameras.get(row)?)?;
            let clip = seq.model.tracks[track].clips.iter().find(|c| c.start <= at && at < c.end())?;
            // Every clip placed the same way (a multicam by time of day): no
            // need to say so on each.
            let timings = || seq.model.tracks.iter().flat_map(|t| &t.clips).map(|c| c.timing.as_deref());
            let one_way = timings().all(|timing| timing == clip.timing.as_deref());
            Some(clip_lines(clip, seq.model.fps, one_way))
        });
        // Choosing a sync target: the clip a click would choose.
        let pick_hover =
            seq.picking_target.and(hover_thumb).filter(|(_, _, on_row)| *on_row).and_then(|(at, row, _)| {
                let track = SequencePlayback::camera_track(seq.cameras.get(row)?)?;
                let clip = seq.model.tracks[track].clips.iter().find(|c| c.start <= at && at < c.end())?;
                Some(clip.path.clone())
            });
        // A sound-only row under the pointer: its sound there, not a picture.
        let hover_sound = hover_thumb
            .filter(|(_, row, on_row)| *on_row && seq.cameras.get(*row).is_some_and(|c| c.video.is_none()))
            .map(|(at, row, _)| (at, row));
        let hover_thumb = hover_thumb.filter(|_| hover_sound.is_none()).map(|(at, camera, _)| (at, camera));
        // Kinetic scrolling: the timeline dragged by hand or gliding on.
        let scrolling = seq.gliding.is_some() || seq.pan.is_some_and(|p| p.3);
        // Not while scrolling: no card either, the time alone.
        let bare =
            scrolling && self.settings.sequence_hover_picture == crate::settings::HoverPicture::NotWhileScrolling;
        let picture = match self.settings.sequence_hover_picture {
            crate::settings::HoverPicture::Show => true,
            crate::settings::HoverPicture::NotWhileScrolling => !scrolling,
            crate::settings::HoverPicture::Hide => false,
        };
        let thumb_settings = (self.settings.timeline_thumbnails && picture).then(|| {
            let policy = self.settings.thumbnail_policy();
            (policy, self.settings.thumbnail_cache_dir())
        });
        let ui_wake = self.player.ui_waker();
        let hover_thumb = hover_thumb.zip(thumb_settings).and_then(|((at, camera), (policy, dir))| {
            let seq = self.sequence.as_mut()?;
            let wake = seq.wake.clone().or_else(|| Some(ui_wake.clone()));
            let (preview, retired) = seq.thumbs.picture(&seq.model, &seq.cameras, camera, at, policy, dir, wake);
            if let Some(id) = retired {
                self.retired.push_back((id, super::player::RETIRE_AFTER));
            }
            preview
        });
        let tiles = self.sequence_lane_tiles(lanes_w, (a, b), lane, scroll, top, cx);
        let seconds_per_pixel = (b - a) / f64::from(lanes_w.max(1.));
        let waves = self.sequence_lane_waves((a, b), seconds_per_pixel, cx);
        self.sequence_read_channels(cx);
        let channel_waves = self.sequence_channel_waves((a, b), seconds_per_pixel, cx);
        let Some(seq) = self.sequence.as_ref() else { return div().into_any_element() };
        // The sound around the moment under the pointer, closer than the lane shows it.
        let hover_clip = hover_sound.and_then(|(at, row)| {
            let track = seq.cameras.get(row)?.audio?;
            let clip = seq.model.tracks[track].clips.iter().find(|c| c.start <= at && at < c.end())?;
            Some((clip.path.clone(), clip.file_time(at)))
        });
        // Finer from the synchronization's copy, if kept, else the lane's.
        let hover_wave = hover_clip.and_then(|(path, now)| {
            let fine = self.hover_wave(&path, None, cx);
            Some((fine.or_else(|| waves.get(&path).cloned())?, now))
        });
        let Some(seq) = self.sequence.as_ref() else { return div().into_any_element() };
        let model = seq.model.clone();
        // The time under the pointer goes above the timeline, at the bottom of
        // the card with the picture when there is one (so it stays in about
        // the same place): on the ruler it hid the ruler's own times, and it
        // wasn't clear which numbers to read.
        let hover_time = seq.hover_x.filter(|_| lanes_w > 0.).map(|x| {
            let at = a + (x / lanes_w).clamp(0., 1.) as f64 * (b - a);
            let text = model.clock_label(at);
            // The card's width and place; the time alone is centred in the
            // same box, so it stands exactly where it does in the card.
            let w = 192f32;
            let card_left = (x - w / 2. - 2.).clamp(0., (lanes_w - w - 4.).max(0.));
            let card = !bare && (hover_thumb.is_some() || hover_wave.is_some() || clip_info.is_some());
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(div().absolute().top_0().bottom_0().left(px(x)).w(px(1.)).bg(t.text.opacity(0.55)))
                .when(card, |d| {
                    d.child(
                        div()
                            .absolute()
                            // Above the timeline's header.
                            .bottom(px(lanes_h + 30.))
                            .left(px(card_left))
                            .w(px(w + 4.))
                            .p(px(2.))
                            .rounded(px(4.))
                            .bg(t.popup)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .flex_col()
                            .children(hover_thumb.as_ref().map(|(preview, exact)| {
                                let h = w * preview.height as f32 / preview.width.max(1) as f32;
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(preview.element(w, h))
                                    // Not the picture of this moment: say so.
                                    .when(!*exact, |d| {
                                        d.child(
                                            div()
                                                .px_1()
                                                .text_size(px(10.))
                                                .text_color(t.text_dim)
                                                .child("The file's picture (no filmstrip yet)"),
                                        )
                                    })
                            }))
                            .children(hover_wave.clone().map(|((peaks, duration), now)| {
                                let (bar, line) = (t.accent, t.text);
                                let half = self.settings.half_waveform;
                                canvas(
                                    |_, _, _| (),
                                    move |bounds, _, window, _| {
                                        paint_wave_around(window, bounds, (&peaks, duration), now, (bar, line), half);
                                    },
                                )
                                .w(px(w))
                                .h(px(56.))
                            }))
                            .children(clip_info.iter().flatten().enumerate().map(|(i, (line, warn))| {
                                div()
                                    .px_1()
                                    .text_size(px(if i == 0 { 11. } else { 10. }))
                                    .text_color(if *warn {
                                        gpui::rgb(0xe8803a).into()
                                    } else if i == 0 {
                                        t.text
                                    } else {
                                        t.text_dim
                                    })
                                    .truncate()
                                    .child(line.clone())
                            }))
                            // Last, at the card's bottom edge: where the time
                            // stands alone when there is no card.
                            .child(
                                div()
                                    .flex()
                                    .justify_center()
                                    .pt(px(2.))
                                    .text_size(px(11.))
                                    .text_color(t.text)
                                    .child(text.clone()),
                            ),
                    )
                })
                .when(!card, |d| {
                    d.child(
                        div()
                            .absolute()
                            .bottom(px(lanes_h + 30.))
                            .left(px(card_left))
                            .w(px(w + 4.))
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .px_1()
                                    // The card's padding below the time (2 px
                                    // and its border), so it seems to glide on.
                                    .py(px(2.))
                                    .rounded(px(3.))
                                    .bg(t.popup)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_size(px(11.))
                                    .text_color(t.text)
                                    .child(text),
                            ),
                    )
                })
        });
        let theme = t;
        // The rows' cameras, in their order.
        let cameras: Vec<Camera> = seq.rows.iter().map(|&i| seq.cameras[i].clone()).collect();
        let active = seq.camera_row(seq.active).unwrap_or(usize::MAX);
        let painted = model.clone();
        let in_out = self.in_out;
        let program = seq.source.is_some().then(|| seq.program.preview(position));
        let look = LaneLook {
            badges: badges.clone(),
            channels: seq.row_channels.iter().map(|c| c.as_ref().map(|c| c.channel)).collect(),
            channel_waves,
            microphones: (0..seq.rows.len())
                .map(|row| seq.row_channel(row).is_some_and(|c| seq.is_microphone(seq.rows[row], c.channel)))
                .collect(),
            half_wave: self.settings.half_waveform,
            sync_colors: self.settings.sync_export_options().colors,
            wave_strip: self.sequence_wave_strip(lane),
            breaks: seq.location_breaks(),
            hidden: self.settings.hidden_event_kinds.clone(),
            ranks: self.event_ranks(&model),
            marker_location: seq.location.clone(),
            marker_rows: if seq.location.is_some() {
                Vec::new()
            } else {
                model
                    .location_names()
                    .into_iter()
                    .filter(|l| model.markers.iter().any(|m| m.location.as_ref() == Some(l)))
                    .collect()
            },
            tiles,
            waves,
            slides: Self::sequence_slide_positions(seq),
            analysed: self
                .live_sync_of(seq)
                .filter(|live| !live.placed && !live.resync)
                .map(|live| live.analysed.clone()),
            hovered: pick_hover,
            target: self.live_sync_of(seq).and_then(|live| live.target.clone()),
        };
        let gutter = if seq.rows.len() as f32 * lane > rows_h + 0.5 { VBAR_GUTTER } else { 0. };
        let lanes_canvas = canvas(
            move |bounds, window, _| {
                // The time runs left of the scroll bar: everything placed
                // by time (ruler, events, lanes, the pointer) goes by this.
                let mut axis = bounds;
                axis.size.width = (bounds.size.width - px(gutter)).max(px(1.));
                lane_bounds.set(axis);
                pixel_scale.set(window.scale_factor());
                // Gliding: the next step with the next frame.
                if gliding {
                    let weak = glide_view.clone();
                    window.on_next_frame(move |_, cx| {
                        let _ = weak.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            move |bounds, _, window, cx| {
                if panning {
                    Self::sequence_pan_pointer(window, pan_view);
                }
                paint_lanes(
                    window,
                    cx,
                    bounds,
                    &painted,
                    &cameras,
                    active,
                    (a, b),
                    playhead,
                    (step, origin),
                    (lane, scroll, gutter),
                    in_out,
                    program.as_deref(),
                    &look,
                    theme,
                )
            },
        )
        .absolute()
        .size_full();

        let lanes = div()
            .id("seq-lanes")
            .relative()
            .w_full()
            .h(px(lanes_h))
            .when(seq.picking_target.is_none(), |d| d.cursor_pointer())
            .when(seq.picking_target.is_some(), |d| d.cursor(gpui::CursorStyle::Crosshair))
            .child(lanes_canvas)
            .child(ruler)
            .children(hover_time)
            .children(hover_label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus);
                    // "Set sync target": this click chooses the clip, or,
                    // beside every clip, gives up.
                    if let Some(by) = this.sequence.as_ref().and_then(|s| s.picking_target) {
                        cx.stop_propagation();
                        let clip = this.sequence_clip_at(ev.position);
                        if let Some(seq) = this.sequence.as_mut() {
                            seq.picking_target = None;
                        }
                        match clip {
                            Some(path) => this.sequence_sync_to_target(path, by, window, cx),
                            None => this.osd("Set sync target cancelled", cx),
                        }
                        cx.notify();
                        return;
                    }
                    // The lanes' scroll bar, when they don't all fit.
                    let lane = this.sequence_lane_h();
                    if let Some(seq) = this.sequence.as_mut() {
                        let bounds = seq.lanes.get();
                        let (x, y) = (ev.position.x - bounds.left(), ev.position.y - bounds.top());
                        let (top, shown) = (lanes_top(seq), Self::sequence_rows_h(seq, lane));
                        let total = seq.rows.len() as f32 * lane;
                        if total > shown + 0.5 && f32::from(x) >= f32::from(bounds.size.width) && f32::from(y) >= top {
                            let max = Self::sequence_scroll_max(seq, lane);
                            let (thumb, h) = vbar_thumb(top, shown, total, seq.lane_scroll.clamp(0., max));
                            // A press beside the thumb brings it there first.
                            if f32::from(y) < thumb || f32::from(y) > thumb + h {
                                let at = ((f32::from(y) - top - h / 2.) / (shown - h)).clamp(0., 1.);
                                seq.lane_scroll = at * max;
                            }
                            seq.vbar_drag = Some((f32::from(y), seq.lane_scroll));
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                    // A double click on a marker: its settings. A camera's
                    // detections are its log, not the user's to change.
                    if ev.click_count == 2
                        && let Some((i, _)) = this.sequence_marker_at(ev.position)
                        && let Some(marker) = this.sequence.as_ref().and_then(|s| s.model.markers.get(i)).cloned()
                    {
                        if let Some(seq) = this.sequence.as_mut() {
                            seq.scrub = None;
                        }
                        if crate::sequence::EVENT_KINDS.iter().any(|(k, _)| marker.kind() == *k) {
                            this.osd("A camera's detections can't be edited", cx);
                        } else {
                            this.show_dialog(super::dialogs::Dialog::MarkerEdit(marker.start), window, cx);
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if let Some(index) = this.program_cut_at(ev.position) {
                        if let Some(time) = this.sequence_time_at(ev.position.x) {
                            this.program_drag(index, time, false, cx);
                        }
                        return;
                    }
                    let Some(time) = this.sequence_time_at(ev.position.x) else { return };
                    let Some(seq) = this.sequence.as_mut() else { return };
                    // The ruler scrubs; the lanes drag the timeline (a click jumps).
                    let y = f32::from(ev.position.y - seq.lanes.get().top());
                    if y < lanes_top(seq) {
                        seq.scrub = Some(time);
                    } else {
                        seq.pan = Some((f32::from(ev.position.x), Instant::now(), 0.0, false));
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    if let Some(seq) = this.sequence.as_mut() {
                        seq.pan = Some((f32::from(ev.position.x), Instant::now(), 0.0, true));
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && let Some(seq) = this.sequence.as_mut() {
                    seq.hover_x = None;
                    seq.hover_marker = None;
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if let Some(seq) = this.sequence.as_mut() {
                    let bounds = seq.lanes.get();
                    let x = f32::from(ev.position.x - bounds.left()).clamp(0., f32::from(bounds.size.width));
                    let y = f32::from(ev.position.y - bounds.top());
                    if seq.hover_y != y {
                        seq.hover_y = y;
                        cx.notify();
                    }
                    if seq.hover_x != Some(x) {
                        seq.hover_x = Some(x);
                        cx.notify();
                    }
                }
                // Dragging the timeline: the window follows the pointer
                // (`sequence_pan_pointer`), also beyond the lanes.
                if this.sequence.as_ref().is_some_and(|s| s.pan.is_some()) {
                    return;
                }
                if ev.pressed_button == Some(MouseButton::Left)
                    && let Some((from, scroll)) = this.sequence.as_ref().and_then(|s| s.vbar_drag)
                {
                    let lane = this.sequence_lane_h();
                    if let Some(seq) = this.sequence.as_mut() {
                        let y = f32::from(ev.position.y - seq.lanes.get().top());
                        let shown = Self::sequence_rows_h(seq, lane);
                        let total = seq.rows.len() as f32 * lane;
                        let max = Self::sequence_scroll_max(seq, lane);
                        let (_, h) = vbar_thumb(0., shown, total, 0.);
                        // The thumb follows the pointer.
                        let per_px = if shown > h { max / (shown - h) } else { 0. };
                        seq.lane_scroll = (scroll + (y - from) * per_px).clamp(0., max);
                        cx.notify();
                    }
                    return;
                }
                if ev.pressed_button == Some(MouseButton::Left)
                    && let Some(index) = this.sequence.as_ref().and_then(|s| s.program.dragging)
                {
                    if let Some(time) = this.sequence_time_at(ev.position.x) {
                        this.program_drag(index, time, false, cx);
                    }
                    return;
                }
                if ev.pressed_button != Some(MouseButton::Left) {
                    let hover = this.sequence_marker_at(ev.position);
                    if let Some(seq) = this.sequence.as_mut()
                        && seq.hover_marker != hover
                    {
                        seq.hover_marker = hover;
                        cx.notify();
                    }
                    return;
                }
                if let Some(time) = this.sequence_time_at(ev.position.x)
                    && let Some(seq) = this.sequence.as_mut()
                    && seq.scrub.is_some()
                {
                    seq.scrub = Some(time);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    if let Some(seq) = this.sequence.as_mut()
                        && seq.vbar_drag.take().is_some()
                    {
                        cx.notify();
                        return;
                    }
                    let time = this.sequence_time_at(ev.position.x);
                    if let Some(index) = this.sequence.as_ref().and_then(|s| s.program.dragging) {
                        let at = time.or_else(|| this.sequence.as_ref().map(|s| s.program.cuts[index].at));
                        if let Some(at) = at {
                            this.program_drag(index, at, true, cx);
                        }
                        return;
                    }
                    let Some(seq) = this.sequence.as_mut() else { return };
                    // Dragging the timeline: the window's listener lets go.
                    if seq.pan.is_some() {
                        return;
                    }
                    if seq.scrub.take().is_some()
                        && let Some(time) = time
                    {
                        // Moving by hand shows exactly that moment, even in a gap.
                        this.sequence_seek_exact(time, cx);
                    }
                }),
            )
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, window, cx| {
                let delta = ev.delta.pixel_delta(px(20.));
                let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
                // Ctrl (+Shift, as Resolve has it now): the tracks, up and down.
                if ev.modifiers.control {
                    let lane = this.sequence_lane_h();
                    let Some(seq) = this.sequence.as_mut() else { return };
                    let max = Self::sequence_scroll_max(seq, lane);
                    seq.lane_scroll = (seq.lane_scroll - if dy != 0. { dy } else { dx }).clamp(0., max);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                let Some(seq) = this.sequence.as_mut() else { return };
                let bounds = seq.lanes.get();
                let w = f32::from(bounds.size.width).max(1.);
                let (a, b) = seq.view;
                let span = b - a;
                if ev.modifiers.shift || dx.abs() > dy.abs() {
                    let shift = -(if dx.abs() > dy.abs() { dx } else { dy }) as f64 / w as f64 * span;
                    seq.view = seq.clamp_view((a + shift, b + shift));
                } else {
                    let anchor = ((f32::from(ev.position.x - bounds.left()) / w).clamp(0., 1.)) as f64;
                    let factor = (1.0015f64).powf(-dy as f64);
                    // Held within the zoom's limits here, around the pointer:
                    // `clamp_view` would widen it from its start, so at the
                    // limit each notch moved the view sideways.
                    let (lo, hi) = seq.bounds();
                    let new_span = (span * factor).clamp(5.0_f64.min(hi - lo), hi - lo);
                    let at = a + anchor * span;
                    seq.view = seq.clamp_view((at - anchor * new_span, at + (1.0 - anchor) * new_span));
                }
                seq.panned = Some(Instant::now());
                let _ = window;
                cx.stop_propagation();
                cx.notify();
            }));

        // A scroll bar under the lanes: where the view is, and by its
        // thumb's width how far it is zoomed in.
        let (lo, hi) = seq.bounds();
        let whole = (hi - lo).max(1e-3);
        let (thumb_at, thumb_w) = (((a - lo) / whole) as f32, ((b - a) / whole) as f32);
        let held = seq.bar_drag.is_some();
        let resizing = matches!(seq.bar_drag, Some(BarDrag { edge: Some(_), .. }));
        // A dated sequence (surveillance cameras) colors the bar by the time
        // of day, so night and day stand out at a glance.
        let dated = seq.model.wall_clock.map(|w| (w as f64 + a, (b - a).max(1e-3)));
        let weak = cx.entity().downgrade();
        let bar = canvas(
            // The thumb's ends, where a press zooms: the resize cursor there.
            move |bounds, window, _| {
                let w = f32::from(bounds.size.width);
                let (tw, tx) = bar_thumb(w, thumb_at, thumb_w);
                (w > 0. && tw >= 3.0 * GRIP).then(|| {
                    [tx, tx + tw].map(|x| {
                        let from = (x - GRIP).max(0.);
                        let to = (x + GRIP).min(w);
                        let zone = Bounds::new(
                            point(bounds.left() + px(from), bounds.top()),
                            size(px(to - from), bounds.size.height),
                        );
                        window.insert_hitbox(zone, gpui::HitboxBehavior::Normal)
                    })
                })
            },
            move |bounds, ends, window, _| {
                let w = f32::from(bounds.size.width);
                if w <= 0. {
                    return;
                }
                if resizing {
                    window.set_window_cursor_style(gpui::CursorStyle::ResizeLeftRight);
                } else if let Some(ends) = &ends {
                    for end in ends {
                        window.set_cursor_style(gpui::CursorStyle::ResizeLeftRight, end);
                    }
                }
                let (tw, tx) = bar_thumb(w, thumb_at, thumb_w);
                let thumb = Bounds::new(point(bounds.left() + px(tx), bounds.top() + px(1.)), size(px(tw), px(8.)));
                // On a light theme muted colors blend together: full strength there.
                let light = theme.chrome.l > 0.5;
                let color = if held { theme.text } else { theme.text_dim };
                if let Some((start, span)) = dated {
                    // Each slice gets the color of the time of day right
                    // above it on the timeline (the cameras' clock), so it
                    // follows zoom and scrolling.
                    let step = 3f32;
                    let mut x = 0f32;
                    while x < w {
                        let hours = (start + ((x + step / 2.) / w) as f64 * span) / 3600.0;
                        let slice = Bounds::new(
                            point(bounds.left() + px(x), bounds.top() + px(3.5)),
                            size(px(step.min(w - x)), px(3.)),
                        );
                        window.paint_quad(fill(slice, sky(hours.rem_euclid(24.0), light)));
                        x += step;
                    }
                    // The thumb mostly see-through, with an outline, so the
                    // colors under it still show.
                    window.paint_quad(
                        fill(thumb, color.opacity(if held { 0.3 } else { 0.18 }))
                            .corner_radii(px(4.))
                            .border_widths(px(1.))
                            .border_color(color.opacity(0.8)),
                    );
                } else {
                    let track =
                        Bounds::new(point(bounds.left(), bounds.top() + px(3.)), size(bounds.size.width, px(4.)));
                    window.paint_quad(fill(track, theme.track).corner_radii(px(2.)));
                    window.paint_quad(fill(thumb, color.opacity(0.75)).corner_radii(px(4.)));
                }
                // Grips at both ends: dragging one zooms (the other end stays).
                if tw >= 3.0 * GRIP {
                    let alpha = if resizing { 1.0 } else { 0.8 };
                    for gx in [tx + 3.0, tx + tw - 5.0] {
                        let grip =
                            Bounds::new(point(bounds.left() + px(gx), bounds.top() + px(3.)), size(px(2.), px(4.)));
                        window.paint_quad(fill(grip, theme.chrome.opacity(alpha)));
                    }
                }
                let down = weak.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Bubble
                        || ev.button != MouseButton::Left
                        || !bounds.contains(&ev.position)
                    {
                        return;
                    }
                    let x = f32::from(ev.position.x - bounds.left());
                    let _ = down.update(cx, |this, cx| {
                        window.focus(&this.focus);
                        this.sequence_bar_press(x, w, ev.click_count, cx);
                    });
                    cx.stop_propagation();
                });
                if held {
                    let moved = weak.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Bubble {
                            let x = f32::from(ev.position.x - bounds.left());
                            let _ = moved.update(cx, |this, cx| this.sequence_bar_drag(x, w, cx));
                        }
                    });
                    let up = weak.clone();
                    window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Bubble {
                            let _ = up.update(cx, |this, cx| {
                                if let Some(seq) = this.sequence.as_mut() {
                                    seq.bar_drag = None;
                                }
                                cx.notify();
                            });
                        }
                    });
                }
            },
        )
        .size_full();
        let overview = self.sequence_overview_strip(cx);
        let bar = div().id("seq-bar").h(px(BAR_H)).cursor_pointer().child(bar).on_scroll_wheel(cx.listener(
            // The wheel moves the thumb along the bar (down: right), by as
            // much as it would move a scrolled list.
            |this, ev: &ScrollWheelEvent, _, cx| {
                let delta = ev.delta.pixel_delta(px(20.));
                let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
                let moved = if dx.abs() > dy.abs() { -dx } else { -dy };
                let Some(seq) = this.sequence.as_mut() else { return };
                let w = f32::from(seq.lanes.get().size.width).max(1.);
                let (lo, hi) = seq.bounds();
                let shift = f64::from(moved / w) * (hi - lo);
                let (a, b) = seq.view;
                seq.view = seq.clamp_view((a + shift, b + shift));
                seq.panned = Some(Instant::now());
                cx.stop_propagation();
                cx.notify();
            },
        ));

        div()
            .id("sequence-panel")
            .flex_none()
            .flex()
            .flex_col()
            .bg(t.chrome)
            .pb_1()
            .child(header)
            .child(
                div()
                    .flex()
                    .child(labels)
                    .child(div().flex_1().min_w_0().flex().flex_col().child(lanes).child(bar).children(overview)),
            )
            .into_any_element()
    }

    /// The sequence's tools menu (the "…" at the end of its header).
    pub(super) fn open_sequence_processes(&mut self, pos: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_ref() else { return };
        let cameras_folder = seq.source.as_deref().is_some_and(|p| self.is_camera_folder_sequence(p));
        let mut items = Vec::new();
        if cameras_folder {
            items.push(super::menu::MenuItem::action("Read the cameras' folder now", |this, _, cx| {
                this.refresh_camera_folder_now(cx)
            }));
        }
        if items.is_empty() {
            return;
        }
        // Above the button (its bottom left corner given), its right edge at
        // the pointer's: it opens over the picture, not over the controls.
        // (A control bar in a window of its own would want it below.)
        let pos = gpui::point(pos.x - px(220.), pos.y - px(14.));
        self.open_menu(items, pos, None, cx);
        if let Some(menu) = self.menu.as_mut() {
            menu.above = true;
        }
    }

    /// A switch in the timeline's header as an icon, lit when on.
    pub(super) fn sequence_icon_chip(
        &self,
        id: &'static str,
        icon: Icon,
        on: bool,
        tip: &str,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let t = self.theme;
        div()
            .id(id)
            .flex_none()
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .when(on, |d| d.bg(t.accent_soft))
            .when(!on, |d| d.hover(|s| s.bg(t.hover)))
            .child(super::widgets::icon(icon, px(14.), if on { t.text } else { t.text_dim }))
            .tooltip(tooltip(tip.to_owned(), t))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| f(this, cx)))
            .into_any_element()
    }

    /// How long a surveillance sequence's time frame is (it can be moved
    /// back to older recordings), or all of it.
    fn open_time_window_menu(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        use super::menu::MenuItem as M;
        let now = self.sequence.as_ref().and_then(|s| s.window);
        let hour = 3600.0;
        let mut items: Vec<M> = [
            ("1 hour", hour),
            ("6 hours", 6. * hour),
            ("12 hours", 12. * hour),
            ("1 day", 24. * hour),
            ("2 days", 48. * hour),
            ("1 week", 7. * 24. * hour),
        ]
        .into_iter()
        .map(|(label, span)| {
            M::action(label, move |this, _, cx| this.sequence_set_window(Some(span), cx)).checked(now == Some(span))
        })
        .collect();
        // A frame of its own (edges dragged, dates typed in): its dates.
        let presets = [1., 6., 12., 24., 48., 168.].map(|h| h * hour);
        let custom = now.is_some_and(|span| !presets.contains(&span));
        let stamps = self.sequence.as_ref().and_then(|s| s.frame_stamps());
        let label = match stamps.filter(|_| custom) {
            Some((a, b)) => format!(
                "Custom: {} – {}…",
                super::surveillance_frame::format_stamp(a),
                super::surveillance_frame::format_stamp(b)
            ),
            None => "Custom…".to_owned(),
        };
        items.push(
            M::action(label, |this, window, cx| this.show_dialog(super::dialogs::Dialog::TimeFrame, window, cx))
                .checked(custom)
                .enabled(stamps.is_some()),
        );
        items.push(M::Separator);
        items.push(
            M::action("Every recording", |this, _, cx| this.sequence_set_window(None, cx)).checked(now.is_none()),
        );
        self.open_menu_above(items, at, cx);
    }

    /// The sequence only the last `span` seconds up to its last recording
    /// (none: all of it), kept for it; the playhead stays in it.
    fn sequence_set_window(&mut self, span: Option<f64>, cx: &mut Context<Self>) {
        let position = self.sequence_position();
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.window = span;
        // Every recording is kept as 0 (a cameras' folder's sequence would
        // otherwise start at two days again).
        self.settings.surveillance_windows.insert(seq.key.clone(), span.unwrap_or(0.0));
        self.settings.save();
        seq.view = seq.fit_all();
        seq.panned = Some(Instant::now());
        let start = seq.start();
        if position.is_some_and(|t| t < start) {
            self.sequence_seek(start, cx);
        }
        cx.notify();
    }

    /// Which stream of surveillance cameras plays.
    fn open_stream_quality_menu(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        use super::menu::MenuItem as M;
        let now = self.settings.stream_quality;
        let items = [StreamQuality::High, StreamQuality::Grid, StreamQuality::Low]
            .into_iter()
            .map(|choice| {
                let (label, what) = quality_label(choice);
                M::action(format!("{label}  {what}"), move |this, _, cx| {
                    this.settings.stream_quality = choice;
                    this.settings.save();
                    this.sequence_tick(cx);
                    cx.notify();
                })
                .selected(now == choice)
            })
            .collect();
        self.open_menu_above(items, at, cx);
    }

    fn sequence_chip(
        &self,
        id: &'static str,
        label: &str,
        on: bool,
        tip: &str,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let t = self.theme;
        div()
            .id(id)
            .px_2()
            .py(px(2.))
            .rounded(px(5.))
            .text_size(px(11.))
            .cursor_pointer()
            .when(on, |d| d.bg(t.accent_soft).text_color(t.text))
            .when(!on, |d| d.text_color(t.text_dim).hover(|s| s.bg(t.hover)))
            .child(label.to_owned())
            .tooltip(tooltip(tip.to_owned(), t))
            .on_click(cx.listener(move |this, _, _, cx| f(this, cx)))
            .into_any_element()
    }

    /// The control bar's progress bar: the whole span of the recordings.
    pub(super) fn sequence_seek_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let position = self.sequence.as_ref().and_then(|s| s.scrub).or_else(|| self.sequence_position()).unwrap_or(0.0);
        let Some(seq) = self.sequence.as_ref() else { return div().into_any_element() };
        let (a, b) = seq.fit_all();
        let frac = ((position - a) / (b - a).max(1e-3)).clamp(0.0, 1.0) as f32;
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let measured = bounds.clone();
        div()
            .id("seq-seek")
            .flex_1()
            .h(px(18.))
            .flex()
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .relative()
                    .h(px(4.))
                    .w_full()
                    .rounded_full()
                    .bg(t.track)
                    .child(
                        canvas(move |b, _, _| measured.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full(),
                    )
                    .child(
                        div().absolute().top_0().left_0().h_full().w(relative(frac)).rounded_full().bg(t.brand(90.)),
                    ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus);
                    let r = bounds.get();
                    let w = f32::from(r.size.width);
                    if w > 0. {
                        let f = (f32::from(ev.position.x - r.left()) / w).clamp(0., 1.) as f64;
                        this.sequence_seek_exact(a + f * (b - a), cx);
                    }
                }),
            )
            .into_any_element()
    }

    /// The event under a point of the timeline's event row.
    fn sequence_marker_at(&self, position: gpui::Point<Pixels>) -> Option<(usize, f32)> {
        let seq = self.sequence.as_ref()?;
        let bounds = seq.lanes.get();
        let y = f32::from(position.y - bounds.top());
        if !(RULER_H - 2. ..=RULER_H + MARKER_H + 2.).contains(&y) {
            return None;
        }
        let w = f32::from(bounds.size.width);
        let x = f32::from(position.x - bounds.left());
        let (a, b) = seq.view;
        let span = (b - a).max(1e-3);
        let x_of = |time: f64| ((time - a) / span) as f32 * w;
        let hidden = &self.settings.hidden_event_kinds;
        let ranks = self.event_ranks(&seq.model);
        // The one drawn on top where several are.
        seq.model
            .markers
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                x >= x_of(m.start) - 3.
                    && x <= x_of(m.start + m.duration).max(x_of(m.start) + 2.) + 3.
                    && !hidden.contains(&m.kind())
                    && super::marking::marker_shown(m, seq.location.as_deref())
            })
            .min_by_key(|(_, m)| ranks.get(&m.kind()).copied().unwrap_or(usize::MAX))
            .map(|(i, _)| (i, x))
    }

    /// A press on the scroll bar: on the thumb it starts dragging it,
    /// beside it the view centres there, a double click shows everything.
    fn sequence_bar_press(&mut self, x: f32, w: f32, clicks: usize, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        if clicks > 1 {
            seq.view = seq.fit_all();
        } else {
            let (lo, hi) = seq.bounds();
            let whole = (hi - lo).max(1e-3);
            let (a, b) = seq.view;
            let (tw, tx) = bar_thumb(w, ((a - lo) / whole) as f32, ((b - a) / whole) as f32);
            // Near an end of the thumb (where the resize cursor shows, a
            // little outside it too): that end moves (zoom). Judged first,
            // before a press beside the thumb brings it there, which left a
            // narrow thumb (zoomed far in) never resized.
            let edge = if tw < 3.0 * GRIP {
                None
            } else if (x - tx).abs() <= GRIP {
                Some(false)
            } else if (x - (tx + tw)).abs() <= GRIP {
                Some(true)
            } else {
                None
            };
            if edge.is_none() && (x < tx || x > tx + tw) {
                let at = lo + (x / w) as f64 * whole;
                let half = (b - a) / 2.0;
                seq.view = seq.clamp_view((at - half, at + half));
            }
            seq.bar_drag = Some(BarDrag { from: x, view: seq.view, edge });
        }
        seq.panned = Some(Instant::now());
        cx.notify();
    }

    fn sequence_bar_drag(&mut self, x: f32, w: f32, cx: &mut Context<Self>) {
        let playhead = self.sequence_position();
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some(BarDrag { from, view: (start, end), edge }) = seq.bar_drag else { return };
        let (lo, hi) = seq.bounds();
        if let Some(right) = edge {
            // An end pulled out or in: zoom, around the playhead (where it
            // is in the view stays), as the wheel does.
            let moved = (x - from) as f64 / w.max(1.0) as f64 * (hi - lo);
            let span = end - start;
            let wanted = if right { span + moved } else { span - moved };
            let wanted = wanted.clamp(5.0_f64.min(hi - lo), hi - lo);
            // The playhead out of view: the other end stays, as ever.
            let at = scrub_or(seq.scrub, playhead).filter(|at| (start..=end).contains(at));
            let a = match at {
                Some(at) => at - (at - start) / span.max(1e-6) * wanted,
                None if right => start,
                None => end - wanted,
            };
            seq.view = seq.clamp_view((a, a + wanted));
            seq.panned = Some(Instant::now());
            cx.notify();
            return;
        }
        let (a, b) = (start, end);
        let span = b - a;
        let (tw, _) = bar_thumb(w, 0.0, (span / (hi - lo).max(1e-3)) as f32);
        // The thumb's free travel covers the rest of the range.
        let per_px = ((hi - lo) - span) / (w - tw).max(1.0) as f64;
        let to = start + (x - from) as f64 * per_px;
        seq.view = seq.clamp_view((to, to + span));
        seq.panned = Some(Instant::now());
        cx.notify();
    }

    /// The clip under `position` in the lanes, if any.
    fn sequence_clip_at(&self, position: gpui::Point<Pixels>) -> Option<PathBuf> {
        let seq = self.sequence.as_ref()?;
        let lane = self.sequence_lane_h();
        let at = self.sequence_time_at(position.x)?;
        let bounds = seq.lanes.get();
        let scroll = seq.lane_scroll.clamp(0., Self::sequence_scroll_max(seq, lane));
        let y = f32::from(position.y - bounds.top()) - lanes_top(seq);
        if y < 0. || y > Self::sequence_rows_h(seq, lane) {
            return None;
        }
        let row = ((y + scroll) / lane).floor() as usize;
        let track = SequencePlayback::camera_track(seq.cameras.get(seq.row_camera(row)?)?)?;
        let clip = seq.model.tracks[track].clips.iter().find(|c| c.start <= at && at < c.end())?;
        Some(clip.path.clone())
    }

    /// Synchronizes the open sequence's clips not in step yet to `target`
    /// (`synchronize_to_target`), in the background, the clips sliding to
    /// their places as they are found.
    /// "Set sync target" pressed: waits for the click on a clip (pressed
    /// again, gives up).
    fn sequence_pick_target(&mut self, by: TargetBy, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.picking_target = (seq.picking_target != Some(by)).then_some(by);
        if seq.picking_target.is_some() {
            self.osd("Click the clip to synchronize the others to · Esc cancels", cx);
        }
        cx.notify();
    }

    /// Esc: gives up choosing a sync target, if that is under way.
    pub(super) fn sequence_cancel_pick(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(seq) = self.sequence.as_mut()
            && seq.calendar.take().is_some()
        {
            cx.notify();
            return true;
        }
        let Some(seq) = self.sequence.as_mut().filter(|seq| seq.picking_target.is_some()) else { return false };
        seq.picking_target = None;
        self.osd("Set sync target cancelled", cx);
        cx.notify();
        true
    }

    /// Stops the synchronization under way (the header's button, or the
    /// background tasks' Cancel).
    pub(super) fn sequence_stop_sync(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.live_sync.as_ref() else { return };
        live.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.background_tasks.transition(live.task, super::background_tasks::TaskState::Cancelling, None);
        self.osd("Stopping the synchronization…", cx);
        cx.notify();
    }

    fn sequence_sync_to_target(&mut self, target: PathBuf, by: TargetBy, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.sequence.as_ref().and_then(|seq| seq.source.clone()) else { return };
        if self.sequence_export_running || self.live_sync.is_some() {
            self.osd("A synchronization is running already", cx);
            return;
        }
        let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let config = self.settings.engine_config();
        let cache = self.settings.thumbnail_cache_dir();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let options = crate::engine::audio_alignment::ExportOptions {
            stop: Some(stop.clone()),
            ..self.settings.sync_export_options()
        };
        self.sequence_export_running = true;
        let count = self.sequence.as_ref().map_or(0, |seq| {
            let mut paths: Vec<&PathBuf> =
                seq.model.tracks.iter().flat_map(|t| t.clips.iter().map(|c| &c.path)).collect();
            paths.sort();
            paths.dedup();
            paths.len()
        });
        let task = self.background_tasks.insert(super::background_tasks::TaskInfo {
            kind: super::background_tasks::TaskKind::Sequence,
            path: target.clone(),
            stream: None,
            cache_directory: cache.clone(),
            description: match by {
                TargetBy::Sound => format!("Synchronizing to {name} · starting"),
                TargetBy::Clock => format!("Placing {name}'s camera's clips by its clock"),
            },
        });
        self.background_tasks.transition(task, super::background_tasks::TaskState::Running, None);
        self.live_sync = Some(LiveSync {
            path: path.clone(),
            analysed: Default::default(),
            sound: Default::default(),
            order: Vec::new(),
            opened: true,
            placed: false,
            task,
            total: count,
            read: 0,
            placing: None,
            resync: true,
            stop,
            target: Some(target.clone()),
        });
        self.osd(
            match by {
                TargetBy::Sound => format!("Synchronizing the clips not in step yet to {name}…"),
                TargetBy::Clock => format!("Placing the clips of {name}'s camera by its clock…"),
            },
            cx,
        );
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let (send, receive) = futures::channel::oneshot::channel();
            let (events, mut heard) = futures::channel::mpsc::unbounded();
            let destination = path.clone();
            let spawned = std::thread::Builder::new().name("audio-alignment".into()).spawn(move || {
                super::background_priority::lower();
                let result = crate::engine::audio_alignment::synchronize_to_target(
                    &destination,
                    &target,
                    by,
                    &config,
                    &cache,
                    &options,
                    &|event| {
                        let _ = events.unbounded_send(event);
                    },
                );
                drop(events);
                let _ = send.send(result);
            });
            if spawned.is_ok() {
                while let Some(event) = heard.next().await {
                    let _ = this.update_in(cx, |view, window, cx| view.live_sync_event(event, 0, window, cx));
                }
            }
            let result = match spawned {
                Ok(_) => receive.await.unwrap_or_else(|_| Err(anyhow::anyhow!("The synchronization stopped"))),
                Err(err) => Err(err.into()),
            };
            let _ = this.update_in(cx, |view, _, cx| {
                view.sequence_export_running = false;
                view.live_sync = None;
                use super::background_tasks::TaskState;
                let stopped = result.as_ref().is_err_and(|err| err.is::<SyncCancelled>());
                match &result {
                    _ if stopped => view.background_tasks.transition(task, TaskState::Cancelled, None),
                    Err(err) => view.background_tasks.transition(task, TaskState::Failed, Some(format!("{err:#}"))),
                    Ok(_) => view.background_tasks.transition(task, TaskState::Completed, None),
                };
                match result {
                    Ok(report) => {
                        let rest = if report.unmatched.is_empty() {
                            String::new()
                        } else {
                            format!(" · {} still not synchronized", report.unmatched.len())
                        };
                        let how = match by {
                            TargetBy::Sound => "synchronized to",
                            TargetBy::Clock => "placed by the clock of",
                        };
                        view.osd(format!("{} clips {how} {}{rest}", report.matched, report.reference), cx);
                    }
                    Err(_) if stopped => view.osd("Synchronizing stopped · the clips are where they were", cx),
                    Err(err) => view.osd(format!("Could not synchronize · {err:#}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sequence_time_at(&self, x: Pixels) -> Option<f64> {
        let seq = self.sequence.as_ref()?;
        let bounds = seq.lanes.get();
        let w = f32::from(bounds.size.width);
        if w <= 0. {
            return None;
        }
        let f = (f32::from(x - bounds.left()) / w).clamp(0., 1.) as f64;
        Some(seq.view.0 + f * (seq.view.1 - seq.view.0))
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_lanes(
    window: &mut Window,
    cx: &mut gpui::App,
    bounds: Bounds<Pixels>,
    model: &Sequence,
    cameras: &[Camera],
    active: usize,
    (a, b): (f64, f64),
    playhead: f64,
    (step, origin): (f64, f64),
    (lane, scroll, gutter): (f32, f32, f32),
    in_out: (Option<f64>, Option<f64>),
    program: Option<&[super::program::Cut]>,
    look: &LaneLook,
    t: Theme,
) {
    // The scroll bar's strip (`gutter`) is right of the time.
    let width = f32::from(bounds.size.width) - gutter;
    if width <= 0. {
        return;
    }
    let span = (b - a).max(1e-3);
    let scale = window.scale_factor();
    let x_of = |time: f64| pixel_x(time, (a, span), width, scale);
    let mut rect = |x: f32, y: f32, w: f32, h: f32, color: Hsla| {
        let x0 = x.max(0.);
        let x1 = (x + w).min(width);
        if x1 > x0 {
            window.paint_quad(fill(
                Bounds::new(point(bounds.left() + px(x0), bounds.top() + px(y)), size(px(x1 - x0), px(h))),
                color,
            ));
        }
    };
    // Grid lines at the ruler's steps, brighter at midnight.
    let mut tick = ((a + origin) / step).ceil() * step - origin;
    let mut n = 0;
    while tick <= b && n < 200 {
        let midnight = ((tick + origin).rem_euclid(DAY)).abs() < 0.5;
        let color: Hsla = if midnight { t.text_dim } else { t.border.opacity(0.6) };
        rect(x_of(tick), 0., 1., f32::from(bounds.size.height), color);
        tick += step;
        n += 1;
    }
    // Events.
    // Those of kinds earlier in the legend over the others: drawn last.
    let mut events: Vec<(usize, &crate::sequence::Marker)> = model
        .markers
        .iter()
        .filter(|m| m.start <= b && m.start + m.duration >= a)
        .filter(|m| super::marking::marker_shown(m, look.marker_location.as_deref()))
        .map(|m| (m, m.kind()))
        .filter(|(_, kind)| !look.hidden.contains(kind))
        .map(|(m, kind)| (look.ranks.get(&kind).copied().unwrap_or(usize::MAX), m))
        .collect();
    events.sort_by_key(|e| std::cmp::Reverse(e.0));
    // Every location shown: a row of the strip per location with markers.
    let strip_h = MARKER_H - 3.;
    let rows_n = look.marker_rows.len().max(1) as f32;
    for (_, marker) in events {
        let color: Hsla = rgb(clip_color(&marker.color).unwrap_or(0x3d7fd6)).into();
        let x = x_of(marker.start);
        let w = (x_of(marker.start + marker.duration) - x).max(2.);
        let (y, h) = match marker.location.as_ref().and_then(|l| look.marker_rows.iter().position(|r| r == l)) {
            Some(row) => (RULER_H + 1. + row as f32 * strip_h / rows_n, strip_h / rows_n),
            None => (RULER_H + 1., strip_h),
        };
        rect(x, y, w, h, color);
        // A dark line where it starts, so markers end to end (a schedule)
        // don't read as one band.
        if w > 4. {
            rect(x, y, 1., h, rgb(0x101010).into());
        }
    }
    // The program: each part in its camera's color, a dark line at each cut.
    let mut rows_top = RULER_H + MARKER_H;
    if let Some(cuts) = program {
        let y = rows_top + 1.;
        rect(0., y, width, PROGRAM_H - 2., t.border.opacity(0.35));
        for (i, cut) in cuts.iter().enumerate() {
            let end = cuts.get(i + 1).map_or(model.duration(), |c| c.at);
            if end < a || cut.at > b {
                continue;
            }
            if cut.camera == super::program::NONE {
                continue;
            }
            let (x0, x1) = (x_of(cut.at), x_of(end));
            rect(x0, y, (x1 - x0).max(1.), PROGRAM_H - 2., rgb(camera_color(cut.camera)).into());
            rect(x0, y, 1., PROGRAM_H - 2., rgb(0x101010).into());
        }
        rows_top += PROGRAM_H;
    }
    // A row per camera, scrolled, cut off at the lanes' top and bottom.
    let rows_bottom = f32::from(bounds.size.height);
    let mut row_rect = |x: f32, y: f32, w: f32, h: f32, color: Hsla| {
        let (y0, y1) = (y.max(rows_top), (y + h).min(rows_bottom));
        if y1 > y0 {
            rect(x, y0, w, y1 - y0, color);
        }
    };
    let row_y = |row: usize| rows_top + row as f32 * lane - scroll;
    for (row, _) in cameras.iter().enumerate().filter(|(row, _)| *row == active) {
        let y = row_y(row);
        if y < rows_bottom && y + lane > rows_top {
            row_rect(0., y, width, lane, t.accent_soft.opacity(0.35));
        }
    }
    // Between locations, a line.
    for &row in &look.breaks {
        let y = row_y(row);
        if y > rows_top && y < rows_bottom {
            row_rect(0., y, width, 1., t.text_dim.opacity(0.8));
        }
    }
    // "Set sync target": the clip a click would choose, and the one chosen
    // (its rows', x, w, y; chosen), outlined over everything.
    let mut outlines: Vec<(f32, f32, f32, bool)> = Vec::new();
    let mut badges: Vec<(f32, f32, f32, u8)> = Vec::new();
    for (row, camera) in cameras.iter().enumerate() {
        let Some(track) = SequencePlayback::camera_track(camera) else { continue };
        // A channel of the camera's sound: its clips plain, with that
        // channel's envelope (the stage's microphones in the accent's shade).
        if let Some(channel) = look.channels.get(row).copied().flatten() {
            let y = row_y(row);
            if y >= rows_bottom || y + lane <= rows_top {
                continue;
            }
            let body: Hsla =
                if look.microphones.get(row).copied().unwrap_or(false) { t.accent_soft } else { rgb(0x3a3a3a).into() };
            for clip in &model.tracks[track].clips {
                if clip.start > b || clip.end() < a {
                    continue;
                }
                let x = x_of(clip.start);
                let w = (x_of(clip.end()) - x).max(1.);
                row_rect(x, y + 2., w, lane - 4., body);
                if let Some(wave) = look.channel_waves.get(&(clip.path.clone(), channel)) {
                    let ink: Hsla = rgb(0xd0d0d0).into();
                    let half = look.half_wave;
                    paint_wave(
                        &mut row_rect,
                        clip,
                        wave,
                        (x, w),
                        (y + 2., lane - 4.),
                        (width, scale),
                        (ink.opacity(0.7), half),
                    );
                }
                if w > 6. {
                    row_rect(x, y + 2., 1., lane - 4., rgb(0x101010).into());
                }
            }
            continue;
        }
        let video = camera.video.is_some();
        let default = if video { 0x4a6fa5 } else { 0x4f8a5b };
        for clip in &model.tracks[track].clips {
            // Sliding to where a synchronization placed it, from another row too.
            let slide = look.slides.get(&clip.path);
            let start = slide.map_or(clip.start, |(from, _, e)| from + (clip.start - from) * *e as f64);
            let y = match slide {
                Some((_, Some(from_row), e)) => row_y(*from_row) + (row_y(row) - row_y(*from_row)) * e,
                _ => row_y(row),
            };
            if start > b || start + clip.duration < a || y >= rows_bottom || y + lane <= rows_top {
                continue;
            }
            let x = x_of(start);
            let w = (x_of(start + clip.duration) - x).max(1.);
            if look.target.as_ref() == Some(&clip.path) {
                outlines.push((x, w, y, true));
            } else if look.hovered.as_ref() == Some(&clip.path) {
                outlines.push((x, w, y, false));
            }
            let dim = |color: Hsla| if row == active { color } else { color.opacity(0.7) };
            if let Some(analysed) = &look.analysed {
                // Its sound being analysed: faint, its envelope appearing as
                // it goes (filling, where there is none to show).
                let done = analysed.get(&clip.path).copied().unwrap_or(0.0).clamp(0.0, 1.0);
                let grey: Hsla = rgb(0x707070).into();
                row_rect(x, y + 3., w, lane - 6., grey.opacity(0.3));
                match look.waves.get(&clip.path) {
                    Some(wave) => {
                        let half = look.half_wave;
                        paint_wave(
                            &mut row_rect,
                            clip,
                            wave,
                            (x, w),
                            (y + 3., lane - 6.),
                            (width, scale),
                            (dim(grey), half),
                        )
                    }
                    None => row_rect(x, y + 3., w * done, lane - 6., dim(grey)),
                }
                if w > 6. {
                    row_rect(x, y + 3., 1., lane - 6., rgb(0x101010).into());
                }
                continue;
            }
            let named = match look.sync_colors.now(clip) {
                Some(now) => now.map(crate::engine::audio_alignment::ClipColor::name),
                None => clip.color.as_deref(),
            };
            let base = named.and_then(clip_color).unwrap_or(default);
            let color = dim(rgb(base).into());
            row_rect(x, y + 3., w, lane - 6., color);
            if let Some(wave) = look.waves.get(&clip.path) {
                let ink: Hsla = rgb(0x101010).into();
                // Below pictures all along the clip, in a strip of its own.
                let strip = if video { look.wave_strip } else { 0. };
                let (wy, wh) = if strip > 0. { (y + lane - 3. - strip, strip) } else { (y + 3., lane - 6.) };
                let half = look.half_wave;
                paint_wave(&mut row_rect, clip, wave, (x, w), (wy, wh), (width, scale), (ink.opacity(0.4), half));
            }
            // Its clock drifts enough to move its ends half a frame or more:
            // an orange notch at each end.
            if drift_shows(clip, model.fps) && w > 10. {
                let notch: Hsla = rgb(0xe8803a).into();
                row_rect(x + 1., y + 3., 3., 4., notch);
                row_rect(x + w - 4., y + 3., 3., 4., notch);
            }
            if w > 6. {
                // A thin dark edge between consecutive clips.
                row_rect(x, y + 3., 1., lane - 6., rgb(0x101010).into());
            }
            if let Some(&kinds) = look.badges.get(&clip.path) {
                badges.push((x, w, y, kinds));
            }
        }
    }
    // In–Out: shaded between, a line at each with a flag at the top
    // pointing into the range (In's to the right, Out's to the left).
    let height = f32::from(bounds.size.height);
    let mark = Hsla::from(gpui::rgb(0x4fc3f7));
    if let (Some(i), Some(o)) = in_out {
        rect(x_of(i), 0., x_of(o) - x_of(i), height, mark.opacity(0.22));
        rect(x_of(i), 0., x_of(o) - x_of(i), 3., mark);
    }
    for (at, is_in) in [(in_out.0, true), (in_out.1, false)] {
        let Some(at) = at else { continue };
        let x = x_of(at);
        rect(x - 1., 0., 2., height, mark);
        rect(if is_in { x - 1. } else { x - 9. }, 0., 10., 12., mark);
    }
    // Playhead.
    let x = x_of(playhead);
    rect(x - 1., 0., 2., f32::from(bounds.size.height), t.accent);
    // Pictures in the video clips, each within its clip and the rows (after
    // the rest, which `rect` draws), the playhead over them again.
    for tile in &look.tiles {
        // Inside a frame of the clip's color: where it starts and ends, and
        // which row it is, stay plain.
        let h = lane - 6. - 2. * TILE_FRAME - look.wave_strip;
        let y = row_y(tile.row) + 3. + TILE_FRAME;
        let end = tile.clip.0 + (tile.clip.1 - tile.clip.0) * tile.shown.clamp(0., 1.);
        let (x0, x1) = ((tile.clip.0 + TILE_FRAME).max(0.), (end - TILE_FRAME).min(width));
        let (y0, y1) = (y.max(rows_top), (y + h).min(rows_bottom));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let origin = bounds.origin;
        let mask = Bounds::new(origin + gpui::point(px(x0), px(y0)), gpui::size(px(x1 - x0), px(y1 - y0)));
        let at = Bounds::new(origin + gpui::point(px(tile.x), px(y)), gpui::size(px(tile.w), px(h)));
        window.with_content_mask(Some(gpui::ContentMask { bounds: mask }), |window| {
            let _ = window.paint_image(at, gpui::Corners::default(), tile.image.clone(), 0, false);
            // Coming in: the clip's frame color over it, thinning out.
            if tile.fade < 1. {
                window.paint_quad(gpui::fill(at, t.surface.opacity(1. - tile.fade)));
            }
            // Rows not chosen are dimmer, as their colors are.
            if tile.row != active {
                window.paint_quad(gpui::fill(at, t.surface.opacity(0.3)));
            }
        });
    }
    // Clips changed on their own: "fx", "LUT" in their top right corner,
    // over their pictures.
    paint_clip_badges(window, cx, bounds, &badges, (width, rows_top, rows_bottom, lane), t);
    // Only within the lanes: scrolled away, not over the tracks' names.
    if !look.tiles.is_empty() && (0. ..=width).contains(&x) {
        let at = Bounds::new(bounds.origin + gpui::point(px(x - 1.), px(0.)), gpui::size(px(2.), bounds.size.height));
        window.paint_quad(fill(at, t.accent));
    }
    // The sync target chosen: a thick accent frame, its clip tinted; the one
    // a click would choose: a thin light frame.
    for (x, w, y, chosen) in outlines {
        let (x0, x1) = (x.max(0.), (x + w).min(width));
        let (y0, y1) = ((y + 2.).max(rows_top), (y + lane - 2.).min(rows_bottom));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let mask = Bounds::new(bounds.origin + gpui::point(px(x0), px(y0)), gpui::size(px(x1 - x0), px(y1 - y0)));
        let at = Bounds::new(bounds.origin + gpui::point(px(x), px(y + 2.)), gpui::size(px(w), px(lane - 4.)));
        let (color, thick) = if chosen { (t.accent, 3.) } else { (t.text, 2.) };
        window.with_content_mask(Some(gpui::ContentMask { bounds: mask }), |window| {
            if chosen {
                window.paint_quad(fill(at, t.accent.opacity(0.25)));
            }
            window.paint_quad(gpui::outline(at, color, gpui::BorderStyle::Solid).border_widths(px(thick)));
        });
    }
    // Where the lanes are scrolled to, when they don't all fit.
    let total = cameras.len() as f32 * lane;
    let shown = f32::from(bounds.size.height) - rows_top;
    if total > shown + 0.5 {
        let (y, h) = vbar_thumb(rows_top, shown, total, scroll);
        let right = bounds.right();
        let mut bar = |x: f32, y: f32, w: f32, h: f32, color: Hsla| {
            window.paint_quad(fill(Bounds::new(point(right - px(x), bounds.top() + px(y)), size(px(w), px(h))), color));
        };
        bar(VBAR_W, rows_top, VBAR_W, shown, t.text_dim.opacity(0.12));
        bar(VBAR_W - 1., y, VBAR_W - 2., h, t.text_dim.opacity(0.7));
    }
}

/// The "fx" and "LUT" badges of clips with changes of their own, at each
/// clip's top right (clips too narrow for them go without).
fn paint_clip_badges(
    window: &mut Window,
    cx: &mut gpui::App,
    bounds: Bounds<Pixels>,
    badges: &[(f32, f32, f32, u8)],
    (width, top, bottom, lane): (f32, f32, f32, f32),
    t: Theme,
) {
    // Within the clip's height (it is drawn 3 px in from the lane's edges).
    let bh = (lane - 8.).min(12.);
    if bh < 8. {
        return;
    }
    let font = gpui::Font { weight: gpui::FontWeight::SEMIBOLD, ..gpui::font(".SystemUIFont") };
    let size = px((bh - 2.).min(9.));
    for &(x, w, y, kinds) in badges {
        let by = y + (lane - bh) / 2.;
        if by < top || by + bh > bottom {
            continue;
        }
        let mut right = (x + w - 4.).min(width - 2.);
        for (bit, label) in [(BADGE_LUT, "LUT"), (BADGE_FX, "fx")] {
            if kinds & bit == 0 {
                continue;
            }
            let run = gpui::TextRun {
                len: label.len(),
                font: font.clone(),
                color: t.text,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = window.text_system().shape_line(label.into(), size, &[run], None);
            let bw = f32::from(line.width) + 6.;
            let left = right - bw;
            if left < x + 4. || left < 0. {
                break;
            }
            let at = Bounds::new(bounds.origin + point(px(left), px(by)), size_of(bw, bh));
            window.paint_quad(fill(at, gpui::black().opacity(0.65)).corner_radii(px(3.)));
            let _ = line.paint(bounds.origin + point(px(left + 3.), px(by - 0.5)), px(bh), window, cx);
            right = left - 2.;
        }
    }
}

fn size_of(w: f32, h: f32) -> gpui::Size<Pixels> {
    size(px(w), px(h))
}

/// A grid cell for the chrome: camera, name, whether it records now,
/// whether its picture is from before a jump still under way, the color
/// transform applied to it, and the size setter of the player drawing it.
/// A grid cell: camera, name, records, waiting, (LUT label, stream shown), sizes.
/// A camera label's LUT, stream shown (HQ/LQ) and extended info (a line on
/// the video, one on the sound).
pub(super) type CellBadges =
    (Option<String>, Option<&'static str>, Option<(Option<String>, Option<String>, Option<super::live_info::Live>)>);

pub(super) type GridCell = (usize, String, bool, bool, CellBadges, SizeSetter);

/// Sets a grid camera's sizes: its cell's, and the whole picture's, which
/// the focus key may make it (`Controls::room_size`).
pub(super) type SizeSetter = Box<dyn Fn((u32, u32), (u32, u32))>;

/// The scroll bar's thumb in a bar `w` wide: its width and left edge, for a
/// view starting at `at` and `share` wide (both parts of the whole range).
/// A thumb is never too small to take hold of.
/// Dragging the timeline's scroll bar.
#[derive(Clone, Copy)]
struct BarDrag {
    /// Where the press was (x).
    from: f32,
    /// The view then.
    view: (f64, f64),
    /// An end of the thumb (`true`: the right one) that is dragged to zoom; `None`: the whole thumb.
    edge: Option<bool>,
}

/// How near an end of the scroll bar's thumb a press grabs that end (px).
const GRIP: f32 = 7.0;

fn bar_thumb(w: f32, at: f32, share: f32) -> (f32, f32) {
    let tw = (share * w).clamp(24f32.min(w), w);
    let free = (1.0 - share).max(1e-6);
    let tx = (at / free).clamp(0., 1.) * (w - tw);
    (tw, tx)
}

/// Filmstrip pictures of the sequence's files, for hovering over the
/// timeline: from the cache that playing a file fills, never made here.
#[derive(Default)]
struct Thumbs {
    files: std::collections::HashMap<std::path::PathBuf, ThumbFile>,
    /// Caches read in the background, to be taken in.
    inbox: Arc<parking_lot::Mutex<Vec<ReadCache>>>,
    /// The picture shown: its file and sample.
    shown: Option<(std::path::PathBuf, usize, super::thumbnails::Preview)>,
    /// Pictures in the lanes, by file and sample (`usize::MAX`: the file's
    /// one picture), with when each was last drawn (for making room).
    tiles: std::collections::HashMap<(std::path::PathBuf, usize), (Arc<RenderImage>, u64)>,
    /// When each lane picture was first decoded (it fades in).
    born: std::collections::HashMap<gpui::ImageId, Instant>,
    /// Each file's pictures' shape (from the first decoded, at its own size).
    shapes: std::collections::HashMap<std::path::PathBuf, f32>,
    /// The lanes' drawing count: pictures drawn in this one or the last are
    /// never given up to make room.
    frame: u64,
    /// Files found without pictures, for the UI to have them made.
    missing: Vec<std::path::PathBuf>,
}

/// A file's pictures as read in the background (`None`: there are none yet).
type ReadCache = (std::path::PathBuf, Option<ThumbFile>);

enum ThumbFile {
    Reading,
    /// No pictures yet; playing the file may make them, so look again later.
    Missing(Instant),
    /// A filmstrip: pictures through the file.
    Ready(Arc<HoverCache>),
    /// Only the file's one picture, as the playlist shows it.
    Single(crate::engine::thumbnails::Thumbnail),
}

use crate::engine::thumbnails::cache::HoverCache;

/// Files whose caches are kept at once.
const THUMB_FILES: usize = 256;
/// A clip narrower than this (px) has no pictures in its lane.
const TILE_MIN_CLIP: f32 = 16.;
/// Lane pictures are made at most this tall (device pixels).
const MAX_TILE_H: u32 = 192;
/// A lane picture fades in over this long when it first comes.
const TILE_FADE: Duration = Duration::from_millis(180);
/// A file without pictures is looked at again after this (they may be being made).
const MISSING_AGAIN: Duration = Duration::from_secs(5);
/// Pictures kept for the lanes.
const TILES_KEPT: usize = 400;
/// Pictures decoded for the lanes in one frame; the rest come in the next ones.
const TILES_PER_FRAME: usize = 12;

impl Thumbs {
    /// Lets go of the pictures of files not in `keep` (the surveillance
    /// time frame moved away from them).
    fn keep_only(&mut self, keep: &std::collections::HashSet<&std::path::Path>) {
        self.files.retain(|p, file| matches!(file, ThumbFile::Reading) || keep.contains(p.as_path()));
        self.tiles.retain(|(p, _), _| keep.contains(p.as_path()));
        if self.shown.as_ref().is_some_and(|(p, ..)| !keep.contains(p.as_path())) {
            self.shown = None;
        }
    }

    /// Whether caches came in since last asked (the view redraws).
    fn loaded(&self) -> bool {
        !self.inbox.lock().is_empty()
    }

    /// The picture of `camera` at timeline time `t`, and the image it
    /// replaced (to be freed).
    #[allow(clippy::too_many_arguments)]
    fn picture(
        &mut self,
        model: &Sequence,
        cameras: &[Camera],
        camera: usize,
        t: f64,
        policy: crate::engine::thumbnails::ThumbnailPolicy,
        directory: std::path::PathBuf,
        wake: Option<Wake>,
    ) -> (Option<(super::thumbnails::Preview, bool)>, Option<gpui::ImageId>) {
        for (path, file) in self.inbox.lock().drain(..) {
            self.files.insert(path, file.unwrap_or(ThumbFile::Missing(Instant::now())));
        }
        let Some(track) = cameras.get(camera).and_then(|c| c.video) else { return (None, None) };
        let Some(clip) = model.clip_at(track, t).map(|i| &model.tracks[track].clips[i]) else { return (None, None) };
        let at = clip.file_time(t);
        let cache = match self.files.get(&clip.path) {
            Some(ThumbFile::Ready(cache)) => cache.clone(),
            Some(ThumbFile::Single(thumbnail)) => {
                // The same picture wherever the pointer is on the clip.
                if let Some((path, usize::MAX, preview)) = &self.shown
                    && *path == clip.path
                {
                    return (Some((preview.clone(), false)), None);
                }
                let thumbnail =
                    crate::engine::thumbnails::Thumbnail { time: thumbnail.time, image: thumbnail.image.clone() };
                let preview = super::thumbnails::Preview::from_bgra(thumbnail);
                let old = self.shown.replace((clip.path.clone(), usize::MAX, preview.clone()));
                return (Some((preview, false)), old.map(|(_, _, p)| p.image.id));
            }
            Some(ThumbFile::Reading) => return (None, None),
            Some(ThumbFile::Missing(since)) if since.elapsed() < MISSING_AGAIN => return (None, None),
            _ => {
                self.read(clip.path.clone(), policy, directory, wake);
                return (None, None);
            }
        };
        let times: Vec<f64> = cache.sample_times().collect();
        let index = times.partition_point(|time| *time < at);
        let index = [index.saturating_sub(1), index.min(times.len().saturating_sub(1))]
            .into_iter()
            .min_by(|x, y| (times[*x] - at).abs().total_cmp(&(times[*y] - at).abs()));
        let Some(index) = index.filter(|_| !times.is_empty()) else { return (None, None) };
        if let Some((path, i, preview)) = &self.shown
            && *path == clip.path
            && *i == index
        {
            return (Some((preview.clone(), true)), None);
        }
        let Ok(mut thumbnail) = cache.decode_at(index, &AtomicBool::new(false)) else { return (None, None) };
        // Decoded as RGBA; pictures are drawn from BGRA, as the filmstrip's,
        // with the file's color transform.
        crate::engine::color::thumbnail_to_bgra(&clip.path, &mut thumbnail.image);
        let preview = super::thumbnails::Preview::from_bgra(thumbnail);
        let old = self.shown.replace((clip.path.clone(), index, preview.clone()));
        (Some((preview, true)), old.map(|(_, _, p)| p.image.id))
    }

    /// The picture for a lane of `file` at `at` seconds into it, `height`
    /// device pixels high (decoded now if `budget` allows), the images it
    /// pushed out (to be freed), and its shape (width / height). `None`:
    /// none yet (the file's pictures are being read, made, or the budget is
    /// spent).
    #[allow(clippy::too_many_arguments)]
    fn tile(
        &mut self,
        file: &Path,
        (at, range): (f64, (f64, f64)),
        height: u32,
        policy: crate::engine::thumbnails::ThumbnailPolicy,
        directory: &Path,
        wake: Option<Wake>,
        budget: &mut usize,
        freed: &mut Vec<gpui::ImageId>,
    ) -> Option<(Arc<RenderImage>, f32, bool)> {
        for (path, read) in self.inbox.lock().drain(..) {
            if read.is_none() {
                self.missing.push(path.clone());
            }
            self.files.insert(path, read.unwrap_or(ThumbFile::Missing(Instant::now())));
        }
        let index = match self.files.get(file) {
            Some(ThumbFile::Ready(cache)) => {
                let times: Vec<f64> = cache.sample_times().collect();
                let i = times.partition_point(|time| *time < at);
                let nearest = [i.saturating_sub(1), i.min(times.len().saturating_sub(1))]
                    .into_iter()
                    .filter(|_| !times.is_empty())
                    .min_by(|x, y| (times[*x] - at).abs().total_cmp(&(times[*y] - at).abs()))?;
                // Any picture already made within the place's stretch will
                // do (not the very moment): a place keeps what it shows
                // while the lanes are resized or moved.
                let (from, to) = (times.partition_point(|t| *t < range.0), times.partition_point(|t| *t <= range.1));
                (from..to)
                    .filter(|i| self.tiles.contains_key(&(file.to_path_buf(), *i)))
                    .min_by(|x, y| (times[*x] - at).abs().total_cmp(&(times[*y] - at).abs()))
                    .unwrap_or(nearest)
            }
            Some(ThumbFile::Single(_)) => usize::MAX,
            Some(ThumbFile::Reading) => return None,
            Some(ThumbFile::Missing(since)) if since.elapsed() < MISSING_AGAIN => return None,
            _ => {
                self.read(file.to_path_buf(), policy, directory.to_path_buf(), wake);
                return None;
            }
        };
        let key = (file.to_path_buf(), index);
        if let Some((image, used)) = self.tiles.get_mut(&key) {
            *used = self.frame;
            let size = image.size(0);
            let shape = size.width.0 as f32 / size.height.0.max(1) as f32;
            // Made for lanes much lower than now: made again, sharp, the
            // old one shown meanwhile (a quarter's leeway: no remaking at
            // every step of a resize).
            let sharp = size.height.0 as u32 * 4 >= height.min(MAX_TILE_H) * 3;
            if sharp || *budget == 0 {
                return Some((image.clone(), shape, sharp));
            }
        }
        // The file's first picture fades in; later ones replace a stand-in.
        let first = !self.tiles.keys().any(|(path, _)| path == file);
        if *budget == 0 {
            // Not this frame: the nearest picture of the file already made
            // stands in (rather than a gap of the clip's color).
            let (near, used) = self
                .tiles
                .iter_mut()
                .filter(|((path, _), _)| path == file)
                .min_by_key(|((_, i), _)| i.abs_diff(index))
                .map(|(_, (image, used))| (image.clone(), used))?;
            *used = self.frame;
            let size = near.size(0);
            return Some((near, size.width.0 as f32 / size.height.0.max(1) as f32, false));
        }
        *budget -= 1;
        let mut picture = match self.files.get(file)? {
            ThumbFile::Ready(cache) => {
                let mut picture = cache.decode_at(index, &AtomicBool::new(false)).ok()?;
                crate::engine::color::thumbnail_to_bgra(file, &mut picture.image);
                picture
            }
            ThumbFile::Single(picture) => {
                crate::engine::thumbnails::Thumbnail { time: picture.time, image: picture.image.clone() }
            }
            _ => return None,
        };
        // No larger than it is drawn: hundreds are kept.
        let (w, h) = picture.image.dimensions();
        self.shapes.entry(file.to_path_buf()).or_insert(w as f32 / h.max(1) as f32);
        let height = height.min(MAX_TILE_H);
        if h > height.max(16) {
            let nw = ((w as f32 * height as f32 / h as f32).round() as u32).max(1);
            picture.image = image::imageops::resize(&picture.image, nw, height, image::imageops::FilterType::Triangle);
        }
        let shape = picture.image.width() as f32 / picture.image.height().max(1) as f32;
        let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(picture.image)]));
        if self.tiles.len() >= TILES_KEPT {
            // The longest unseen give way; never one drawn in this drawing
            // or the last (they blinked away while resizing).
            let recent = self.frame.saturating_sub(1);
            let mut by_age: Vec<_> = self
                .tiles
                .iter()
                .filter(|(_, (_, used))| *used < recent)
                .map(|(k, (_, used))| (*used, k.clone()))
                .collect();
            by_age.sort_by_key(|(used, _)| *used);
            for (_, old) in by_age.into_iter().take(TILES_KEPT / 4) {
                if let Some((image, _)) = self.tiles.remove(&old) {
                    self.born.remove(&image.id);
                    freed.push(image.id);
                }
            }
        }
        if let Some((old, _)) = self.tiles.insert(key, (image.clone(), self.frame)) {
            self.born.remove(&old.id);
            freed.push(old.id);
        }
        if first {
            self.born.insert(image.id, Instant::now());
        }
        Some((image, shape, true))
    }

    /// How far a lane picture has faded in (0 to 1).
    fn shown(&mut self, image: gpui::ImageId) -> f32 {
        let Some(born) = self.born.get(&image) else { return 1. };
        let t = born.elapsed().as_secs_f32() / TILE_FADE.as_secs_f32();
        if t >= 1. {
            self.born.remove(&image);
        }
        t.min(1.)
    }

    fn read(
        &mut self,
        path: std::path::PathBuf,
        policy: crate::engine::thumbnails::ThumbnailPolicy,
        directory: std::path::PathBuf,
        wake: Option<Wake>,
    ) {
        if self.files.len() >= THUMB_FILES {
            // Those without pictures first; only if that isn't enough, the rest.
            self.files.retain(|_, file| !matches!(file, ThumbFile::Missing(_)));
            if self.files.len() >= THUMB_FILES {
                self.files.retain(|_, file| matches!(file, ThumbFile::Reading));
            }
        }
        self.files.insert(path.clone(), ThumbFile::Reading);
        let inbox = self.inbox.clone();
        let _ = std::thread::Builder::new().name("seq-thumbs".into()).spawn(move || {
            let stop = AtomicBool::new(false);
            let source = MediaSource::File(path.clone());
            let file =
                crate::engine::probe::probe(&source, &crate::engine::EngineConfig::default()).and_then(|probe| {
                    read_thumbnails(&path, probe.video_stream?, probe.duration, policy, &directory, &stop)
                });
            inbox.lock().push((path, file));
            if let Some(wake) = wake {
                wake();
            }
        });
    }
}

/// The best pictures there are of a file, made by anything before: a
/// filmstrip as the settings ask for, else any filmstrip of it, else the
/// one picture the playlist shows for it.
fn read_thumbnails(
    path: &Path,
    stream: usize,
    duration: f64,
    policy: crate::engine::thumbnails::ThumbnailPolicy,
    directory: &Path,
    stop: &AtomicBool,
) -> Option<ThumbFile> {
    use crate::engine::thumbnails::sequence::{SourcePictures, best_cached};
    Some(match best_cached(path, stream, duration, policy, directory, stop)? {
        SourcePictures::Filmstrip(cache) => ThumbFile::Ready(Arc::new(cache)),
        SourcePictures::Single(mut picture) => {
            // Decoded as RGBA; pictures are drawn from BGRA.
            crate::engine::color::thumbnail_to_bgra(path, &mut picture.image);
            ThumbFile::Single(picture)
        }
    })
}

/// A file's sound envelope over its length (seconds).
type Wave = (Arc<crate::engine::waveform::Peaks>, f64);
/// A file's envelope as read in the background (`None`: there is none yet).
type ReadWave = (PathBuf, Option<Wave>);

/// The sequence's files' sound envelopes, from the cache playing a file (or
/// synchronizing) fills, never made here; read in the background.
#[derive(Default)]
struct Waves {
    files: std::collections::HashMap<PathBuf, WaveFile>,
    inbox: Arc<parking_lot::Mutex<Vec<ReadWave>>>,
    /// Files found without a waveform, for the UI to have it made.
    missing: Vec<PathBuf>,
    /// When each was last asked to be made.
    asked: std::collections::HashMap<PathBuf, Instant>,
}

enum WaveFile {
    Reading,
    /// None yet; looked at again later.
    Missing(Instant),
    /// The envelope over the file's length (seconds).
    Ready(Wave),
}

impl Waves {
    /// Lets go of the envelopes of files not in `keep`.
    fn keep_only(&mut self, keep: &std::collections::HashSet<&std::path::Path>) {
        self.files.retain(|p, file| matches!(file, WaveFile::Reading) || keep.contains(p.as_path()));
        self.asked.retain(|p, _| keep.contains(p.as_path()));
    }

    fn has_arrivals(&self) -> bool {
        !self.inbox.lock().is_empty()
    }

    fn get(&mut self, path: &Path, directory: &Path, wake: Option<Wake>) -> Option<Wave> {
        for (file, read) in self.inbox.lock().drain(..) {
            if read.is_none() {
                self.missing.push(file.clone());
            }
            let entry = read.map_or(WaveFile::Missing(Instant::now()), WaveFile::Ready);
            self.files.insert(file, entry);
        }
        match self.files.get(path) {
            Some(WaveFile::Ready(wave)) => return Some(wave.clone()),
            Some(WaveFile::Reading) => return None,
            Some(WaveFile::Missing(since)) if since.elapsed() < MISSING_AGAIN => return None,
            _ => {}
        }
        self.files.insert(path.to_path_buf(), WaveFile::Reading);
        let (inbox, file, directory) = (self.inbox.clone(), path.to_path_buf(), directory.to_path_buf());
        let _ = std::thread::Builder::new().name("seq-waves".into()).spawn(move || {
            let source = MediaSource::File(file.clone());
            let read = crate::engine::probe::probe(&source, &crate::engine::EngineConfig::default()).and_then(|p| {
                let peaks = crate::engine::waveform::load_cached(&file, p.audio_stream?, &directory).ok()?;
                (p.duration > 0.0).then(|| (Arc::new(peaks), p.duration))
            });
            inbox.lock().push((file, read));
            if let Some(wake) = wake {
                wake();
            }
        });
        None
    }
}

/// Draws `clip`'s sound envelope over `x`..`x + w` (its extent on the
/// lanes), centred in `y`..`y + h`: a line a pixel wide per column, as high
/// as the loudest moment it covers.
#[allow(clippy::too_many_arguments)]
/// Seconds of sound the pointer's card shows, the moment in the middle.
const WAVE_AROUND: f64 = 6.;

/// The sound of a file around `now` (its own seconds), `WAVE_AROUND`
/// across `bounds`, with a line at `now`.
fn paint_wave_around(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    (peaks, duration): (&crate::engine::waveform::Peaks, f64),
    now: f64,
    (bar, line): (Hsla, Hsla),
    half: bool,
) {
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let bins = peaks.len();
    if bins == 0 || duration <= 0. || w < 2. {
        return;
    }
    let bin_of = |seconds: f64| ((seconds / duration) * bins as f64).clamp(0., bins as f64) as usize;
    let per_px = WAVE_AROUND / w as f64;
    let start = now - WAVE_AROUND / 2.;
    for col in 0..w as i32 {
        let from = start + col as f64 * per_px;
        if from + per_px < 0. || from > duration {
            continue;
        }
        let (b0, b1) = (bin_of(from), bin_of(from + per_px));
        let peak = peaks[b0.min(bins - 1)..b1.max(b0 + 1).min(bins)]
            .iter()
            .map(|[lo, hi]| (*lo as i32).abs().max((*hi as i32).abs()))
            .max()
            .unwrap_or(0) as f32
            / 32768.;
        let tall = ((h - 4.) * peak.min(1.)).max(1.);
        // Half: from the bottom up (2 px margin), else around the middle.
        let top = if half { h - 2. - tall } else { (h - tall) / 2. };
        window
            .paint_quad(fill(Bounds::new(bounds.origin + point(px(col as f32), px(top)), size(px(1.), px(tall))), bar));
    }
    window.paint_quad(fill(
        Bounds::new(bounds.origin + point(px(w / 2. - 0.5), px(0.)), size(px(1.), px(h))),
        line.opacity(0.8),
    ));
}

fn paint_wave(
    rect: &mut impl FnMut(f32, f32, f32, f32, Hsla),
    clip: &Clip,
    (peaks, duration): &Wave,
    (x, w): (f32, f32),
    (y, h): (f32, f32),
    (width, scale): (f32, f32),
    (color, half): (Hsla, bool),
) {
    let bins = peaks.len();
    if bins == 0 || *duration <= 0. || w < 1. {
        return;
    }
    let bin_of = |seconds: f64| ((seconds / duration) * bins as f64).clamp(0., bins as f64) as usize;
    // Columns a device pixel wide counted from the clip's start (which is
    // on the pixel grid): each shows the same stretch of sound however the
    // timeline scrolls (columns on the screen's grid shimmered).
    let step = 1. / scale.max(1.);
    let per_col = clip.duration / w as f64 * step as f64;
    let first = ((0. - x) / step).floor().max(0.) as i32;
    let last = (((x + w).min(width) - x) / step).ceil() as i32;
    for i in first..last {
        let col = x + i as f32 * step;
        let into = i as f64 * per_col;
        let (b0, b1) = (bin_of(clip.source_start + into), bin_of(clip.source_start + into + per_col));
        let peak = peaks[b0.min(bins - 1)..b1.max(b0 + 1).min(bins)]
            .iter()
            .map(|[lo, hi]| (*lo as i32).abs().max((*hi as i32).abs()))
            .max()
            .unwrap_or(0) as f32
            / 32768.;
        let bar = (h - 4.) * peak.min(1.);
        if bar >= 0.5 {
            let top = if half { y + h - 2. - bar } else { y + (h - bar) / 2. };
            rect(col, top, step, bar, color);
        }
    }
}

/// The color of the sky at `hours` past midnight: night blue, a rosy
/// dawn, yellowish day, an orange evening and a violet dusk. Muted on a dark
/// theme, at full strength on a light one (`light`).
fn sky(hours: f64, light: bool) -> Hsla {
    const STOPS: [(f64, [f32; 3]); 9] = [
        (0.0, [30., 45., 95.]),
        (4.5, [38., 56., 115.]),
        (6.5, [196., 118., 96.]),
        (9.0, [212., 188., 104.]),
        (16.0, [218., 194., 108.]),
        (18.5, [228., 140., 62.]),
        (20.5, [148., 82., 112.]),
        (22.0, [36., 52., 106.]),
        (24.0, [30., 45., 95.]),
    ];
    let i = STOPS.iter().rposition(|(h, _)| *h <= hours).unwrap_or(0).min(STOPS.len() - 2);
    let ((h0, c0), (h1, c1)) = (STOPS[i], STOPS[i + 1]);
    let f = (((hours - h0) / (h1 - h0)).clamp(0.0, 1.0)) as f32;
    // Muted on dark: enough to tell night from day, not to draw the eye.
    let strength = if light { 1.0 } else { 0.7 };
    let mix = |k: usize| ((c0[k] + (c1[k] - c0[k]) * f) * strength).round() as u32;
    rgb((mix(0) << 16) | (mix(1) << 8) | mix(2)).into()
}

impl PlayerView {
    /// Writes each camera clip's color transform, as the settings now
    /// resolve it, into the open sequence's timeline when NAVP made it (for
    /// its Resolve script). Others keep theirs in NAVP's settings only.
    /// Reads the files' metadata in the background.
    pub(super) fn sequence_colors_changed(&mut self, _cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_ref() else { return };
        let Some(source) = seq.source.clone() else { return };
        if !seq.model.navp_made {
            return;
        }
        let store = self.media_overrides.read();
        let global = self.settings.color_transform.clone();
        type Wanted = (PathBuf, crate::engine::color::ColorTransform, f32, crate::engine::color::Style);
        let mut files: Vec<Wanted> = Vec::new();
        for clip in seq.model.tracks.iter().filter(|t| t.video).flat_map(|t| &t.clips) {
            if !files.iter().any(|(p, ..)| *p == clip.path) {
                let o = store.effective(&clip.path);
                files.push((
                    clip.path.clone(),
                    o.color.unwrap_or_else(|| global.clone()),
                    o.exposure.unwrap_or(self.settings.log_exposure),
                    o.style.unwrap_or_else(|| self.settings.creative_style.clone()),
                ));
            }
        }
        drop(store);
        let dir = crate::settings::lut_dir();
        let last_node = self.settings.resolve_transform_last_node;
        let managed = self.settings.resolve_color_managed;
        let spawned = std::thread::Builder::new().name("color-otio".into()).spawn(move || {
            super::background_priority::lower();
            let transforms = files
                .into_iter()
                .map(|(path, choice, exposure, style)| {
                    use crate::engine::color;
                    let transform = color::for_file(&path, &choice, exposure, &dir);
                    // The look as a LUT of its own (a node after the
                    // transform), and both in one for a clip with one node.
                    let look = style.file(&dir).map(|lut| (style.label(), lut));
                    let combined = match (&transform, &look) {
                        (Some(_), Some(_)) => color::with_style(transform.clone(), &style, &dir).map(|r| r.lut),
                        _ => None,
                    };
                    (path, crate::sequence::ClipColor { transform, look, combined })
                })
                .collect();
            if let Err(e) = crate::sequence::write_color_transforms(&source, &transforms, last_node, managed) {
                log::warn!("color transforms into {}: {e:#}", source.display());
            }
        });
        if let Err(e) = spawned {
            log::warn!("color transforms: {e}");
        }
    }
}

/// A legend entry's swatch in its kind's color; hidden, hollow and struck
/// through.
fn legend_swatch(swatch: Hsla, off: bool, t: Theme) -> gpui::Div {
    div()
        .relative()
        .size(px(9.))
        .rounded(px(2.))
        .when(!off, |d| d.bg(swatch))
        .when(off, |d| d.border_1().border_color(swatch.opacity(0.6)))
        .when(off, |d| {
            let ink = t.text_dim;
            d.child(
                canvas(
                    |_, _, _| (),
                    move |b, _, window, _| {
                        let mut path = gpui::PathBuilder::stroke(px(1.2));
                        path.move_to(point(b.left() - px(1.), b.bottom() + px(1.)));
                        path.line_to(point(b.right() + px(1.), b.top() - px(1.)));
                        if let Ok(path) = path.build() {
                            window.paint_path(path, ink);
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
        })
}

/// How long legend entries take to slide to their places after a swap.
const LEGEND_SLIDE: Duration = Duration::from_millis(160);

/// A stream quality's short label in the timeline's header, and what it means.
fn quality_label(quality: StreamQuality) -> (&'static str, &'static str) {
    match quality {
        StreamQuality::High => ("HQ", "High quality: main stream"),
        StreamQuality::Grid => ("AQ", "Adaptive quality: LQ in larger grids (Preferences), every camera alike"),
        StreamQuality::Low => ("LQ", "Low quality: low bitrate stream"),
    }
}
