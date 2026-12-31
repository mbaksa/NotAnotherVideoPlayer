//! A sequence's tracks opened into their sound's channels: a row for each
//! channel under its track, with its own envelope and speaker (heard alone).
//! A channel may be marked "Microphone channel": the stage's microphones
//! through the desk, clean, which tells the audience's applause from what
//! the PA played when an applause track is made from another channel.

use super::player::PlayerView;
use super::sequence_view::{AudioSource, SequencePlayback};
use super::theme::Theme;
use super::widgets::tooltip;
use crate::engine::waveform::Peaks;
use crate::icons::Icon;
use crate::sequence::AudioChannel;
use gpui::Context;
use gpui::prelude::*;
use gpui::{MouseButton, MouseDownEvent, div, px};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// One channel of a camera's sound, as a row under the camera's.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ChannelRow {
    pub channel: AudioChannel,
    /// "Ch 3": counted across the file's audio streams from 1, as editors
    /// number embedded channels; "Ch 2/Ch 3/Ch 4" for channels carrying
    /// the same sound, shown (and made envelopes of) once.
    pub label: String,
}

/// The channels of `path`'s sound, every audio stream's in order.
pub(super) fn channels_of(path: &Path, cfg: &crate::engine::EngineConfig) -> Vec<ChannelRow> {
    let info = crate::engine::probe::cached_info(path)
        .or_else(|| crate::engine::probe::sequence_media(path, cfg).map(|(_, info, _)| info));
    let Some(info) = info else { return Vec::new() };
    let mut all = Vec::new();
    for track in info.tracks_of(crate::engine::TrackKind::Audio) {
        let crate::engine::TrackId::Stream(stream) = track.id else { continue };
        all.extend((0..track.channels.max(0) as usize).map(|channel| AudioChannel { stream, channel }));
    }
    let number = |c: &AudioChannel| all.iter().position(|a| a == c).map_or(0, |i| i + 1);
    // A recorder's take: each channel by the file it comes from (Tr1, TrLR L).
    let names = crate::engine::take::read(path).map(|take| take.channel_names()).unwrap_or_default();
    let name = |c: &AudioChannel| match names.get(number(c).wrapping_sub(1)) {
        Some(name) => name.clone(),
        None => format!("Ch {}", number(c)),
    };
    // Channels with the same sound: one row.
    let groups = crate::engine::waveform::identical_channels(path, cfg)
        .inspect_err(|err| log::debug!("channels of {}: {err:#}", path.display()))
        .unwrap_or_default();
    let mut rows: Vec<ChannelRow> = Vec::new();
    for c in &all {
        let group = groups.iter().find(|g| g.contains(c));
        if group.is_some_and(|g| g.first() != Some(c)) {
            continue;
        }
        let label = match group.filter(|g| g.len() > 1) {
            Some(g) => g.iter().map(name).collect::<Vec<_>>().join("/"),
            None => name(c),
        };
        rows.push(ChannelRow { channel: *c, label });
    }
    rows
}

pub(super) type Wave = (Arc<Peaks>, f64);
/// A file's envelope: of one channel or of the sound it plays (none), and
/// fine (from the 8 kHz copy the synchronization keeps, for a timeline
/// zoomed in: the cache's 4096 points a file are far apart there) or not.
pub(super) type WaveKey = (PathBuf, Option<AudioChannel>, bool);
type WaveRead = (WaveKey, Option<Wave>);

/// Cameras' channels as they are read (camera index, its channels).
pub(super) type ChannelsInbox = Arc<parking_lot::Mutex<Vec<(usize, Vec<ChannelRow>)>>>;

enum WaveFile {
    Waiting,
    /// None could be made; tried again later.
    Failed(Instant),
    Ready(Wave),
}

/// The channels' envelopes: read from the cache, or made one at a time on a
/// thread of their own (each reads its file through), the latest asked first.
#[derive(Default)]
pub(super) struct ChannelWaves {
    files: HashMap<WaveKey, WaveFile>,
    inbox: Arc<parking_lot::Mutex<Vec<WaveRead>>>,
    queue: Arc<parking_lot::Mutex<Vec<WaveKey>>>,
    working: Arc<AtomicBool>,
    /// The files playing now: theirs are made first.
    playing: Arc<parking_lot::Mutex<Vec<PathBuf>>>,
    /// Envelopes made so far (for the task's progress).
    made: Arc<std::sync::atomic::AtomicUsize>,
    /// Stopped from the background tasks: nothing more is made until a
    /// track is opened again.
    pub stopped: bool,
    /// The view when it was stopped: on again once that moves.
    pub stopped_at: Option<(f64, f64)>,
    /// Its line among the background tasks, and `made` when it began.
    pub task: Option<(super::background_tasks::TaskId, usize)>,
}

impl ChannelWaves {
    /// The files playing now, whose channels go first.
    pub fn set_playing(&self, files: Vec<PathBuf>) {
        *self.playing.lock() = files;
    }

    /// Whether envelopes came that are not taken yet (the lanes redraw).
    pub fn has_arrivals(&self) -> bool {
        !self.inbox.lock().is_empty()
    }

    /// Envelopes waiting or being made, and how many were made so far.
    pub fn pending(&self) -> (usize, usize) {
        let waiting = self.queue.lock().len() + usize::from(self.working.load(Ordering::Acquire));
        (waiting, self.made.load(Ordering::Relaxed))
    }

    /// Stops making them: those waiting are dropped (asked again once a
    /// track is opened again).
    pub fn stop(&mut self) {
        self.stopped = true;
        for key in self.queue.lock().drain(..) {
            self.files.remove(&key);
        }
    }

    pub fn get(
        &mut self,
        (path, channel, fine): (&Path, Option<AudioChannel>, bool),
        (cfg, directory): (&crate::engine::EngineConfig, &Path),
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Option<Wave> {
        for (key, read) in self.inbox.lock().drain(..) {
            self.files.insert(key, read.map_or(WaveFile::Failed(Instant::now()), WaveFile::Ready));
        }
        // Fine envelopes are large (2.9 MB an hour): those not drawn for a
        // while go.
        if self.files.len() > 200 {
            self.files.retain(|(_, _, fine), file| !*fine || !matches!(file, WaveFile::Ready(_)));
        }
        let key = (path.to_path_buf(), channel, fine);
        match self.files.get(&key) {
            Some(WaveFile::Ready(wave)) => return Some(wave.clone()),
            _ if self.stopped => return None,
            Some(WaveFile::Waiting) => return None,
            Some(WaveFile::Failed(since)) if since.elapsed() < Duration::from_secs(60) => return None,
            _ => {}
        }
        self.files.insert(key.clone(), WaveFile::Waiting);
        self.queue.lock().push(key);
        if !self.working.swap(true, Ordering::AcqRel) {
            let (queue, inbox, working) = (self.queue.clone(), self.inbox.clone(), self.working.clone());
            let (playing, made) = (self.playing.clone(), self.made.clone());
            let (cfg, directory) = (cfg.clone(), directory.to_path_buf());
            let spawned = std::thread::Builder::new().name("channel-waves".into()).spawn(move || {
                super::background_priority::lower();
                loop {
                    // The files playing first, else the latest asked.
                    let next = {
                        let mut queue = queue.lock();
                        let playing = playing.lock();
                        match queue.iter().rposition(|(path, _, _)| playing.contains(path)) {
                            Some(at) => Some(queue.remove(at)),
                            None => queue.pop(),
                        }
                    };
                    let Some((path, channel, fine)) = next else {
                        working.store(false, Ordering::Release);
                        // Asked for meanwhile: go on.
                        if queue.lock().is_empty() || working.swap(true, Ordering::AcqRel) {
                            break;
                        }
                        continue;
                    };
                    let read = match (channel, fine) {
                        (_, true) => fine_wave_of(&path, channel, &cfg, &directory),
                        (Some(channel), false) => wave_of(&path, channel, &cfg, &directory),
                        (None, false) => None,
                    };
                    inbox.lock().push(((path, channel, fine), read));
                    made.fetch_add(1, Ordering::Relaxed);
                    if let Some(wake) = &wake {
                        wake();
                    }
                }
            });
            if spawned.is_err() {
                self.working.store(false, Ordering::Release);
            }
        }
        None
    }
}

fn wave_of(path: &Path, channel: AudioChannel, cfg: &crate::engine::EngineConfig, directory: &Path) -> Option<Wave> {
    use crate::engine::waveform;
    let duration = crate::engine::probe::cached_info(path).map(|i| i.duration).filter(|d| *d > 0.0)?;
    let (stream, ch) = (channel.stream, Some(channel.channel));
    let peaks = waveform::load_cached_channel(path, stream, ch, directory).ok().or_else(|| {
        let stop = AtomicBool::new(false);
        let progress = waveform::Progress::default();
        waveform::load_or_generate_channel(path, cfg, (stream, ch), directory, false, false, &stop, &progress, &|| true)
            .map_err(|err| log::debug!("channel waveform of {}: {err:#}", path.display()))
            .ok()
    })?;
    Some((Arc::new(peaks), duration))
}

/// Envelope points a second in a fine envelope.
const FINE_PER_SECOND: usize = 200;

/// A fine envelope of `path`'s sound (one channel, or the sound it plays),
/// from the 8 kHz copy the synchronization keeps, made first if missing.
fn fine_wave_of(
    path: &Path,
    channel: Option<AudioChannel>,
    cfg: &crate::engine::EngineConfig,
    directory: &Path,
) -> Option<Wave> {
    use crate::engine::waveform;
    let (stream, ch) = match channel {
        Some(c) => (c.stream, Some(c.channel)),
        None => (
            crate::engine::probe::probe(&crate::engine::MediaSource::File(path.to_path_buf()), cfg)?.audio_stream?,
            None,
        ),
    };
    let open = || waveform::open_sync_cached_channel(path, stream, ch, directory);
    let (mut file, count) = open().ok().or_else(|| {
        let (stop, progress) = (AtomicBool::new(false), waveform::Progress::default());
        waveform::load_or_generate_channel(path, cfg, (stream, ch), directory, false, true, &stop, &progress, &|| true)
            .map_err(|err| log::debug!("fine waveform of {}: {err:#}", path.display()))
            .ok()?;
        open().ok()
    })?;
    envelope(&mut file, count)
}

/// A fine envelope from the 8 kHz copy the synchronization keeps, only if
/// it is there (nothing is made for a hover's sake).
pub(super) fn fine_wave_cached(path: &Path, stream: usize, directory: &Path) -> Option<Wave> {
    let (mut file, count) = crate::engine::waveform::open_sync_cached(path, stream, directory).ok()?;
    envelope(&mut file, count)
}

fn envelope(file: &mut std::fs::File, count: u64) -> Option<Wave> {
    use crate::engine::waveform::SYNC_RATE;
    use std::io::Read;
    let mut bytes = Vec::with_capacity(count as usize * 2);
    file.read_to_end(&mut bytes).ok()?;
    let per = SYNC_RATE / FINE_PER_SECOND;
    let peaks: Peaks = bytes
        .chunks(per * 2)
        .map(|chunk| {
            let mut range = [0i16, 0i16];
            for b in chunk.as_chunks::<2>().0 {
                let v = i16::from_le_bytes([b[0], b[1]]);
                range = [range[0].min(v), range[1].max(v)];
            }
            range
        })
        .collect();
    let duration = peaks.len() as f64 / FINE_PER_SECOND as f64;
    (!peaks.is_empty()).then(|| (Arc::new(peaks), duration))
}

/// Whether a lane `seconds_per_pixel` wide a pixel wants the fine envelope
/// of a file `duration` long: its cached points over 2 pixels apart.
pub(super) fn wants_fine(duration: f64, seconds_per_pixel: f64) -> bool {
    duration / crate::engine::waveform::BINS as f64 > 2.0 * seconds_per_pixel
}

impl PlayerView {
    /// Reads the channels of the cameras opened, once each, in the
    /// background; the rows follow when they come.
    pub(super) fn sequence_read_channels(&mut self, cx: &mut Context<Self>) {
        let cfg = self.engine_config();
        let Some(seq) = self.sequence.as_mut() else { return };
        let wake = Self::sequence_wake(seq, cx);
        let arrived: Vec<_> = seq.channels_inbox.lock().drain(..).collect();
        let changed = !arrived.is_empty();
        seq.channels.extend(arrived);
        let wanted: Vec<(usize, PathBuf)> = (0..seq.cameras.len())
            .filter(|i| seq.opened.contains(&seq.cameras[*i].name) && !seq.channels_asked.contains(i))
            .filter_map(|i| {
                let track = super::sequence_view::SequencePlayback::camera_track(&seq.cameras[i])?;
                // The longest clip: enough sound to compare its channels.
                let clips = &seq.model.tracks[track].clips;
                Some((i, clips.iter().max_by(|a, b| a.duration.total_cmp(&b.duration))?.path.clone()))
            })
            .collect();
        for (camera, path) in wanted {
            seq.channels_asked.insert(camera);
            let (inbox, cfg, wake) = (seq.channels_inbox.clone(), cfg.clone(), wake.clone());
            let _ = std::thread::Builder::new().name("channels".into()).spawn(move || {
                inbox.lock().push((camera, channels_of(&path, &cfg)));
                wake();
            });
        }
        if changed {
            seq.set_rows();
            cx.notify();
        }
    }

    /// Opens camera `camera`'s track into its channels, or closes it.
    pub(super) fn sequence_toggle_channels(&mut self, camera: usize, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let name = seq.cameras[camera].name.clone();
        match seq.opened.iter().position(|n| *n == name) {
            Some(at) => drop(seq.opened.remove(at)),
            None => seq.opened.push(name),
        }
        if seq.opened.is_empty() {
            self.settings.sequence_opened_tracks.remove(&seq.key);
        } else {
            self.settings.sequence_opened_tracks.insert(seq.key.clone(), seq.opened.clone());
        }
        self.settings.save();
        seq.channel_waves.stopped = false;
        seq.set_rows();
        self.sequence_read_channels(cx);
        cx.notify();
    }

    /// Marks `channel` of camera `camera` "Microphone channel", or unmarks it.
    pub(super) fn sequence_toggle_microphone(&mut self, camera: usize, channel: AudioChannel, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let name = seq.cameras[camera].name.clone();
        match seq.microphones.iter().position(|(n, c)| *n == name && *c == channel) {
            Some(at) => drop(seq.microphones.remove(at)),
            None => seq.microphones.push((name, channel)),
        }
        if seq.microphones.is_empty() {
            self.settings.sequence_microphones.remove(&seq.key);
        } else {
            self.settings.sequence_microphones.insert(seq.key.clone(), seq.microphones.clone());
        }
        self.settings.save();
        cx.notify();
    }

    /// Keeps the channels' envelopes being made as a background task (the
    /// control bar's ring): begun when some wait, its progress, ended when
    /// none do or the sequence closes. From the tick.
    pub(super) fn channel_waves_task(&mut self) {
        use super::background_tasks::{TaskInfo, TaskKind, TaskState};
        let directory = self.settings.thumbnail_cache_dir();
        let Some(seq) = self.sequence.as_mut() else { return };
        let (waiting, made) = seq.channel_waves.pending();
        match seq.channel_waves.task {
            None if waiting > 0 => {
                let id = self.background_tasks.insert(TaskInfo {
                    kind: TaskKind::Sequence,
                    path: seq.source.clone().unwrap_or_else(|| PathBuf::from(&seq.key)),
                    stream: None,
                    cache_directory: directory,
                    description: format!("Waveforms · {waiting} left"),
                });
                self.background_tasks.transition(id, TaskState::Running, None);
                seq.channel_waves.task = Some((id, made));
            }
            Some((id, _)) if waiting == 0 => {
                self.background_tasks.transition(id, TaskState::Completed, None);
                seq.channel_waves.task = None;
            }
            Some((id, began)) => {
                let done = made - began;
                self.background_tasks.set_description(id, format!("Waveforms · {waiting} left"));
                self.background_tasks.progress(id, (done * 100 / (done + waiting)).min(99) as u8);
            }
            None => {}
        }
    }

    /// The sequence closes: its channels' envelopes are no longer made.
    pub(super) fn end_channel_waves(&mut self) {
        use super::background_tasks::TaskState;
        let Some(seq) = self.sequence.as_mut() else { return };
        seq.channel_waves.stop();
        if let Some((id, _)) = seq.channel_waves.task.take() {
            self.background_tasks.transition(id, TaskState::Cancelled, None);
        }
    }

    /// Stops making the channels' envelopes, if `id` is theirs.
    pub(super) fn cancel_channel_waves(&mut self, id: super::background_tasks::TaskId) -> bool {
        use super::background_tasks::TaskState;
        let Some(seq) = self.sequence.as_mut() else { return false };
        if seq.channel_waves.task.map(|(task, _)| task) != Some(id) {
            return false;
        }
        seq.channel_waves.stop();
        seq.channel_waves.stopped_at = Some(seq.view);
        seq.channel_waves.task = None;
        self.background_tasks.transition(id, TaskState::Cancelled, None);
        true
    }

    /// The envelopes of the channel rows' clips in `a`..`b`.
    pub(super) fn sequence_channel_waves(
        &mut self,
        (a, b): (f64, f64),
        seconds_per_pixel: f64,
        cx: &mut Context<Self>,
    ) -> HashMap<(PathBuf, AudioChannel), Wave> {
        let mut waves = HashMap::new();
        let (cfg, directory) = (self.engine_config(), self.settings.thumbnail_cache_dir());
        let now = self.sequence_position();
        let Some(seq) = self.sequence.as_mut() else { return waves };
        let wake = Self::sequence_wake(seq, cx);
        // Cancelled: on again once the view moves.
        if seq.channel_waves.stopped_at.is_some_and(|view| view != seq.view) {
            seq.channel_waves.stopped = false;
            seq.channel_waves.stopped_at = None;
        }
        // The clips at the playhead: theirs first.
        let playing: Vec<PathBuf> = now
            .map(|t| {
                (0..seq.cameras.len())
                    .filter_map(|i| SequencePlayback::camera_track(&seq.cameras[i]))
                    .filter_map(|track| {
                        let clip = seq.model.clip_at(track, t)?;
                        Some(seq.model.tracks[track].clips[clip].path.clone())
                    })
                    .collect()
            })
            .unwrap_or_default();
        seq.channel_waves.set_playing(playing.clone());
        let wanted: Vec<(PathBuf, AudioChannel)> = seq
            .rows
            .iter()
            .zip(&seq.row_channels)
            .filter_map(|(&camera, channel)| Some((camera, channel.as_ref()?.channel)))
            .filter_map(|(camera, channel)| {
                Some((super::sequence_view::SequencePlayback::camera_track(&seq.cameras[camera])?, channel))
            })
            .flat_map(|(track, channel)| {
                seq.model.tracks[track]
                    .clips
                    .iter()
                    .filter(|c| (c.start <= b && c.end() >= a) || playing.contains(&c.path))
                    .map(move |c| (c.path.clone(), channel))
            })
            .collect();
        for (path, channel) in wanted {
            let coarse = seq.channel_waves.get((&path, Some(channel), false), (&cfg, &directory), Some(wake.clone()));
            // Zoomed in: the fine one, once made.
            let fine =
                coarse.as_ref().filter(|(_, duration)| wants_fine(*duration, seconds_per_pixel)).and_then(|_| {
                    seq.channel_waves.get((&path, Some(channel), true), (&cfg, &directory), Some(wake.clone()))
                });
            if let Some(wave) = fine.or(coarse) {
                waves.insert((path, channel), wave);
            }
        }
        waves
    }

    /// A channel row's name: its speaker (heard alone), its label, and
    /// "MIC" when it is a microphone channel; right-click for the rest.
    pub(super) fn sequence_channel_name(
        &self,
        seq: &SequencePlayback,
        (row, camera): (usize, usize),
        channel: &ChannelRow,
        (lane, t): (f32, Theme),
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let c = channel.channel;
        let hearing = seq.heard() == Some(camera) && seq.listen == Some(c);
        let microphone = seq.is_microphone(camera, c);
        let name = seq.cameras[camera].name.clone();
        let label = channel.label.clone();
        let speaker = div()
            .id(("seq-channel-audio", row))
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
            .tooltip(tooltip(format!("Hear {label} of {name} alone"), t))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus);
                cx.stop_propagation();
                this.sequence_listen(AudioSource::Camera(camera), Some(c), cx)
            }));
        div()
            .id(("seq-channel", row))
            .h(px(lane))
            .flex()
            .items_center()
            .gap_1()
            .pl(px(18.))
            .pr_2()
            .text_size(px(10.))
            .text_color(if hearing { t.text } else { t.text_dim })
            .bg(t.surface.opacity(0.5))
            .hover(|s| s.bg(t.hover))
            .child(speaker)
            .child(div().flex_none().child(label.clone()))
            .when(microphone, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(3.))
                        .rounded(px(3.))
                        .bg(t.accent_soft)
                        .text_color(t.text)
                        .text_size(px(8.))
                        .child("MIC"),
                )
            })
            .tooltip(tooltip(
                if microphone {
                    format!("{label} of {name}: the stage's microphones (right-click for more)")
                } else {
                    format!("{label} of {name} (right-click for more)")
                },
                t,
            ))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    use super::menu::MenuItem as M;
                    cx.stop_propagation();
                    let label = label.clone();
                    let items = vec![
                        M::action("Hear it alone", move |this, _, cx| {
                            this.sequence_listen(AudioSource::Camera(camera), Some(c), cx)
                        }),
                        M::action("Microphone channel", move |this, _, cx| {
                            this.sequence_toggle_microphone(camera, c, cx)
                        })
                        .checked(microphone),
                        M::Separator,
                        M::action("Make applause track", move |this, window, cx| {
                            this.make_applause_track_from(camera, Some((c, label.clone())), window, cx)
                        }),
                    ];
                    this.open_menu(items, ev.position, None, cx);
                }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fine_envelope_has_two_hundred_points_a_second() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-fine-wave-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let result = (|| -> anyhow::Result<()> {
            // 8 kHz mono, 3 s: silent, then loud from 1.5 s on.
            let (rate, frames) = (8000u32, 24_000u32);
            let mut bytes = b"RIFF".to_vec();
            bytes.extend((36 + frames * 2).to_le_bytes());
            bytes.extend(b"WAVEfmt ");
            bytes.extend(16u32.to_le_bytes());
            bytes.extend(1u16.to_le_bytes());
            bytes.extend(1u16.to_le_bytes());
            bytes.extend(rate.to_le_bytes());
            bytes.extend((rate * 2).to_le_bytes());
            bytes.extend(2u16.to_le_bytes());
            bytes.extend(16u16.to_le_bytes());
            bytes.extend(b"data");
            bytes.extend((frames * 2).to_le_bytes());
            for i in 0..frames {
                let v: i16 = if i < 12_000 {
                    0
                } else if i % 2 == 0 {
                    20_000
                } else {
                    -20_000
                };
                bytes.extend(v.to_le_bytes());
            }
            let media = root.join("mono.wav");
            std::fs::write(&media, bytes)?;
            let channel = Some(AudioChannel { stream: 0, channel: 0 });
            let (peaks, duration) = fine_wave_of(&media, channel, &crate::engine::EngineConfig::default(), &root)
                .ok_or_else(|| anyhow::anyhow!("no fine envelope"))?;
            assert_eq!(peaks.len(), 600);
            assert!((duration - 3.0).abs() < 0.01);
            assert!(peaks[..280].iter().all(|[lo, hi]| *lo == 0 && *hi == 0));
            assert!(peaks[320..].iter().all(|[_, hi]| *hi > 10_000));
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        result
    }
}
