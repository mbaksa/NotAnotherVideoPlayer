//! Join into a Sequence (playlist right-click): the selected items, in
//! playlist order, one after another as a new sequence (`crate::joined`)
//! in NAVP's store, put in the playlist after the last of them. Whole files
//! and file subclips go in; sequences (multicam, image sequences, others'
//! timelines), streams and discs are left out, and the message says so.

use super::player::PlayerView;
use crate::engine::MediaSource;
use crate::joined::Part;
use gpui::{Context, Window};
use std::path::PathBuf;

/// A selected item as it goes into the join.
enum Pick {
    /// A file from `start` to `end` (`None`: its end).
    File(PathBuf, f64, Option<f64>),
    Skipped,
}

impl PlayerView {
    /// How many of the selected items can go into a joined sequence.
    pub(super) fn joinable(&self, ids: &[u64]) -> usize {
        self.playlist
            .items
            .iter()
            .filter(|item| ids.contains(&item.id))
            .filter(|item| matches!(pick(&item.source), Pick::File(..)))
            .count()
    }

    /// Joins the items into a new sequence named `name` (or "Joined
    /// sequence", numbered).
    pub(super) fn join_items(
        &mut self,
        ids: &[u64],
        name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picks: Vec<Pick> =
            self.playlist.items.iter().filter(|item| ids.contains(&item.id)).map(|item| pick(&item.source)).collect();
        if !picks.iter().any(|p| matches!(p, Pick::File(..))) {
            return self.osd("Only files and their subclips can be joined", cx);
        }
        let ids = ids.to_vec();
        let cfg = self.engine_config();
        self.osd("Joining…", cx);
        let task = cx.background_executor().spawn(async move {
            let mut parts = Vec::new();
            let mut skipped = 0;
            for pick in picks {
                let Pick::File(source, start, end) = pick else {
                    skipped += 1;
                    continue;
                };
                let Some(info) = crate::subclips::file_info(&source, &cfg) else {
                    skipped += 1;
                    continue;
                };
                let end = end.unwrap_or(info.duration);
                if !end.is_finite() || end <= start || !(info.video || info.audio) {
                    skipped += 1;
                    continue;
                }
                parts.push(Part { source, start, end, info });
            }
            anyhow::ensure!(!parts.is_empty(), "None of the selected items could be read");
            let count = parts.len();
            Ok((crate::joined::write(&parts, name.as_deref())?, count, skipped))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| match result {
                Ok((path, count, skipped)) => {
                    // After the last item it was made from, if the playlist still holds it.
                    let items = &view.playlist.items;
                    let at = items.iter().rposition(|item| ids.contains(&item.id)).map_or(items.len(), |i| i + 1);
                    view.enqueue_at(at, vec![MediaSource::File(path.clone())], window, cx);
                    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    let left_out = match skipped {
                        0 => String::new(),
                        n => format!(" · {n} left out (sequences, streams, discs or unreadable)"),
                    };
                    view.osd(format!("“{name}” · {count} items · in the playlist{left_out}"), cx);
                }
                Err(err) => view.osd(format!("⚠ Could not join · {err:#}"), cx),
            });
        })
        .detach();
    }
}

fn pick(source: &MediaSource) -> Pick {
    let MediaSource::File(path) = source else { return Pick::Skipped };
    if let Some(sub) = crate::subclips::read_cached(path) {
        return Pick::File(sub.source, sub.start, Some(sub.end));
    }
    if crate::sequence::is_sequence_path(path) || crate::image_sequence::is_image_sequence_file(path) {
        return Pick::Skipped;
    }
    Pick::File(path.clone(), 0.0, None)
}
