//! In/Out points and markers set while watching.
//!
//! I and O set In and Out (Shift: go there, Alt+X clears them); they make
//! subclips (`subclipping.rs`) and range markers. Ctrl+M sets a marker at
//! the playhead, Alt+M one over In–Out, Ctrl+Shift+M opens the settings of
//! the marker at the playhead (name, color, note, range, removal). In a
//! sequence NAVP made, markers go into its file; on anything else into
//! NAVP's own `markers.json` (`crate::markers`), never into the user's files.

use super::dialogs::Dialog;
use super::player::PlayerView;
use crate::engine::MediaSource;
use crate::sequence::Marker;
use gpui::{Context, Window};
use std::path::PathBuf;

/// How near the playhead a point marker counts as "here" (seconds).
const HERE: f64 = 0.5;

impl PlayerView {
    /// The playing file, when it's a plain file (not a sequence).
    pub(super) fn marked_file(&self) -> Option<PathBuf> {
        if self.sequence.is_some() {
            return None;
        }
        self.player.with_state(|s| match &s.source {
            Some(MediaSource::File(p)) => Some(p.clone()),
            _ => None,
        })
    }

    /// A plain file's markers.
    pub(super) fn file_markers(&self) -> &[Marker] {
        match self.marked_file() {
            Some(file) => self.marker_store.get(&file),
            None => &[],
        }
    }

    /// The playhead, on the sequence's frames in a sequence.
    pub(super) fn playhead(&self) -> Option<f64> {
        if self.sequence.is_some() {
            return self.sequence_marker_time();
        }
        self.player.is_active().then(|| self.player.position())
    }

    /// The location whose markers new ones go to and the commands work on:
    /// the one shown of a sequence synchronized by locations, else none.
    pub(super) fn marker_location(&self) -> Option<String> {
        self.sequence.as_ref().and_then(|seq| seq.location.clone())
    }

    /// The markers of what plays, and where the playhead is. With a
    /// location shown, only its own and the whole sequence's: every marker
    /// command works on those (`set_markers` keeps the other locations').
    pub(super) fn markers_here(&self) -> Option<(Vec<Marker>, f64)> {
        if let Some(seq) = self.sequence.as_ref() {
            let markers = seq.model.markers.iter().filter(|m| marker_shown(m, seq.location.as_deref())).cloned();
            return Some((markers.collect(), self.playhead()?));
        }
        let file = self.marked_file()?;
        Some((self.marker_store.get(&file).to_vec(), self.player.position()))
    }

    /// The marker at `at`: a range marker over it, else the nearest point
    /// marker within [`HERE`].
    fn marker_near(markers: &[Marker], at: f64) -> Option<usize> {
        let distance = |m: &Marker| {
            if m.duration > 0.0 && at >= m.start && at <= m.start + m.duration { 0.0 } else { (m.start - at).abs() }
        };
        markers
            .iter()
            .enumerate()
            .filter(|(_, m)| distance(m) <= HERE)
            .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))
            .map(|(i, _)| i)
    }

    /// Ctrl+M (`range` None): a marker at the playhead; Alt+M: over In–Out.
    /// Returns its start.
    pub(super) fn add_marker(&mut self, range: Option<(f64, f64)>, cx: &mut Context<Self>) -> Option<f64> {
        let (mut markers, at) = self.markers_here()?;
        let (start, duration) = range.map_or((at, 0.0), |(a, b)| (a, b - a));
        let n = markers.len() + 1;
        markers.push(Marker {
            start,
            duration,
            name: format!("Marker {n}"),
            color: crate::markers::COLORS[0].to_owned(),
            note: String::new(),
            location: self.marker_location(),
        });
        let what = if duration > 0.0 {
            format!("{} – {}", self.marker_time_label(start), self.marker_time_label(start + duration))
        } else {
            self.marker_time_label(start)
        };
        self.set_markers(markers, cx);
        let key = super::keymap::shortcut_for(&super::actions::EditMarker).unwrap_or_default();
        self.osd(format!("Marker {n} · {what} · {key} to name it"), cx);
        Some(start)
    }

    /// Ctrl+M / Alt+M: a marker at the playhead or over In–Out, and its
    /// settings when new markers are named (Preferences; Shift, from a menu
    /// or Alt+Shift+M, the other way round).
    pub(super) fn new_marker(&mut self, range: Option<(f64, f64)>, window: &mut Window, cx: &mut Context<Self>) {
        let ask = self.settings.ask_names.marker != window.modifiers().shift;
        if let Some(start) = self.add_marker(range, cx)
            && ask
        {
            self.show_dialog(Dialog::MarkerEdit(start), window, cx);
        }
    }

    /// Alt+M: a marker over In–Out.
    pub(super) fn add_range_marker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.in_out {
            (Some(a), Some(b)) if b > a => self.new_marker(Some((a, b)), window, cx),
            _ => self.osd("Set In (I) and Out (O) first", cx),
        }
    }

    /// Ctrl+Shift+M: the settings of the marker at the playhead. Where there
    /// is none, it is Ctrl+M with Shift: a new marker, named the other way
    /// than Ctrl+M names it (settings shown unless new markers are named).
    pub(super) fn edit_marker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((markers, at)) = self.markers_here() else { return };
        let start = match Self::marker_near(&markers, at) {
            Some(i) => markers[i].start,
            None => match self.add_marker(None, cx) {
                Some(_) if self.settings.ask_names.marker => return,
                Some(start) => start,
                None => return,
            },
        };
        self.show_dialog(Dialog::MarkerEdit(start), window, cx);
    }

    /// The marker the settings dialog is for.
    pub(super) fn edited_marker(&self) -> Option<Marker> {
        let Some(Dialog::MarkerEdit(start)) = self.dialog else { return None };
        self.markers_here()?.0.into_iter().find(|m| m.start == start)
    }

    /// Changes the marker at `start` (the dialog's), keeping the dialog on it.
    pub(super) fn change_marker(&mut self, start: f64, f: impl FnOnce(&mut Marker), cx: &mut Context<Self>) -> bool {
        let Some((mut markers, _)) = self.markers_here() else { return false };
        let Some(marker) = markers.iter_mut().find(|m| m.start == start) else { return false };
        if self.sequence_marker_fixed(marker) {
            self.osd("This marker is in the sequence's own file, which NAVP doesn't change", cx);
            return false;
        }
        f(marker);
        let new_start = marker.start;
        self.set_markers(markers, cx);
        if self.dialog == Some(Dialog::MarkerEdit(start)) {
            self.dialog = Some(Dialog::MarkerEdit(new_start));
        }
        true
    }

    /// Removes the marker at `start`.
    pub(super) fn remove_marker(&mut self, start: f64, cx: &mut Context<Self>) {
        let Some((mut markers, _)) = self.markers_here() else { return };
        let Some(i) = markers.iter().position(|m| m.start == start) else { return };
        if self.sequence_marker_fixed(&markers[i]) {
            return self.osd("This marker is in the sequence's own file, which NAVP doesn't change", cx);
        }
        let gone = markers.remove(i);
        self.set_markers(markers, cx);
        self.osd(format!("Removed {}", gone.name), cx);
    }

    /// Every marker NAVP may change (a sequence's own file keeps its).
    pub(super) fn remove_all_markers(&mut self, cx: &mut Context<Self>) {
        let Some((markers, _)) = self.markers_here() else { return };
        // With a location shown, its own: the whole sequence's stay.
        let location = self.marker_location();
        let (kept, gone): (Vec<_>, Vec<_>) = markers
            .into_iter()
            .partition(|m| self.sequence_marker_fixed(m) || location.is_some() && m.location.is_none());
        if gone.is_empty() {
            return self.osd("No marker here NAVP may delete", cx);
        }
        let n = gone.len();
        let fixed = kept.len();
        self.set_markers(kept, cx);
        self.osd(
            match (n, fixed) {
                (1, 0) => "Deleted 1 marker".to_owned(),
                (n, 0) => format!("Deleted {n} markers"),
                (n, f) => format!("Deleted {n} markers · {f} in the sequence's own file stay"),
            },
            cx,
        );
    }

    pub(super) fn marker_time_label(&self, at: f64) -> String {
        match self.sequence.as_ref() {
            Some(seq) => seq.model.clock_label(at),
            None => super::widgets::format_time(at),
        }
    }

    /// Keeps `markers` (in time order) for what plays.
    pub(super) fn set_markers(&mut self, mut markers: Vec<Marker>, cx: &mut Context<Self>) {
        // Other locations' markers, not shown, stay as they are.
        if let Some(seq) = self.sequence.as_ref()
            && seq.location.is_some()
        {
            markers.extend(seq.model.markers.iter().filter(|m| !marker_shown(m, seq.location.as_deref())).cloned());
        }
        markers.sort_by(|a, b| a.start.total_cmp(&b.start));
        if self.sequence.is_some() {
            if let Err(err) = self.sequence_set_markers(markers) {
                self.osd(format!("⚠ Could not save the markers · {err:#}"), cx);
            }
        } else if let Some(file) = self.marked_file() {
            self.marker_store.set(&file, markers);
        }
        cx.notify();
    }

    /// I / O at the playhead. Out before In (or In after Out) clears the other.
    pub(super) fn mark_in_out(&mut self, is_in: bool, cx: &mut Context<Self>) {
        let Some(at) = self.playhead() else { return };
        let at = self.limit_to_keyframe(at);
        let (a, b) = &mut self.in_out;
        if is_in {
            *a = Some(at);
            if b.is_some_and(|b| b <= at) {
                *b = None;
            }
        } else {
            *b = Some(at);
            if a.is_some_and(|a| a >= at) {
                *a = None;
            }
        }
        let label = format!("{} {}", if is_in { "In" } else { "Out" }, self.marker_time_label(at));
        self.osd(label, cx);
        cx.notify();
    }

    pub(super) fn go_to_in_out(&mut self, is_in: bool, cx: &mut Context<Self>) {
        let Some(at) = (if is_in { self.in_out.0 } else { self.in_out.1 }) else {
            return self.osd(if is_in { "No In set" } else { "No Out set" }, cx);
        };
        self.shuttle_reset();
        if self.sequence.is_some() {
            self.sequence_seek_exact(at, cx);
        } else {
            self.player.seek(at, false, true);
        }
        cx.notify();
    }

    pub(super) fn clear_in_out(&mut self, cx: &mut Context<Self>) {
        self.in_out = (None, None);
        self.osd("In and Out cleared", cx);
        cx.notify();
    }
}

/// Whether `marker` shows with `location` shown (none: every marker): its
/// own location's and the whole sequence's do.
pub(super) fn marker_shown(marker: &Marker, location: Option<&str>) -> bool {
    location.is_none() || marker.location.is_none() || marker.location.as_deref() == location
}
