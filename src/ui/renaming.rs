//! Renaming NAVP's own timeline files (sequences, multicams, subclips in
//! its store) from the playlist: the file, its report beside it, the
//! timeline's name inside, the playlist's items and the resume position
//! follow. Another timeline that refers to the file (a subclip of a
//! sequence) isn't changed, nor are other playlists: as with renaming a
//! video file, they no longer find it.

use super::dialogs::Dialog;
use super::player::PlayerView;
use crate::engine::MediaSource;
use gpui::{Context, Window};
use std::path::{Path, PathBuf};

impl PlayerView {
    /// The file of playlist item `id`, when it is one NAVP may rename.
    pub(super) fn renamable_file(&self, id: u64) -> Option<PathBuf> {
        let item = self.playlist.items.iter().find(|item| item.id == id)?;
        let MediaSource::File(path) = &item.source else { return None };
        let otio = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("otio"));
        (otio && crate::navp_files::in_the_store(path)).then(|| path.clone())
    }

    pub(super) fn ask_file_rename(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.renamable_file(id).is_some() {
            self.show_dialog(Dialog::RenameFile(id), window, cx);
        }
    }

    /// Renames item `id`'s file to `name` (.otio added).
    pub(super) fn rename_file(&mut self, id: u64, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.renamable_file(id) else { return self.close_dialog(window, cx) };
        let name = name.trim();
        if name.is_empty() {
            return self.osd("Type a name", cx);
        }
        let stem = crate::navp_files::safe_file_name(name);
        let new = old.with_file_name(format!("{stem}.otio"));
        if new == old {
            return self.close_dialog(window, cx);
        }
        if self.sequence.as_ref().is_some_and(|seq| seq.source.as_deref() == Some(old.as_path())) {
            return self.osd("Close the sequence first (Stop), then rename it", cx);
        }
        if self.reject_pending_history_edit(cx) {
            return;
        }
        // A name differing only in case is the same file on some systems.
        let taken = new.exists() && !new.to_string_lossy().eq_ignore_ascii_case(&old.to_string_lossy());
        if taken {
            return self.osd(format!("“{stem}.otio” is there already"), cx);
        }
        if let Err(err) = rename(&old, &new, name) {
            return self.osd(format!("⚠ Could not rename · {err:#}"), cx);
        }
        let (from, to) = (MediaSource::File(old.clone()), MediaSource::File(new.clone()));
        self.resume.rename(&from.key(), &to.key());
        for item in self.playlist.items.iter_mut().filter(|item| item.source == from) {
            item.source = to.clone();
        }
        self.save_playlist_session(true, false);
        self.collection_panel.invalidate_media_previews();
        self.close_dialog(window, cx);
        self.osd(format!("Renamed to “{stem}”"), cx);
        cx.notify();
    }
}

/// Moves the file and its report (`.txt` beside it), and gives NAVP's own
/// timeline the new name inside.
fn rename(old: &Path, new: &Path, name: &str) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(old)?;
    crate::playlist::collections::storage::rename_durable(old, new)?;
    let report = old.with_extension("txt");
    if report.is_file() {
        let _ = std::fs::rename(&report, new.with_extension("txt"));
    }
    // The timeline's own name, which editors show (Resolve's timeline name).
    if let Ok(mut json) = serde_json::from_str::<serde_json::Value>(&text)
        && json["metadata"]["navp"].is_object()
    {
        json["name"] = serde_json::json!(name);
        if json["metadata"]["navp"]["subclip"].is_object() {
            json["metadata"]["navp"]["subclip"]["title"] = serde_json::json!(name);
        }
        crate::playlist::collections::storage::write_atomic(new, &serde_json::to_vec_pretty(&json)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn renames_the_file_its_report_and_the_timeline() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("navp-rename-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let old = dir.join("Synchronized sequence 3.otio");
        std::fs::write(
            &old,
            r#"{"OTIO_SCHEMA": "Timeline.1", "name": "Synchronized sequence 3", "metadata": {"navp": {}}}"#,
        )?;
        std::fs::write(old.with_extension("txt"), "report")?;
        let new = dir.join("Kmeti day 1.otio");
        super::rename(&old, &new, "Kmeti day 1")?;
        assert!(!old.exists() && new.with_extension("txt").is_file());
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&new)?)?;
        assert_eq!(json["name"], "Kmeti day 1");
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
