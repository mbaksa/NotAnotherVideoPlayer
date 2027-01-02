//! Surveillance cameras' folders: a linked folder (its subfolders flattened,
//! as cameras file their recordings by date) whose recordings NAVP keeps as
//! one sequence laid out by the times in their names, the playlist's first
//! item. As the cameras upload new recordings (or finish writing one), the
//! sequence is made again in the background and an open one takes the new
//! recordings in place; with its time frame at the latest, it follows them.

use super::player::PlayerView;
use crate::engine::MediaSource;
use crate::playlist::collections::PlaylistId;
use gpui::Context;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The sequences being kept: by sequence file, what they were made from
/// (a hash of the recordings' paths, sizes and times) and whether one is
/// being made.
#[derive(Default)]
pub(super) struct CameraFolders {
    made: HashMap<PathBuf, u64>,
    busy: Option<PathBuf>,
    /// The open sequence's folder read while its playlist isn't the one
    /// playing: when last, and whether a read is under way.
    watched: Option<std::time::Instant>,
    reading: bool,
}

/// Whether a folder holds a surveillance camera's recordings: of the
/// first videos found (subfolders three deep, by date as cameras write
/// them), at least three and most are named as a camera names them.
fn looks_like_cameras(folder: &Path) -> bool {
    let (mut videos, mut cameras) = (0usize, 0usize);
    let mut dirs = vec![(folder.to_path_buf(), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if depth < 3 {
                    dirs.push((path, depth + 1));
                }
                continue;
            }
            let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            if !crate::playlist::VIDEO_EXTS.contains(&ext.as_str()) {
                continue;
            }
            videos += 1;
            cameras += usize::from(crate::engine::audio_alignment::is_low_stream(&path).is_some());
            if videos >= 200 {
                return cameras >= 3 && cameras * 2 > videos;
            }
        }
    }
    cameras >= 3 && cameras * 2 > videos
}

/// How often the open sequence's folder is read when its playlist isn't
/// the one playing (the playing one is read by the linked folder's own
/// watch): a local disk, a network share.
const LOCAL_EVERY: std::time::Duration = std::time::Duration::from_secs(5);
const NETWORK_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// The user's choice of how often cameras' folders are read (none:
/// `LOCAL_EVERY`, or `NETWORK_EVERY` on a share).
pub(super) fn chosen_refresh(settings: &crate::settings::Settings) -> Option<std::time::Duration> {
    (settings.camera_folder_refresh_secs > 0)
        .then(|| std::time::Duration::from_secs(u64::from(settings.camera_folder_refresh_secs)))
}

/// Every cameras' folder of the collection open (for the rolling cache).
static ROOTS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

pub(super) fn camera_roots() -> Vec<PathBuf> {
    ROOTS.lock().map(|r| r.clone()).unwrap_or_default()
}

/// The sequence file of a cameras' folder, in NAVP's store.
fn sequence_file(folder: &Path) -> PathBuf {
    let name = folder.file_name().map_or_else(|| "Cameras".into(), |n| n.to_string_lossy().into_owned());
    let dir = crate::navp_files::in_store(folder, crate::navp_files::Kind::Sequences);
    dir.join(format!("{} cameras.otio", crate::navp_files::safe_file_name(&name)))
}

/// How long a recording must be left unchanged before it goes into the
/// sequence.
const SETTLED: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether `path` holds something and hasn't changed for `SETTLED`.
fn settled(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    // A time ahead of this clock (a NAS's own) can't be judged: taken.
    meta.len() > 0 && meta.modified().is_ok_and(|at| at.elapsed().map_or(true, |age| age >= SETTLED))
}

/// What the recordings are, as far as making the sequence goes.
fn stamp(files: &[PathBuf]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for path in files {
        path.hash(&mut h);
        if let Ok(meta) = std::fs::metadata(path) {
            meta.len().hash(&mut h);
            meta.modified().ok().hash(&mut h);
        }
    }
    h.finish()
}

/// The markers the user put on the sequence before it was made again
/// (those the cameras' detections don't make again) go into the new one.
fn keep_user_markers(old: &Path, new: &Path) -> anyhow::Result<()> {
    let Ok(before) = crate::sequence::Sequence::load(old) else { return Ok(()) };
    let after = crate::sequence::Sequence::load(new)?;
    let mine: Vec<_> = before.markers.iter().filter(|m| !after.markers.contains(m)).cloned().collect();
    if mine.is_empty() {
        return Ok(());
    }
    let mut markers = after.markers.clone();
    markers.extend(mine);
    crate::sequence::write_markers(new, &markers, after.fps)
}

impl PlayerView {
    /// Turns a linked folder into a surveillance cameras' folder (its
    /// subfolders flattened) or back into a plain linked folder.
    pub(super) fn set_camera_folder(&mut self, id: PlaylistId, on: bool, cx: &mut Context<Self>) {
        let result = self.playlist_library.set_playlist_place(id, |p| {
            if let Some(live) = &mut p.live {
                live.cameras = on;
                if on {
                    live.flatten = true;
                    live.subfolders = false;
                }
            }
        });
        if let Err(err) = result {
            self.osd(format!("Could not update the playlist - {err}"), cx);
        }
        if !on {
            // Its sequence stays in the playlist as an item like any other.
            self.camera_folders.made.clear();
        }
        self.live_watch = Default::default();
        cx.notify();
    }

    /// After a cameras' folder was read: makes its sequence again when its
    /// recordings changed, and keeps it the playlist's first item.
    pub(super) fn keep_camera_sequence(&mut self, id: PlaylistId, folder: PathBuf, cx: &mut Context<Self>) {
        let files: Vec<PathBuf> = self
            .playlist
            .items
            .iter()
            .filter_map(|item| match &item.source {
                MediaSource::File(p) if p.starts_with(&folder) => Some(p.clone()),
                _ => None,
            })
            .collect();
        self.keep_camera_sequence_of(id, folder, files, cx);
    }

    /// While a cameras' folder's sequence is open and its playlist isn't
    /// the one playing (opened from elsewhere, another playlist chosen
    /// since): its folder is read now and then all the same, so the open
    /// sequence takes in new recordings whatever plays (from `tick`).
    /// The pictures the open sequence shows now (at the playhead, in the
    /// timeline's view) go before the rest of the queue: a cameras'
    /// folder's new recordings queue all their pictures at once.
    pub(super) fn sequence_thumbnails_first(&mut self) {
        let Some(at) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_ref() else { return };
        let wanted = seq.looked_at(at);
        self.playlist_previews.put_first(&wanted);
    }

    /// A new linked folder that looks like a surveillance camera's
    /// recordings (read in the background): the user is asked whether to
    /// make them one sequence by time.
    pub(super) fn offer_camera_folder(
        &mut self,
        id: PlaylistId,
        folder: PathBuf,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_executor().spawn(async move { looks_like_cameras(&folder) });
        cx.spawn_in(window, async move |this, cx| {
            if !task.await {
                return;
            }
            let _ = this.update_in(cx, |v, window, cx| {
                let still =
                    v.playlist_library.playlist_place(id).and_then(|p| p.live.as_ref()).is_some_and(|l| !l.cameras);
                if still && v.dialog.is_none() {
                    v.show_dialog(super::dialogs::Dialog::SurveillanceFolder(id), window, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn camera_sequence_tick(&mut self, cx: &mut Context<Self>) {
        // Also for what was queued before the view moved.
        self.sequence_thumbnails_first();
        let mut roots: Vec<PathBuf> = self
            .playlist_library
            .playlist_places()
            .filter_map(|(_, place)| place.live.as_ref().filter(|l| l.cameras).map(|l| l.path.clone()))
            .collect();
        roots.sort();
        roots.dedup();
        if let Ok(mut kept) = ROOTS.lock()
            && *kept != roots
        {
            *kept = roots;
        }
        let Some(open) = self.sequence.as_ref().and_then(|s| s.source.clone()) else { return };
        if !self.is_camera_folder_sequence(&open) || self.camera_folders.reading {
            return;
        }
        let active = self.playlist_library.active_playlist_id();
        let Some((id, folder)) = self.playlist_library.playlist_places().find_map(|(id, place)| {
            let live = place.live.as_ref().filter(|l| l.cameras)?;
            (sequence_file(&live.path) == open).then(|| (id, live.path.clone()))
        }) else {
            return;
        };
        // The playing playlist's folder is read by its own watch.
        if active == Some(id) {
            self.camera_folders.watched = None;
            return;
        }
        let every = chosen_refresh(&self.settings)
            .unwrap_or_else(|| if crate::playlist::live::is_network(&folder) { NETWORK_EVERY } else { LOCAL_EVERY });
        if self.camera_folders.watched.is_some_and(|at| at.elapsed() < every) {
            return;
        }
        self.camera_folders.watched = Some(std::time::Instant::now());
        self.camera_folders.reading = true;
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let path = folder.clone();
            let read = executor.spawn(async move { super::live_playlists::read_live(&path, false, true) }).await;
            let _ = this.update(cx, |v, cx| {
                v.camera_folders.reading = false;
                // An unreadable folder (unplugged drive) changes nothing.
                if let Some(read) = read {
                    v.keep_camera_sequence_of(id, folder, read.top.files, cx);
                }
            });
        })
        .detach();
    }

    /// Reads the cameras' folder now: the open sequence's, else the
    /// playing playlist's (a linked folder of any kind).
    pub(super) fn refresh_camera_folder_now(&mut self, cx: &mut Context<Self>) {
        let open = self.sequence.as_ref().and_then(|s| s.source.clone());
        let active = self.playlist_library.active_playlist_id();
        let of_open = open.filter(|p| self.is_camera_folder_sequence(p)).and_then(|open| {
            self.playlist_library.playlist_places().find_map(|(id, place)| {
                let live = place.live.as_ref().filter(|l| l.cameras)?;
                (sequence_file(&live.path) == open).then_some(id)
            })
        });
        match of_open {
            Some(id) if active != Some(id) => {
                self.camera_folders.watched = None;
                self.osd("Reading the cameras' folder", cx);
            }
            _ => self.refresh_linked_folder(cx),
        }
    }

    fn keep_camera_sequence_of(
        &mut self,
        id: PlaylistId,
        folder: PathBuf,
        files: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let output = sequence_file(&folder);
        if self.camera_folders.busy.is_some() {
            return;
        }
        if files.len() < 2 {
            return;
        }
        let known = self.camera_folders.made.get(&output).copied();
        self.camera_folders.busy = Some(output.clone());
        let config = self.settings.engine_config();
        let mut options = self.settings.sync_export_options();
        options.report = false;
        let (send, receive) = futures::channel::oneshot::channel();
        let destination = output.clone();
        let _ = std::thread::Builder::new().name("camera-folder".into()).spawn(move || {
            super::background_priority::lower();
            // A recording still being written (uploaded, copied) joins once
            // it has stood still for a while: a later read makes it again.
            let files: Vec<PathBuf> = files.into_iter().filter(|path| settled(path)).collect();
            let stamp = stamp(&files);
            let result = if files.len() < 2 || known == Some(stamp) && destination.exists() {
                Ok(None)
            } else {
                // Written beside and moved over it, so an open sequence
                // never reads a half-written file.
                let dir = destination.parent().unwrap_or(Path::new(".")).to_path_buf();
                let part = dir.join(".making").join(destination.file_name().unwrap_or_default());
                let _ = std::fs::create_dir_all(part.parent().unwrap_or(&dir));
                crate::engine::audio_alignment::sequence_from_names_to_otio(files, &config, &part, &options).and_then(
                    |report| {
                        keep_user_markers(&destination, &part)?;
                        std::fs::rename(&part, &destination)?;
                        Ok(Some(report.matched))
                    },
                )
            };
            let _ = send.send((stamp, result));
        });
        cx.spawn(async move |this, cx| {
            let received = receive.await;
            let _ = this.update(cx, |v, cx| {
                // Whatever became of it (the thread may have died): the
                // next read tries again.
                v.camera_folders.busy = None;
                let Ok((stamp, result)) = received else {
                    log::warn!("cameras' folder {}: making its sequence stopped", folder.display());
                    return;
                };
                match result {
                    Ok(made) => {
                        v.camera_folders.made.insert(output.clone(), stamp);
                        v.put_camera_sequence_first(id, &output, cx);
                        if let Some(placed) = made {
                            log::info!("cameras' folder {}: {placed} recordings in its sequence", folder.display());
                            v.sequence_reload_in_place(&output, cx);
                        }
                    }
                    Err(err) => log::warn!("cameras' folder {}: {err:#}", folder.display()),
                }
            });
        })
        .detach();
    }

    /// The folder's sequence as the playlist's first item (while the
    /// playlist plays).
    fn put_camera_sequence_first(&mut self, id: PlaylistId, output: &Path, cx: &mut Context<Self>) {
        if self.playlist_library.active_playlist_id() != Some(id) || !output.exists() {
            return;
        }
        let source = MediaSource::File(output.to_path_buf());
        if self.playlist.items.first().is_some_and(|item| item.source == source) {
            return;
        }
        let mut out: Vec<MediaSource> = self.playlist.items.iter().map(|item| item.source.clone()).collect();
        out.retain(|s| s != &source);
        out.insert(0, source);
        self.set_playlist_sources(&out, cx);
        cx.notify();
    }

    /// Whether `path` is a cameras' folder's sequence (its time frame is
    /// two days unless the user chose otherwise).
    pub(super) fn is_camera_folder_sequence(&self, path: &Path) -> bool {
        self.camera_folders.made.contains_key(path)
            || path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(" cameras.otio"))
                && crate::navp_files::in_the_store(path)
    }
}
