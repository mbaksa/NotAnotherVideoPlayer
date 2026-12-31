//! Hover cards zoom into a sound by a few seconds (a playlist row's,
//! the side card's, the item panel's, a sequence lane's). The waveform
//! cache holds 4096 points a file, a few columns across such a card for a
//! long recording, so where the synchronization already keeps its 8 kHz
//! copy the card draws the fine envelope from it instead. Nothing is made
//! for a hover's sake.

use super::player::PlayerView;
use super::track_channels::{Wave, fine_wave_cached};
use gpui::Context;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The envelopes kept (2.9 MB an hour each): the last few hovered.
const KEPT: usize = 16;

#[derive(Default)]
pub(super) struct HoverWaves {
    /// `None`: no synchronization copy (asked again after a while).
    known: HashMap<PathBuf, (Option<Wave>, std::time::Instant)>,
    reading: RefCell<HashSet<PathBuf>>,
}

impl PlayerView {
    /// The fine envelope of `path`'s sound (its `stream`, else the one it
    /// plays), if the synchronization's copy is there; read in the
    /// background the first time (the view is drawn again when it comes).
    pub(super) fn hover_wave(&self, path: &Path, stream: Option<usize>, cx: &mut Context<Self>) -> Option<Wave> {
        if let Some((known, at)) = self.hover_waves.known.get(path)
            && (known.is_some() || at.elapsed().as_secs() < 30)
        {
            return known.clone();
        }
        if self.hover_waves.reading.borrow_mut().insert(path.to_owned()) {
            let path = path.to_owned();
            let directory = self.settings.thumbnail_cache_dir();
            let cfg = self.engine_config();
            let executor = cx.background_executor().clone();
            cx.spawn(async move |this, cx| {
                let read = executor
                    .spawn({
                        let path = path.clone();
                        async move {
                            let stream = stream.or_else(|| {
                                crate::engine::probe::probe(&crate::engine::MediaSource::File(path.clone()), &cfg)?
                                    .audio_stream
                            })?;
                            fine_wave_cached(&path, stream, &directory)
                        }
                    })
                    .await;
                let _ = this.update(cx, |v, cx| {
                    v.hover_waves.reading.borrow_mut().remove(&path);
                    let found = read.is_some();
                    let known = &mut v.hover_waves.known;
                    if known.len() >= KEPT
                        && let Some(oldest) = known.iter().min_by_key(|(_, (_, at))| *at).map(|(p, _)| p.clone())
                    {
                        known.remove(&oldest);
                    }
                    known.insert(path, (read, std::time::Instant::now()));
                    if found {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        None
    }
}
