//! The audience track: applause found in the chosen camera's sound
//! (`engine::applause`) put on a track of its own in the sequence's file
//! (`sequence::add_applause_track`), faded in and out, for mixing under the
//! desk's sound in an editor. Runs in the background, shown in the progress
//! ring.

use super::background_tasks::{TaskInfo, TaskKind, TaskState};
use super::player::PlayerView;
use super::sequence_view::SequencePlayback;
use crate::engine::applause::{Options, Source};
use crate::sequence::{AudioChannel, Camera};
use gpui::{Context, Window};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

impl PlayerView {
    /// Takes the applause track `name` out of the sequence's file, and
    /// opens it again where it was.
    pub(super) fn remove_applause_track(&mut self, name: &str, _: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.sequence.as_ref().and_then(|s| s.source.clone()) else { return };
        let position = self.sequence_position();
        if let Err(err) = crate::sequence::remove_applause_track(&path, name) {
            return self.osd(format!("⚠ The applause track stays · {err:#}"), cx);
        }
        let paused = self.sequence_paused();
        if self.open_sequence(&path, paused, cx)
            && let Some(t) = position
        {
            self.sequence_seek_exact(t, cx);
        }
        self.osd(format!("Removed “{name}”"), cx);
        cx.notify();
    }

    pub(super) fn make_applause_track(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.sequence.as_ref().map(|s| s.active) else { return };
        self.make_applause_track_from(active, None, window, cx);
    }

    /// The applause in camera `index`'s sound, or in one channel of it
    /// (`channel`, with its label), as a track of its own.
    pub(super) fn make_applause_track_from(
        &mut self,
        index: usize,
        channel: Option<(AudioChannel, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(seq) = self.sequence.as_ref() else { return };
        let Some(source) = seq.source.clone() else {
            return self.osd("Only sequences from a timeline file (.otio) get an applause track", cx);
        };
        let model = seq.model.clone();
        let Some(camera) = seq.cameras.get(index).cloned() else { return };
        let track = match channel {
            Some(_) => SequencePlayback::camera_track(&camera),
            None => camera.audio,
        };
        let Some(track) = track else {
            return self.osd(format!("“{}” has no sound of its own", camera.name), cx);
        };
        let sources = |track: usize, channel: Option<AudioChannel>| -> Vec<Source> {
            model.tracks[track]
                .clips
                .iter()
                .map(|c| Source {
                    path: c.path.clone(),
                    start: c.start,
                    duration: c.duration,
                    source_start: c.source_start,
                    channel,
                })
                .collect()
        };
        let room = sources(track, channel.as_ref().map(|c| c.0));
        let here = |c: &Camera| camera.location.is_none() || c.location == camera.location;
        // The clean sound to tell the applause from: the channels marked
        // "Microphone channel", the camera's own if it has one (the same
        // clock, no sync to trust), else those where it stood.
        let microphones: Vec<(usize, AudioChannel)> = seq
            .microphones
            .iter()
            .filter_map(|(name, c)| Some((seq.cameras.iter().position(|cam| cam.name == *name)?, *c)))
            .filter(|(i, c)| !(*i == index && Some(*c) == channel.as_ref().map(|c| c.0)))
            .filter(|(i, _)| here(&seq.cameras[*i]))
            .collect();
        let own: Vec<_> = microphones.iter().filter(|(i, _)| *i == index).copied().collect();
        let microphones = if own.is_empty() { microphones } else { own };
        let mut desk: Vec<Source> = microphones
            .iter()
            .filter_map(|&(i, c)| Some((SequencePlayback::camera_track(&seq.cameras[i])?, c)))
            .flat_map(|(track, c)| sources(track, Some(c)))
            .collect();
        // Else the desk: the recorders without pictures, not an applause
        // track made before; with locations, those where the camera stood
        // (another hall's desk explains none of its sound).
        if desk.is_empty() {
            desk = seq
                .cameras
                .iter()
                .enumerate()
                .filter(|(i, c)| *i != index && c.video.is_none() && !c.name.starts_with("Applause · "))
                .filter(|(_, c)| here(c))
                .filter_map(|(_, c)| c.audio)
                .flat_map(|track| sources(track, None))
                .collect();
        }
        // None there: by the camera's sound alone, as without a desk.
        let alone = desk.is_empty();
        let name = camera.name.clone();
        let position = self.sequence_position();
        let (cfg, directory) = (self.engine_config(), self.settings.thumbnail_cache_dir());
        let options = Options { min_length: self.settings.applause_min, ..Options::default() };
        let fade = self.settings.applause_fade;
        let id = self.background_tasks.insert(TaskInfo {
            kind: TaskKind::Applause,
            path: source.clone(),
            stream: None,
            cache_directory: directory.clone(),
            description: name.clone(),
        });
        self.background_tasks.transition(id, TaskState::Running, None);
        self.osd(
            if alone {
                format!(
                    "Finding applause in “{name}” by its own sound (no microphone channel or desk recording there)…"
                )
            } else {
                format!("Finding applause in “{name}”…")
            },
            cx,
        );
        let progress = Arc::new(AtomicU8::new(0));
        let (send, receive) = futures::channel::oneshot::channel();
        let shared = progress.clone();
        let spawned = std::thread::Builder::new().name("applause".into()).spawn(move || {
            super::background_priority::lower();
            let stop = AtomicBool::new(false);
            let result = crate::engine::applause::find(&room, &desk, options, &cfg, &directory, &stop, &shared)
                .and_then(|spans| {
                    let path = crate::sequence::add_applause_track(
                        &source,
                        track,
                        &name,
                        channel.as_ref().map(|(c, label)| (*c, label.as_str())),
                        &spans,
                        fade,
                    )?;
                    Ok((path, spans.len()))
                });
            let _ = send.send(result);
        });
        if let Err(err) = spawned {
            self.background_tasks.transition(id, TaskState::Failed, Some(err.to_string()));
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let mut receive = receive;
            let result = loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let pct = progress.load(Ordering::Relaxed);
                let _ = this.update(cx, |v, cx| {
                    if v.background_tasks.progress(id, pct) {
                        cx.notify();
                    }
                });
                if let Ok(Some(result)) = receive.try_recv() {
                    break result;
                }
            };
            let _ = this.update_in(cx, |v, window, cx| {
                match result {
                    Ok((path, count)) => {
                        v.background_tasks.transition(id, TaskState::Completed, None);
                        // Show the new track: the file again, where we were.
                        let reopen = v.sequence.as_ref().and_then(|s| s.source.clone());
                        if reopen.as_ref() == Some(&path) {
                            let paused = v.sequence_paused();
                            if v.open_sequence(&path, paused, cx)
                                && let Some(t) = position
                            {
                                v.sequence_seek_exact(t, cx);
                            }
                            v.osd(format!("Applause track: {count} applause"), cx);
                        } else {
                            let at = v.playlist.current.map_or(v.playlist.items.len(), |i| i + 1);
                            v.enqueue_at(at, vec![crate::engine::MediaSource::File(path.clone())], window, cx);
                            let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                            v.osd(
                                format!("Applause track: {count} applause · in NAVP's copy “{file}”, in the playlist"),
                                cx,
                            );
                        }
                    }
                    Err(err) => {
                        v.background_tasks.transition(id, TaskState::Failed, Some(format!("{err:#}")));
                        v.osd(format!("⚠ No applause track · {err:#}"), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
