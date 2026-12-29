//! Names for new sequences and multicams. Preferences → Playback → "Ask for
//! a name for new…" says which ones NAVP asks a name for when it makes them
//! (`Settings::ask_names`); with Shift held, the command does the other
//! (asks when it wouldn't, names it itself when it would ask). Markers
//! follow the same setting in `marking.rs`.

use super::dialogs::Dialog;
use super::player::PlayerView;
use gpui::{Context, Window};
use std::path::PathBuf;

/// Something made from the selected playlist items, waiting for its name.
#[derive(Clone, Debug)]
pub(super) enum NewThing {
    /// Join into a sequence.
    Join(Vec<u64>),
    /// A multicam synchronized by audio (against this clip, if given).
    Sync(Vec<u64>, Option<PathBuf>),
    /// A multicam arranged by the times in the file names.
    ByTime(Vec<u64>),
}

impl NewThing {
    /// The name NAVP gives it when it doesn't ask (a number follows if taken).
    pub(super) fn default_name(&self) -> &'static str {
        match self {
            NewThing::Join(_) => crate::joined::NAME,
            NewThing::Sync(..) => "Synchronized sequence",
            NewThing::ByTime(_) => "Camera sequence",
        }
    }

    /// The name dialog's title.
    pub(super) fn title(&self) -> &'static str {
        match self {
            NewThing::Join(_) => "Name the new sequence",
            NewThing::Sync(..) => "Name the new multicam (synchronized)",
            NewThing::ByTime(_) => "Name the new multicam (by time of day)",
        }
    }
}

impl PlayerView {
    /// Makes `thing`, asking its name first when the settings (or Shift) say so.
    pub(super) fn make_new(&mut self, thing: NewThing, window: &mut Window, cx: &mut Context<Self>) {
        let ask = &self.settings.ask_names;
        let asks = match thing {
            NewThing::Join(_) => ask.sequence,
            NewThing::Sync(..) => ask.multicam_sync,
            NewThing::ByTime(_) => ask.multicam_time,
        };
        if asks != window.modifiers().shift {
            self.pending_new = Some(thing);
            self.show_dialog(Dialog::NewName, window, cx);
        } else {
            self.run_new(thing, None, window, cx);
        }
    }

    /// The name typed in the dialog: make what it was for. Empty: NAVP's own name.
    pub(super) fn named_new(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thing) = self.pending_new.take() else { return };
        let name = name.trim();
        let name = (!name.is_empty()).then(|| name.to_owned());
        self.run_new(thing, name, window, cx);
    }

    fn run_new(&mut self, thing: NewThing, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        match thing {
            NewThing::Join(ids) => self.join_items(&ids, name, window, cx),
            NewThing::Sync(ids, reference) => self.synchronize_playlist_audio(&ids, reference, name, window, cx),
            NewThing::ByTime(ids) => self.sequence_playlist_by_names(&ids, name, window, cx),
        }
    }
}
