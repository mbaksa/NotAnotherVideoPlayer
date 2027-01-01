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
}

/// The sequence file of a cameras' folder, in NAVP's store.
fn sequence_file(folder: &Path) -> PathBuf {
    let name = folder.file_name().map_or_else(|| "Cameras".into(), |n| n.to_string_lossy().into_owned());
    let dir = crate::navp_files::in_store(folder, crate::navp_files::Kind::Sequences);
    dir.join(format!("{} cameras.otio", crate::navp_files::safe_file_name(&name)))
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
        let output = sequence_file(&folder);
        if self.camera_folders.busy.is_some() {
            return;
        }
        let files: Vec<PathBuf> = self
            .playlist
            .items
            .iter()
            .filter_map(|item| match &item.source {
                MediaSource::File(p) if p.starts_with(&folder) => Some(p.clone()),
                _ => None,
            })
            .collect();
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
            let stamp = stamp(&files);
            let result = if known == Some(stamp) && destination.exists() {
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
            let Ok((stamp, result)) = receive.await else { return };
            let _ = this.update(cx, |v, cx| {
                v.camera_folders.busy = None;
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
