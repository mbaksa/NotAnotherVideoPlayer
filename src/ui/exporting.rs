//! Export: copies of NAVP's own files (subclips, sequences in its store,
//! `crate::navp_files`) into a folder the user chooses, for an editor or
//! another computer. Media paths in them are absolute, so the copies work
//! from anywhere. Each copy is named after its item's title in the playlist
//! (the timeline in it too, which is what an editor shows), as the file in
//! the store keeps its name: other playlists may refer to it. A file
//! already in the folder is never replaced: the copy gets another number. The last one exported is noted for NAVP's Resolve
//! script, which is put in Resolve's menu if Preferences say so.

use super::player::PlayerView;
use crate::engine::MediaSource;
use gpui::{Context, PathPromptOptions, Window};
use std::path::{Path, PathBuf};

impl PlayerView {
    /// The selected items that are NAVP's files in its store, with their
    /// titles in the playlist.
    pub(super) fn exportable(&self, ids: &[u64]) -> Vec<(PathBuf, String)> {
        self.playlist
            .items
            .iter()
            .filter(|item| ids.contains(&item.id))
            .filter_map(|item| match &item.source {
                MediaSource::File(path) if crate::navp_files::in_the_store(path) => {
                    Some((path.clone(), item.display_title()))
                }
                _ => None,
            })
            .collect()
    }

    pub(super) fn export_items(&mut self, ids: &[u64], window: &mut Window, cx: &mut Context<Self>) {
        let files = self.exportable(ids);
        if files.is_empty() {
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Export here".into()),
        });
        let note = crate::settings::resolve_last_export_note();
        let menu = self.settings.sync_resolve_menu;
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(folder))) = picker.await else { return };
            let Some(folder) = folder.into_iter().next() else { return };
            let result = cx
                .background_executor()
                .spawn(async move {
                    let copies = export_to(&files, &folder)?;
                    let script = copies
                        .last()
                        .is_some_and(|last| crate::engine::audio_alignment::resolve_extras(last, &note, menu));
                    anyhow::Ok((folder, copies, script))
                })
                .await;
            let _ = this.update(cx, |view, cx| match result {
                Ok((folder, copies, script)) => {
                    let shown = crate::navp_files::host_path(&folder);
                    let what = match copies.as_slice() {
                        [one] => format!("“{}”", one.file_stem().unwrap_or_default().to_string_lossy()),
                        many => format!("{} files", many.len()),
                    };
                    let script = if script {
                        " · NAVP's script is in Resolve's Workspace › Scripts › Edit › Not Another Video Player"
                    } else {
                        ""
                    };
                    view.osd(format!("Exported {what} to {}{script}", shown.display()), cx);
                }
                Err(err) => view.osd(format!("⚠ Could not export · {err:#}"), cx),
            });
        })
        .detach();
    }
}

/// Copies `files` (with their titles) into `folder`, each with the report
/// NAVP wrote beside it (`<name>.txt`), under its title or, if that is
/// taken there, its title and a number. Returns the copies.
fn export_to(files: &[(PathBuf, String)], folder: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut copies = Vec::new();
    for (file, title) in files {
        let stem = match crate::navp_files::safe_file_name(title.trim()) {
            name if name == "_" => file.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            name => name,
        };
        let report = file.with_extension("txt");
        let report = report.is_file().then_some(report);
        let free = |name: &str| {
            !folder.join(format!("{name}.otio")).exists()
                && (report.is_none() || !folder.join(format!("{name}.txt")).exists())
        };
        let name = std::iter::once(stem.clone())
            .chain((2..).map(|n| format!("{stem} ({n})")))
            .find(|name| free(name))
            .expect("a free name");
        let target = folder.join(format!("{name}.otio"));
        write_new(&target, &titled(&std::fs::read(file)?, title.trim()))?;
        if let Some(report) = &report {
            write_new(&folder.join(format!("{name}.txt")), &std::fs::read(report)?)?;
        }
        copies.push(target);
    }
    Ok(copies)
}

/// The timeline `data` with `title` as its name (what an editor shows for
/// it); as it was if it isn't JSON or the title is empty.
fn titled(data: &[u8], title: &str) -> Vec<u8> {
    let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(data) else { return data.to_vec() };
    if title.is_empty() || json["name"].as_str() == Some(title) || !json.is_object() {
        return data.to_vec();
    }
    json["name"] = serde_json::Value::String(title.to_owned());
    serde_json::to_vec_pretty(&json).unwrap_or_else(|_| data.to_vec())
}

/// Writes `data` to `to`, which must not exist (never over a file there).
fn write_new(to: &Path, data: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    file.write_all(data)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_never_replaces_a_file() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-export-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (store, out) = (root.join("store"), root.join("out"));
        std::fs::create_dir_all(&store)?;
        std::fs::create_dir_all(&out)?;
        std::fs::write(
            store.join("Joined sequence 2.otio"),
            r#"{"OTIO_SCHEMA": "Timeline.1", "name": "Joined sequence 2"}"#,
        )?;
        std::fs::write(store.join("Joined sequence 2.txt"), "report")?;
        std::fs::write(store.join("a - 1.otio"), "subclip")?;
        std::fs::write(out.join("Concert: day 1.otio"), "the user's")?;
        std::fs::write(out.join("Concert_ day 1.otio"), "the user's")?;
        let files = [
            (store.join("Joined sequence 2.otio"), "Concert: day 1".to_owned()),
            (store.join("a - 1.otio"), " ".to_owned()),
        ];
        let copies = export_to(&files, &out)?;
        // Named after the title (made safe), never over a file there.
        assert_eq!(copies, vec![out.join("Concert_ day 1 (2).otio"), out.join("a - 1.otio")]);
        assert_eq!(std::fs::read_to_string(out.join("Concert_ day 1.otio"))?, "the user's");
        assert_eq!(std::fs::read_to_string(out.join("Concert_ day 1 (2).txt"))?, "report");
        // The timeline is named after the title too.
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&copies[0])?)?;
        assert_eq!(json["name"], "Concert: day 1");
        assert_eq!(std::fs::read_to_string(out.join("a - 1.otio"))?, "subclip");
        assert!(!out.join("a - 1.txt").exists());
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }
}
