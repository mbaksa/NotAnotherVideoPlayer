//! Subclips of In–Out (`crate::subclips`): Alt+B makes one and asks for its
//! title, Alt+Shift+B makes it at once. It goes into the playlist after the
//! item playing. A file's subclip plays as the file from In to Out
//! (`play_subclip`); a sequence's is a sequence.

use super::dialogs::Dialog;
use super::player::PlayerView;
use crate::engine::{MediaSource, TrackKind};
use gpui::{Context, Window};
use std::path::PathBuf;

impl PlayerView {
    /// Alt+B (`ask`: asks for its title) / Alt+Shift+B.
    pub(super) fn create_subclip(&mut self, ask: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(start), Some(end)) = self.in_out else {
            return self.osd("Set In (I) and Out (O) first", cx);
        };
        if end <= start {
            return self.osd("Out must be after In", cx);
        }
        // A sequence from a timeline file: that file cut to the range.
        if let Some(seq) = self.sequence.as_ref()
            && let Some(source) = seq.source.clone()
        {
            let markers = seq.model.markers.clone();
            let fps = seq.model.fps;
            let result = crate::subclips::write_sequence(&source, (start, end), None, &markers, fps);
            return self.subclip_made(result, ask, window, cx);
        }
        // A file (or a surveillance camera's file shown as a sequence: the
        // timeline is the file's own time).
        let file = match self.sequence.as_ref() {
            Some(seq) => PathBuf::from(&seq.key),
            None => match self.marked_file() {
                Some(file) => file,
                None => return self.osd("Subclips are made of files and sequences", cx),
            },
        };
        let markers = match self.sequence.as_ref() {
            Some(seq) => seq.model.markers.clone(),
            None => self.marker_store.get(&file).to_vec(),
        };
        let cfg = self.engine_config();
        self.osd("Making the subclip…", cx);
        let probe = file.clone();
        let task = cx.background_executor().spawn(async move {
            let (_, media, timecode) = crate::engine::probe::sequence_media(&probe, &cfg)
                .ok_or_else(|| anyhow::anyhow!("The file could not be read"))?;
            let fps = media
                .tracks_of(TrackKind::Video)
                .find(|t| !t.is_cover_art)
                .map(|t| t.fps)
                .filter(|f| f.is_finite() && *f > 1.0);
            let info = crate::subclips::FileInfo {
                fps: fps.unwrap_or(25.0),
                timecode: timecode
                    .as_deref()
                    .zip(fps)
                    .and_then(|(tc, rate)| crate::engine::audio_alignment::timecode_frames(tc, rate))
                    .unwrap_or(0),
                duration: media.duration,
                video: media.has_video(),
                audio: media.tracks_of(TrackKind::Audio).next().is_some(),
            };
            crate::subclips::write_file(&probe, (start, end), None, &info, &markers)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| this.subclip_made(result, ask, window, cx));
        })
        .detach();
    }

    fn subclip_made(
        &mut self,
        result: anyhow::Result<PathBuf>,
        ask: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = match result {
            Ok(path) => path,
            Err(err) => return self.osd(format!("⚠ Could not make the subclip · {err:#}"), cx),
        };
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let at = self.playlist.current.map_or(self.playlist.items.len(), |i| i + 1);
        self.enqueue_at(at, vec![MediaSource::File(path.clone())], window, cx);
        let place = if crate::navp_files::in_the_library(&path) { " · saved in the NAVP library" } else { "" };
        self.osd(format!("Subclip “{name}” · in the playlist after this item{place}"), cx);
        self.last_subclip = Some(path);
        if ask {
            self.show_dialog(Dialog::SubclipTitle, window, cx);
        }
    }

    /// The title typed for the subclip just made: into its file (NAVP's own).
    pub(super) fn retitle_subclip(&mut self, title: String, cx: &mut Context<Self>) {
        let Some(path) = self.last_subclip.clone() else { return };
        let title = title.trim().to_owned();
        if title.is_empty() {
            return;
        }
        let result = (|| -> anyhow::Result<()> {
            let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
            anyhow::ensure!(json["metadata"]["navp"]["subclip"].is_object(), "Not a subclip NAVP made");
            json["name"] = serde_json::json!(title);
            json["metadata"]["navp"]["subclip"]["title"] = serde_json::json!(title);
            crate::playlist::collections::storage::write_atomic(&path, &serde_json::to_vec_pretty(&json)?)?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                // The playlist shows the title.
                if let Some(item) =
                    self.playlist.items.iter_mut().find(|it| it.source == MediaSource::File(path.clone()))
                {
                    item.title = Some(title);
                }
                cx.notify();
            }
            Err(err) => self.osd(format!("⚠ Could not name the subclip · {err:#}"), cx),
        }
    }
}
