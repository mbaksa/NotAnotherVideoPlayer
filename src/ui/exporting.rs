//! Export: copies of NAVP's own files (subclips, sequences in its store,
//! `crate::navp_files`) into a folder the user chooses, for an editor or
//! another computer. Media paths in them are absolute, so the copies work
//! from anywhere. A file already in the folder is never replaced: the copy
//! gets another number. The last one exported is noted for NAVP's Resolve
//! script, which is put in Resolve's menu if Preferences say so.

use super::player::PlayerView;
use crate::engine::MediaSource;
use gpui::{Context, PathPromptOptions, Window};
use std::path::{Path, PathBuf};

impl PlayerView {
    /// The selected items that are NAVP's files in its store.
    pub(super) fn exportable(&self, ids: &[u64]) -> Vec<PathBuf> {
        self.playlist
            .items
            .iter()
            .filter(|item| ids.contains(&item.id))
            .filter_map(|item| match &item.source {
                MediaSource::File(path) if crate::navp_files::in_the_store(path) => Some(path.clone()),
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
                    let script =
                        if script { " · NAVP's script is in Resolve's Workspace › Scripts › Edit" } else { "" };
                    view.osd(format!("Exported {what} to {}{script}", shown.display()), cx);
                }
                Err(err) => view.osd(format!("⚠ Could not export · {err:#}"), cx),
            });
        })
        .detach();
    }
}

/// Copies `files` into `folder`, each with the report NAVP wrote beside it
/// (`<name>.txt`), under a name not taken there. Returns the copies.
fn export_to(files: &[PathBuf], folder: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut copies = Vec::new();
    for file in files {
        let stem = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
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
        copy_new(file, &target)?;
        if let Some(report) = &report {
            copy_new(report, &folder.join(format!("{name}.txt")))?;
        }
        copies.push(target);
    }
    Ok(copies)
}

/// Copies `from` to `to`, which must not exist (never over a file there).
fn copy_new(from: &Path, to: &Path) -> anyhow::Result<()> {
    use std::io::Write;
    let data = std::fs::read(from)?;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    file.write_all(&data)?;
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
        std::fs::write(store.join("Seq.otio"), "timeline")?;
        std::fs::write(store.join("Seq.txt"), "report")?;
        std::fs::write(store.join("a - 1.otio"), "subclip")?;
        std::fs::write(out.join("Seq.otio"), "the user's")?;
        let copies = export_to(&[store.join("Seq.otio"), store.join("a - 1.otio")], &out)?;
        assert_eq!(copies, vec![out.join("Seq (2).otio"), out.join("a - 1.otio")]);
        assert_eq!(std::fs::read_to_string(out.join("Seq.otio"))?, "the user's");
        assert_eq!(std::fs::read_to_string(out.join("Seq (2).txt"))?, "report");
        assert!(!out.join("a - 1.txt").exists());
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }
}
