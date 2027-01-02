//! Modal dialogs: preferences, effects, media info, open URL / disc, etc.

use super::keymap::{self, Command};
use super::menu::MenuItem as M;
use super::player::{ModalDragOrigin, PlayerView, TrashBatch, TrashBatchTarget, TrashSelection};
use super::widgets::{SCROLLBAR_W, format_size, format_time, icon, parse_time, scrollbar, tooltip};
use crate::app_name::APP_DISPLAY_NAME;
use crate::engine::{
    self, Anime4KMode, Anime4KQuality, AudioFx, ChannelMode, Deinterlace, EQ_BANDS, HwDecode, ScaleQuality, TrackKind,
    Upscaler, disc,
};
use crate::fuzzy::{SearchField, SearchQuery};
use crate::icons::Icon;
use crate::playlist;
use crate::settings::{
    BUNDLED_SUB_FONT_FAMILY, BarControl, DEFAULT_SUB_FONT_FAMILY, IconTheme, OpenMode, PlaylistEntryPlayback,
    RunningMode, ScrollAction, SeekDragMode, SubPosition, SubStyle, ThemeMode,
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, CursorStyle, DragMoveEvent, Focusable, ImageSource, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Resource, SharedString, Window, canvas, deferred, div, img, prelude::*, px,
    relative,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dialog {
    Settings(usize),
    Effects(usize),
    MediaInfo,
    BitrateAnalysis,
    BarcodeStatistics(crate::settings::TimelineVisualization),
    OpenUrl,
    WebRemote,
    WebRemoteSettings,
    NamePlaylist(bool),
    RenameInactivePlaylist(playlist::collections::PlaylistId),
    NewCollection,
    PromoteCollection,
    RenameCollection,
    CollectionThumbnailQuality,
    SelectVisualizations(bool),
    CollectionImportRules(Option<playlist::collections::CollectionId>),
    PlaylistImportRules(Option<playlist::collections::CollectionId>, playlist::collections::PlaylistId),
    PlaylistThumbnailQuality(Option<playlist::collections::CollectionId>, playlist::collections::PlaylistId),
    DeleteCollection,
    SwitchCollectionDrafts(playlist::collections::CollectionId, playlist::collections::CollectionId),
    EditPlaylistItemTitle(u64),
    DuplicatePlaylist,
    DuplicateInactivePlaylist(Option<playlist::collections::CollectionId>, playlist::collections::PlaylistId),
    DeletePlaylist,
    DeleteInactivePlaylist(Option<playlist::collections::CollectionId>, playlist::collections::PlaylistId),
    RecycleBin,
    Transactions(bool),
    BackgroundTasks,
    ResolveSourceMove(Option<playlist::collections::CollectionId>, uuid::Uuid, bool),
    ResolveDestinationMove(Option<playlist::collections::CollectionId>, uuid::Uuid, bool),
    OpenDisc,
    JumpTo,
    /// The settings of the marker starting at this time (`marking.rs`).
    MarkerEdit(f64),
    /// The markers of what plays, as a table (`marker_table_dialog`).
    Markers,
    /// Markers from a pasted schedule (`schedule.rs`).
    ScheduleMarkers,
    /// Export Video: a sequence into a video file (`export_draft`).
    ExportVideo,
    /// Edit › Export without Recompression….
    LosslessCut,
    /// The title of the subclip just made (`subclipping.rs`).
    SubclipTitle,
    /// The name of a new sequence or multicam (`naming.rs`).
    NewName,
    /// A folder of LUTs' name in the looks window (`lut_folder_renamed`).
    RenameLutFolder,
    /// A surveillance sequence's time frame typed in (from, to).
    TimeFrame,
    /// A new linked folder holds surveillance cameras' recordings: make
    /// them one sequence by time?
    SurveillanceFolder(playlist::collections::PlaylistId, usize),
    /// A playlist holds two or more surveillance cameras' folders: make it
    /// a Surveillance system?
    SurveillanceSystem(playlist::collections::PlaylistId),
    /// A new name for playlist item's file, one of NAVP's own (`renaming.rs`).
    RenameFile(u64),
    /// A new sync group's name, or a group renamed (`PlayerView::sync_group_edit`).
    SyncGroupName,
    About,
    SubtitleFontLicense,
    License,
    Integrate,
}

const SETTINGS_TABS: &[&str] = &[
    "Interface",
    "Thumbnails",
    "Playlist",
    "Playback",
    "Video",
    "Audio",
    "Subtitles",
    "Keyboard Shortcuts",
    "Network & Discs",
    "Advanced",
    "Import Rules",
    "Barcode Quality",
    "Multicam & Sync",
    "New Items",
    "Sequences",
];

/// A control bar button being dragged to another place in Preferences' list.
/// It lives as long as the drag, and draws nothing: the row itself follows
/// the pointer.
#[derive(Clone, Copy)]
pub struct BarDrag {
    control: BarControl,
    /// The rows of its side of the title, where they were last seen.
    list: Bounds<Pixels>,
}

impl Render for BarDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// Moves `c` to place `to` among the shown controls on its side of the title
/// (the last place if there are fewer). Returns whether anything changed.
fn place_bar_control(list: &mut [BarControl], c: BarControl, to: usize) -> bool {
    // Where in `list` the controls on that side are; the others stay put.
    let slots: Vec<usize> = (0..list.len()).filter(|&i| list[i].on_left() == c.on_left()).collect();
    let Some(from) = slots.iter().position(|&i| list[i] == c) else { return false };
    let to = to.min(slots.len() - 1);
    let mut side: Vec<BarControl> = slots.iter().map(|&i| list[i]).collect();
    side.remove(from);
    side.insert(to, c);
    for (i, x) in slots.into_iter().zip(side) {
        list[i] = x;
    }
    from != to
}

/// The Preferences category that lists (and edits) every keyboard shortcut.
pub const SHORTCUTS_TAB: usize = 7;
const EFFECT_TABS: &[&str] = &["Equalizer", "Audio Effects", "Synchronization"];

pub const EQ_PRESETS: &[(&str, [f32; 10])] = &[
    ("Flat", [0.0; 10]),
    ("Bass Boost", [7.0, 6.0, 5.0, 3.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Treble Boost", [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 3.0, 5.0, 6.0, 7.0]),
    ("Rock", [5.0, 4.0, 3.0, 1.0, -1.0, -1.0, 1.0, 3.0, 4.0, 5.0]),
    ("Pop", [-1.0, 1.0, 3.0, 4.0, 3.0, 1.0, -1.0, -1.0, -1.0, -1.0]),
    ("Jazz", [3.0, 2.0, 1.0, 2.0, -1.0, -1.0, 0.0, 1.0, 2.0, 3.0]),
    ("Classical", [4.0, 3.0, 2.0, 1.0, -1.0, -1.0, 0.0, 2.0, 3.0, 4.0]),
    ("Dance", [6.0, 5.0, 2.0, 0.0, 0.0, -2.0, -3.0, -3.0, 0.0, 0.0]),
    ("Vocal", [-2.0, -3.0, -3.0, 1.0, 4.0, 4.0, 3.0, 1.0, 0.0, -2.0]),
    ("Full Bass & Treble", [6.0, 5.0, 0.0, -4.0, -3.0, 1.0, 5.0, 7.0, 8.0, 8.0]),
    ("Headphones", [4.0, 8.0, 4.0, -2.0, -1.0, 1.0, 4.0, 7.0, 9.0, 10.0]),
    ("Large Hall", [8.0, 8.0, 4.0, 4.0, 0.0, -3.0, -3.0, -3.0, 0.0, 0.0]),
    ("Soft", [3.0, 1.0, 0.0, -1.0, 0.0, 2.0, 5.0, 6.0, 7.0, 8.0]),
    ("Live", [-4.0, 0.0, 3.0, 4.0, 4.0, 4.0, 3.0, 2.0, 2.0, 2.0]),
];

impl PlayerView {
    /// Keeps the Preferences tab shown and where it was scrolled, so the
    /// Preferences open there again (this run only).
    pub(super) fn remember_settings_place(&mut self) {
        if let Some(Dialog::Settings(tab)) = self.dialog {
            self.settings_last_tab = tab;
            self.settings_places.insert(tab, self.options_scroll.offset());
        }
    }

    /// The Preferences where they were left (`ShowPreferences`).
    pub(super) fn show_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_dialog(Dialog::Settings(self.settings_last_tab), window, cx);
    }

    pub fn show_dialog(&mut self, d: Dialog, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_settings_place();
        if self.dialog == Some(Dialog::BitrateAnalysis) && d != Dialog::BitrateAnalysis {
            self.bitrate_panel = None;
        }
        // Preserve the position when switching Preferences tabs.
        if self.dialog.is_none() {
            self.modal_offset = (0.0, 0.0);
        }
        self.modal_drag_origin = None;
        if !(matches!(d, Dialog::NamePlaylist(true) | Dialog::RenameInactivePlaylist(_))
            && self.menu.as_ref().is_some_and(|menu| menu.playlist_management.is_some()))
        {
            self.menu = None;
        }
        self.background_cancel_confirmation = false;
        self.dialog = Some(d);
        // Every dialog (and settings tab) opens scrolled to the top.
        self.modal_scroll.set_offset(gpui::Point::default());
        self.options_scroll.set_offset(gpui::Point::default());
        // A Preferences tab opens where it was left.
        if let Dialog::Settings(tab) = d
            && let Some(&offset) = self.settings_places.get(&tab)
        {
            self.options_scroll.set_offset(offset);
        }
        match d {
            Dialog::BitrateAnalysis => {
                self.open_bitrate_panel(cx);
                window.focus(&self.focus);
            }
            Dialog::Transactions(_) => {
                self.refresh_transaction_rows();
                window.focus(&self.focus);
            }
            Dialog::RecycleBin => {
                self.trash_destination = None;
                self.trash_selection.clear();
                self.trash_message = None;
                self.trash_request_error = None;
                self.expire_trash_records(cx);
                let input = self.input("trash_filter", "Search deleted playlists and items…", window, cx);
                input.update(cx, |input, cx| input.set_text(String::new(), cx));
                window.focus(&self.focus);
            }
            Dialog::OpenUrl => {
                let input = self.input("url", "https://… or a file path", window, cx);
                let clip =
                    cx.read_from_clipboard().and_then(|c| c.text()).filter(|t| t.contains("://") && !t.contains('\n'));
                input.update(cx, |i, cx| i.set_text(clip.unwrap_or_default(), cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::WebRemoteSettings => self.prepare_web_remote_settings(window, cx),
            Dialog::EditPlaylistItemTitle(id) => {
                let input = self.input("playlist_item_title", "Leave empty to use the media title", window, cx);
                let title = self
                    .playlist
                    .items
                    .iter()
                    .find(|item| item.id == id)
                    .map(|item| item.display_title())
                    .unwrap_or_default();
                input.update(cx, |i, cx| i.set_text(title, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::NewCollection | Dialog::RenameCollection | Dialog::PromoteCollection => {
                let name = if d == Dialog::RenameCollection {
                    self.playlist_library.collection_label().to_owned()
                } else {
                    String::new()
                };
                let input = self.input("collection_name", "Collection name", window, cx);
                input.update(cx, |i, cx| i.set_text(name, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::NamePlaylist(rename) => {
                let input = self.input("playlist_name", "Playlist name", window, cx);
                let name = if rename {
                    self.playlist_library.name().to_owned()
                } else {
                    self.playlist_library.suggested_name("Playlist")
                };
                input.update(cx, |i, cx| i.set_text(name, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::RenameInactivePlaylist(id) => {
                let name = self.playlist_library.playlist_browse_name(id).unwrap_or_default().to_owned();
                let input = self.input("playlist_name", "Playlist name", window, cx);
                input.update(cx, |i, cx| i.set_text(name, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::DuplicateInactivePlaylist(_, id) => {
                let name = self.playlist_library.playlist_browse_name(id).unwrap_or_default();
                let name = self.playlist_library.suggested_name(&format!("{name} copy"));
                let input = self.input("playlist_name", "Playlist name", window, cx);
                input.update(cx, |i, cx| i.set_text(name, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::DuplicatePlaylist => {
                let input = self.input("playlist_name", "Playlist name", window, cx);
                let name = self.playlist_library.suggested_name(&format!("{} copy", self.playlist_library.name()));
                input.update(cx, |i, cx| i.set_text(name, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::RenameFile(id) => {
                let input = self.input("rename_file", "File name", window, cx);
                let stem = self
                    .renamable_file(id)
                    .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
                    .unwrap_or_default();
                input.update(cx, |i, cx| i.set_text(stem, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::SyncGroupName => {
                let clock = matches!(self.sync_group_edit, Some(super::playlist_groups::SyncGroupEdit::ClockStart(_)));
                let input = self.input("sync_group_name", "Name", window, cx);
                input.update(cx, |i, cx| i.set_placeholder(if clock { "YYYY-MM-DD hh:mm:ss" } else { "Name" }, cx));
                let name = self.sync_group_edit_name(cx);
                input.update(cx, |i, cx| i.set_text(name, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::TimeFrame => {
                let (from, to) = self
                    .sequence
                    .as_ref()
                    .and_then(|s| s.frame_stamps())
                    .map(|(a, b)| {
                        (super::surveillance_frame::format_stamp(a), super::surveillance_frame::format_stamp(b))
                    })
                    .unwrap_or_default();
                for (key, text) in [("frame_from", from), ("frame_to", to)] {
                    let input = self.input(key, "YYYY-MM-DD hh:mm", window, cx);
                    input.update(cx, |i, cx| i.set_text(text, cx));
                }
                if let Some(input) = self.inputs.get("frame_from") {
                    window.focus(&input.focus_handle(cx));
                }
            }
            Dialog::RenameLutFolder => {
                let input = self.input("lut_folder_name", "Name", window, cx);
                let name = self
                    .lut_folder_renamed
                    .and_then(|i| self.settings.creative_lut_folders.get(i))
                    .map(crate::settings::LutFolder::label)
                    .unwrap_or_default();
                input.update(cx, |i, cx| i.set_text(name, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::NewName => {
                let input = self.input("new_name", "Name", window, cx);
                let name = self.pending_new.as_ref().map(|t| t.default_name()).unwrap_or_default();
                input.update(cx, |i, cx| i.set_text(name.to_owned(), cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::SubclipTitle => {
                let input = self.input("subclip_title", "Title", window, cx);
                let name = self
                    .last_subclip
                    .as_ref()
                    .and_then(|p| p.file_stem())
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                input.update(cx, |i, cx| i.set_text(name, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::MarkerEdit(_) => {
                let marker = self.edited_marker().unwrap_or_default();
                let note = self.input("marker_note", "Note", window, cx);
                note.update(cx, |i, cx| i.set_text(marker.note.clone(), cx));
                let name = self.input("marker_name", "Marker name", window, cx);
                name.update(cx, |i, cx| i.set_text(marker.name, cx));
                window.focus(&name.focus_handle(cx));
            }
            Dialog::Markers => window.focus(&self.focus),
            Dialog::ScheduleMarkers => {
                let clock = self.timeline_clock();
                let input = self.input("schedule_clock", "hh:mm:ss", window, cx);
                if input.read(cx).text().is_empty()
                    && let Some(clock) = clock
                {
                    let text = super::schedule::format_clock(clock.round() as i64, true);
                    input.update(cx, |i, cx| i.set_text(text, cx));
                }
                self.input("schedule_separator", "none", window, cx);
                window.focus(&self.focus);
            }
            Dialog::JumpTo => {
                let hint = if self.sequence.is_some() {
                    "h:mm:ss, mm:ss or seconds"
                } else {
                    "a time (with :) or a frame number"
                };
                let input = self.input("jump", hint, window, cx);
                let now = self.sequence_clock_text().unwrap_or_else(|| self.format_bar_time(self.player.position()));
                // The frame number in brackets is shown, not typed.
                let now = now.split(" [").next().unwrap_or_default().to_owned();
                input.update(cx, |i, cx| i.set_text(now, cx));
                window.focus(&input.focus_handle(cx));
            }
            Dialog::Settings(tab) => {
                for (k, v, ph) in [
                    ("audio_langs", self.settings.audio_langs.clone(), "e.g. en, ja"),
                    ("sub_langs", self.settings.sub_langs.clone(), "e.g. en, fr"),
                    ("sub_charset", self.settings.sub_charset.clone(), "auto (e.g. CP1251, Shift_JIS)"),
                    ("sub_font_family", self.settings.sub_font_family.clone(), DEFAULT_SUB_FONT_FAMILY),
                    ("backdrop_color", format!("#{:06x}", self.settings.backdrop_color), "#rrggbb"),
                ] {
                    let i = self.input(k, ph, window, cx);
                    i.update(cx, |i, cx| i.set_text(v, cx));
                }
                self.seed_period_inputs(window, cx);
                self.refresh_audio_devices(cx);
                self.capturing_key = None;
                if tab == SHORTCUTS_TAB {
                    let input = self.input("shortcut_search", "Search commands or keys", window, cx);
                    input.update(cx, |i, cx| i.set_text(String::new(), cx));
                    self.shortcut_note = None;
                    window.focus(&input.focus_handle(cx));
                } else {
                    window.focus(&self.focus);
                }
            }
            Dialog::OpenDisc => {
                // Read the first drive (again: the disc may have changed).
                if let Some(d) = disc::optical_drives().first() {
                    self.scan_disc(d.path.clone(), cx);
                }
                window.focus(&self.focus);
            }
            _ => window.focus(&self.focus),
        }
        cx.notify();
    }

    pub fn refresh_audio_devices(&mut self, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async { engine::audio_devices() });
        cx.spawn(async move |this, cx| {
            let devs = task.await;
            let _ = this.update(cx, |v, cx| {
                v.audio_devices = devs;
                cx.notify();
            });
        })
        .detach();
    }

    fn scan_disc(&mut self, path: String, cx: &mut Context<Self>) {
        if self.disc_scan.as_ref().is_some_and(|(p, c)| *p == path && c.is_none()) {
            return; // already reading it
        }
        self.disc_scan = Some((path.clone(), None));
        let cfg = self.settings.engine_config();
        let p = path.clone();
        let task = cx.background_executor().spawn(async move { disc::read_disc(&p, &cfg) });
        cx.spawn(async move |this, cx| {
            let content = task.await;
            let _ = this.update(cx, |v, cx| {
                if v.disc_scan.as_ref().is_none_or(|(p, _)| *p != path) {
                    return; // another drive was chosen meanwhile
                }
                if let disc::DiscContent::Dvd(titles) = &content {
                    v.dvd_titles = Some((path.clone(), titles.clone()));
                }
                v.disc_scan = Some((path, Some(content)));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Plays a whole DVD from the dialog: from its menu, or its main feature.
    fn play_disc_dvd(&mut self, path: String, menus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.reject_pending_history_edit(cx) {
            return;
        }
        self.close_dialog(window, cx);
        if menus {
            self.save_current_position();
            self.invalidate_untracked_playlist_edit();
            self.playlist.clear();
            self.playlist.add(vec![engine::MediaSource::Dvd { path, title: 0, angle: 1 }]);
            self.play_index(0, window, cx);
            return;
        }
        self.invalidate_untracked_playlist_edit();
        self.playlist.clear();
        match self.dvd_titles.as_ref().filter(|(p, _)| *p == path).and_then(|(_, t)| disc::main_title(t)) {
            Some(n) => self.play_dvd_title(path, n, window, cx),
            None => self.open_dvd_auto(path, window, cx),
        }
    }

    pub fn on_input_submit(&mut self, key: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.inputs.get(key).map(|i| i.read(cx).text()).unwrap_or_default();
        match key {
            "web_remote_port" | "web_remote_url" | "web_remote_key"
                if self.dialog == Some(Dialog::WebRemoteSettings) =>
            {
                self.save_web_remote_settings(window, cx);
            }
            "url" => {
                let t = text.trim().to_string();
                if !t.is_empty() {
                    self.close_dialog(window, cx);
                    self.open_in_recent(vec![playlist::source_for_arg(&t)], window, cx);
                }
            }
            "playlist_item_title" => {
                if let Some(Dialog::EditPlaylistItemTitle(id)) = self.dialog {
                    self.set_playlist_item_title(id, &text, window, cx);
                }
            }
            "collection_name" => {
                if self.dialog == Some(Dialog::NewCollection) {
                    self.create_collection_workspace(text.trim(), window, cx);
                } else if self.dialog == Some(Dialog::RenameCollection) {
                    self.rename_collection_workspace(text.trim(), window, cx);
                } else if self.dialog == Some(Dialog::PromoteCollection) {
                    self.promote_collection_workspace(text.trim(), window, cx);
                }
            }
            "playlist_name" => {
                if let Some(Dialog::NamePlaylist(rename)) = self.dialog {
                    self.name_playlist_workspace(text.trim().to_owned(), rename, window, cx);
                } else if let Some(Dialog::RenameInactivePlaylist(id)) = self.dialog {
                    self.rename_inactive_playlist_workspace(id, text.trim(), window, cx);
                } else if let Some(Dialog::DuplicateInactivePlaylist(collection, id)) = self.dialog {
                    self.duplicate_inactive_playlist_workspace(collection, id, text.trim(), window, cx);
                } else if self.dialog == Some(Dialog::DuplicatePlaylist) {
                    self.duplicate_playlist_workspace(text.trim().to_owned(), window, cx);
                }
            }
            "subclip_title" => {
                self.close_dialog(window, cx);
                self.retitle_subclip(text, cx);
            }
            "rename_file" => {
                if let Some(Dialog::RenameFile(id)) = self.dialog {
                    self.rename_file(id, &text, window, cx);
                }
            }
            "sync_group_name" => self.sync_group_named(&text, window, cx),
            "new_name" => {
                self.close_dialog(window, cx);
                self.named_new(text, window, cx);
            }
            "frame_from" | "frame_to" => {
                let read = |key: &str| {
                    self.inputs.get(key).and_then(|i| super::surveillance_frame::parse_stamp(&i.read(cx).text()))
                };
                let (from, to) = (read("frame_from"), read("frame_to"));
                let Some(seq) = self.sequence.as_mut() else { return };
                let Some(wall) = seq.model.wall_clock.map(|w| w as f64) else { return };
                match from.zip(to).filter(|(a, b)| b > a) {
                    Some((a, b)) => {
                        seq.set_frame(a - wall, b - wall);
                        if let Some(span) = seq.window {
                            self.settings.surveillance_windows.insert(seq.key.clone(), span);
                            self.settings.save();
                        }
                        self.close_dialog(window, cx);
                        // The playhead comes into it (or the frame would
                        // follow the playhead back).
                        self.sequence_frame_release(cx);
                    }
                    None => self.osd("From and To: YYYY-MM-DD hh:mm, To after From", cx),
                }
            }
            "lut_folder_name" => {
                self.close_dialog(window, cx);
                if let Some(i) = self.lut_folder_renamed.take() {
                    self.looks_rename_folder(i, &text, cx);
                }
            }
            "marker_name" | "marker_note" => {
                if let Some(Dialog::MarkerEdit(_)) = self.dialog {
                    self.save_marker_fields(cx);
                    self.close_dialog(window, cx);
                }
            }
            "jump" if self.sequence.is_some() => match parse_time(&text) {
                Some(secs) => {
                    self.close_dialog(window, cx);
                    self.sequence_jump_to_clock(secs, cx);
                }
                None => self.osd("Couldn't understand that time", cx),
            },
            "jump" => {
                let fps = self.video_frame_rate();
                match super::time_readout::parse_jump(&text, fps, self.settings.precise_time) {
                    Some(secs) => {
                        self.close_dialog(window, cx);
                        // Not past the last frame.
                        let last = match fps {
                            Some(fps) => ((self.player.duration() * fps).round() - 1.0).max(0.0) / fps,
                            None => self.player.duration(),
                        };
                        self.player.seek(secs.min(last).max(0.0), false, true);
                    }
                    None => self.osd("Couldn't understand that time or frame", cx),
                }
            }
            "volume" => self.finish_volume_edit(true, window, cx),
            "picture_value" => self.finish_picture_edit(true, window, cx),
            // Enter in a subtitle font field commits it without closing Preferences.
            "sub_font_family" => {
                // Valid values were already applied by on_input_changed.
                cx.notify();
            }
            "playlist_filter" if self.searching_all(cx) => self.go_to_all_search_hit(window, cx),
            // As in the wider searches: to the item chosen, in the whole
            // playlist (the filter closed), nothing started.
            "playlist_filter" => self.go_to_filtered_item(window, cx),
            "collection_filter" if self.searching_all_collections(cx) => {
                self.open_collections_search_hit(window, cx);
                cx.notify();
            }
            "collection_filter" => {
                // As Enter in the list: the playlist selected (or the first found).
                window.focus(&self.collection_panel.focus);
                self.collection_key("enter", window, cx);
                cx.notify();
            }
            "playlist_switch" => self.combo_submit(window, cx),
            "trash_restore_name" => {
                window.focus(&self.focus);
                self.restore_trash_to_collection(cx);
            }
            "trash_filter" => {
                window.focus(&self.focus);
                cx.notify();
            }
            "shortcut_search" => {}
            _ => self.close_dialog(window, cx),
        }
    }

    pub fn on_input_changed(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let text = self.inputs.get(key).map(|i| i.read(cx).text()).unwrap_or_default();
        if self.period_input_changed(key, &text, cx) {
            return;
        }
        match key {
            "collection_filter" => {
                // Keep the selected playlist and its browse cache while it still matches.
                // The collection renderer chooses a replacement only if it is filtered out.
                self.collection_panel.scroll.0.borrow().base_handle.set_offset(gpui::Point::default());
                cx.notify();
                return;
            }
            "playlist_filter" => {
                self.pl_scroll.0.borrow().base_handle.set_offset(gpui::Point::default());
                self.playlist_previews.hover = None;
                self.refresh_playlist_hover(cx);
                cx.notify();
                return;
            }
            "playlist_switch" => {
                if let Some(menu) = self.menu.as_mut()
                    && let Some(combo) = menu.playlist_switch.as_mut()
                {
                    combo.filter(&text);
                    menu.scroll(0).set_offset(gpui::Point::default());
                }
                cx.notify();
                return;
            }
            "trash_filter" => {
                self.trash_purge_confirmation = None;
                self.modal_scroll.set_offset(gpui::Point::default());
                cx.notify();
                return;
            }
            "shortcut_search" => {
                self.modal_scroll.set_offset(gpui::Point::default());
                cx.notify();
                return;
            }
            "schedule_separator" | "schedule_clock" => {
                cx.notify();
                return;
            }
            "backdrop_color" => {
                if let Some(c) = crate::engine::parse_hex_color(&text)
                    && c != self.settings.backdrop_color
                {
                    self.settings.backdrop_color = c;
                    if matches!(self.settings.backdrop, crate::engine::Backdrop::Color(_)) {
                        self.settings.backdrop = crate::engine::Backdrop::Color(c);
                    }
                    self.apply_settings(cx);
                    self.backdrop_changed();
                }
                cx.notify();
                return;
            }
            "audio_langs" => self.settings.audio_langs = text,
            "sub_langs" => self.settings.sub_langs = text,
            "sub_charset" => self.settings.sub_charset = text,
            "sub_font_family" => {
                // An incomplete name is only a draft: don't replace the active font
                // or write settings.json on every keystroke.
                let family = text.trim();
                // An empty field explicitly selects the default subtitle font.
                // Only complete installed family names (or empty input) are saved.
                if (family.is_empty() || super::render::installed_subtitle_font(family, cx))
                    && self.settings.sub_font_family != family
                {
                    self.settings.sub_font_family = family.to_owned();
                    self.settings.sub_font_weight =
                        super::render::subtitle_weight_supported(family, self.settings.sub_font_weight);
                    self.apply_settings(cx);
                } else {
                    // Refresh the inline validation message without saving.
                    cx.notify();
                }
                return;
            }
            _ => return,
        }
        self.player.set_config(self.engine_config());
    }

    // ───────────────────────── building blocks ─────────────────────────

    pub(super) fn modal(
        &self,
        title: &str,
        width: f32,
        body: AnyElement,
        footer: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.modal_impl(title, width, body, footer, false, cx)
    }

    /// A modal with a category list on the left and that category's options on
    /// the right. The two columns scroll independently: GPUI scrolls every
    /// scroll container under the pointer at once, so the body must not sit
    /// inside the modal's own scroll area.
    fn tabbed_modal(
        &self,
        title: &str,
        width: f32,
        (height, resizable): (f32, bool),
        (names, current, make): (&[&str], usize, fn(usize) -> Dialog),
        content: gpui::Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pane = div()
            .relative()
            .flex_1()
            .min_w_0()
            .flex()
            .child(
                div()
                    .id(SharedString::from(format!("{title}-options")))
                    .flex_1()
                    .min_w_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.options_scroll)
                    .child(content),
            )
            .child(scrollbar("options-bar", &self.options_scroll, self.theme))
            .into_any_element();
        self.tabbed_pane(title, width, (height, resizable), (names, current, make), pane, cx)
    }

    /// A tabbed modal whose right-hand side lays itself out (and scrolls
    /// whatever part of it should scroll).
    fn tabbed_pane(
        &self,
        title: &str,
        width: f32,
        (height, resizable): (f32, bool),
        (names, current, make): (&[&str], usize, fn(usize) -> Dialog),
        pane: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let body = div()
            .relative()
            .flex()
            .h(px(height))
            .min_h_0()
            .child(self.tabs(names, current, make, cx))
            .child(pane)
            // Its bottom edge sets its height (kept), the dialog centred.
            .when(resizable, |d| {
                d.child(
                    div()
                        .id("modal-resize")
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(6.))
                        .cursor(gpui::CursorStyle::ResizeUpDown)
                        .hover(|s| s.bg(t.accent.opacity(0.35)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                this.modal_resize = Some((f32::from(ev.position.y), height));
                                cx.stop_propagation();
                            }),
                        ),
                )
            })
            .into_any_element();
        self.modal_impl(title, width, body, None, true, cx)
    }

    /// A resizable dialog's edges and corners, over its border: held, each
    /// follows the pointer (`modal_corner`).
    fn modal_size_handles(&self, size: (f32, f32), cx: &mut Context<Self>) -> Vec<gpui::Stateful<gpui::Div>> {
        use gpui::CursorStyle as C;
        const EDGE: f32 = 6.;
        const CORNER: f32 = 14.;
        let size = (size.0.max(480.), size.1.max(300.));
        let handles: [(&str, (f32, f32), C); 8] = [
            ("n", (0., -1.), C::ResizeUpDown),
            ("s", (0., 1.), C::ResizeUpDown),
            ("w", (-1., 0.), C::ResizeLeftRight),
            ("e", (1., 0.), C::ResizeLeftRight),
            ("nw", (-1., -1.), C::ResizeUpLeftDownRight),
            ("se", (1., 1.), C::ResizeUpLeftDownRight),
            ("ne", (1., -1.), C::ResizeUpRightDownLeft),
            ("sw", (-1., 1.), C::ResizeUpRightDownLeft),
        ];
        handles
            .into_iter()
            .map(|(name, dir, cursor)| {
                let mut d = div().id(SharedString::from(format!("modal-size-{name}"))).absolute().cursor(cursor);
                d = match dir {
                    (0., y) => {
                        let d = d.left(px(CORNER)).right(px(CORNER)).h(px(EDGE));
                        if y < 0. { d.top_0() } else { d.bottom_0() }
                    }
                    (x, 0.) => {
                        let d = d.top(px(CORNER)).bottom(px(CORNER)).w(px(EDGE));
                        if x < 0. { d.left_0() } else { d.right_0() }
                    }
                    (x, y) => {
                        let d = d.size(px(CORNER));
                        let d = if x < 0. { d.left_0() } else { d.right_0() };
                        if y < 0. { d.top_0() } else { d.bottom_0() }
                    }
                };
                d.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        this.modal_corner = Some(super::player::ModalSizing {
                            start: ev.position,
                            size,
                            offset: this.modal_offset,
                            dir,
                        });
                        cx.stop_propagation();
                    }),
                )
            })
            .collect()
    }

    /// `self_scrolling`: the body handles its own scrolling, and shrinks to fit
    /// instead of the modal scrolling it as a whole.
    fn modal_impl(
        &self,
        title: &str,
        width: f32,
        body: AnyElement,
        footer: Option<AnyElement>,
        self_scrolling: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let (offset_x, offset_y) = self.modal_offset;
        let bounds_cell = self.modal_bounds.clone();
        let moving = self.modal_drag_origin.is_some();
        deferred(
            div()
                .id("modal-backdrop")
                .absolute()
                .inset_0()
                // Effects & Filters leaves the picture as it is (its
                // audio, speed and delays are heard against it).
                .when(!matches!(self.dialog, Some(Dialog::Effects(_))), |d| d.bg(t.backdrop))
                .flex()
                .items_center()
                .justify_center()
                // Nothing behind a dialog reacts to the mouse: no hover,
                // tooltips, right-click menus or wheel.
                .occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, w, cx| this.close_dialog(w, cx)))
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                    if this.handle_drag_move(ev, window, cx) {
                        cx.stop_propagation();
                        return;
                    }
                    if let Some(sizing) = this.modal_corner {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            this.modal_corner = None;
                            this.settings.save();
                            return;
                        }
                        // The edge held follows the pointer; the one across
                        // stays (the dialog is centred: it moves half the
                        // change that way).
                        let view = window.viewport_size();
                        let most_w = (f32::from(view.width) * 0.95).max(480.);
                        let most_h = (f32::from(view.height) * 0.9 - 120.).max(300.);
                        let ((w0, h0), (sx, sy)) = (sizing.size, sizing.dir);
                        let w = (w0 + sx * f32::from(ev.position.x - sizing.start.x)).clamp(480., most_w).round();
                        let h = (h0 + sy * f32::from(ev.position.y - sizing.start.y)).clamp(300., most_h).round();
                        this.settings.background_tasks_size = (w, h);
                        this.modal_offset =
                            (sizing.offset.0 + sx * (w - w0) / 2., sizing.offset.1 + sy * (h - h0) / 2.);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if let Some((start, from)) = this.modal_resize {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            this.modal_resize = None;
                            this.settings.save();
                            return;
                        }
                        // Centred: the edge moves half as far as the height.
                        let most = (f32::from(window.viewport_size().height) * 0.9 - 60.).max(360.);
                        let height = (from + 2. * (f32::from(ev.position.y) - start)).clamp(360., most);
                        this.settings.preferences_height = height.round();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    let Some(ModalDragOrigin { start, initial, limits: (min_x, max_x, min_y, max_y) }) =
                        this.modal_drag_origin
                    else {
                        return;
                    };
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.modal_drag_origin = None;
                        return;
                    }
                    // The bounds are snapshotted at mouse-down. Using the live,
                    // moved bounds here creates a feedback loop near the edges.
                    let dx = f32::from(ev.position.x - start.x);
                    let dy = f32::from(ev.position.y - start.y);
                    this.modal_offset = ((initial.0 + dx).clamp(min_x, max_x), (initial.1 + dy).clamp(min_y, max_y));
                    cx.notify();
                    cx.stop_propagation();
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        if this.drag.is_some() {
                            this.end_drag(window, cx);
                            cx.stop_propagation();
                        }
                        this.modal_drag_origin = None;
                        if this.modal_resize.take().is_some() || this.modal_corner.take().is_some() {
                            this.settings.save();
                        }
                    }),
                )
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .id("modal")
                        .relative()
                        .left(px(offset_x))
                        .top(px(offset_y))
                        .w(px(width))
                        .max_w(relative(0.95))
                        .max_h(relative(0.9))
                        .flex()
                        .flex_col()
                        .bg(t.surface)
                        .text_color(t.text)
                        .rounded(px(12.))
                        .border_1()
                        .border_color(t.border)
                        .shadow_lg()
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    bounds_cell.set(bounds);
                                    bounds
                                },
                                // Wherever the pointer gets to while it holds the dialog.
                                move |_, _, window, _| {
                                    if moving {
                                        window.set_window_cursor_style(gpui::CursorStyle::ClosedHand);
                                    }
                                },
                            )
                            .absolute()
                            .size_full(),
                        )
                        .child(
                            div()
                                .id("modal-titlebar")
                                .flex()
                                .items_center()
                                .h(px(46.))
                                .cursor(gpui::CursorStyle::OpenHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                        let bounds = this.modal_bounds.get();
                                        let viewport = window.viewport_size();
                                        let center_x = f32::from(bounds.origin.x) - this.modal_offset.0;
                                        let center_y = f32::from(bounds.origin.y) - this.modal_offset.1;
                                        let limit_x =
                                            f32::from(viewport.width) - center_x - f32::from(bounds.size.width);
                                        let limit_y =
                                            f32::from(viewport.height) - center_y - f32::from(bounds.size.height);
                                        let limits = (
                                            (-center_x).min(limit_x),
                                            (-center_x).max(limit_x),
                                            (-center_y).min(limit_y),
                                            (-center_y).max(limit_y),
                                        );
                                        this.modal_drag_origin = Some(ModalDragOrigin {
                                            start: ev.position,
                                            initial: this.modal_offset,
                                            limits,
                                        });
                                        cx.stop_propagation();
                                    }),
                                )
                                .px_4()
                                .border_b_1()
                                .border_color(t.border)
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(px(15.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(title.to_string()),
                                )
                                .child(self.icon_button(
                                    "modal-close",
                                    Icon::WindowClose,
                                    "Close (Esc)",
                                    t,
                                    |this, _, w, cx| this.close_dialog(w, cx),
                                    cx,
                                )),
                        )
                        .child(if self_scrolling {
                            div().id("modal-body").flex_1().min_h_0().flex().flex_col().child(body).into_any_element()
                        } else {
                            div()
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .id("modal-body")
                                        .flex_1()
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .track_scroll(&self.modal_scroll)
                                        .child(body),
                                )
                                .child(scrollbar("modal-bar", &self.modal_scroll, t))
                                .into_any_element()
                        })
                        .when_some(footer, |d, f| {
                            d.child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap_2()
                                    .px_4()
                                    .py_3()
                                    .border_t_1()
                                    .border_color(t.border)
                                    .child(f),
                            )
                        })
                        .when(
                            self.dialog == Some(Dialog::BackgroundTasks) && self.background_cancel_confirmation,
                            |d| d.child(self.background_cancel_overlay(cx)),
                        )
                        .when(self.dialog == Some(Dialog::BackgroundTasks), |d| {
                            d.children(self.modal_size_handles(self.settings.background_tasks_size, cx))
                        }),
                ),
        )
        .with_priority(
            if matches!(self.dialog, Some(Dialog::NamePlaylist(true) | Dialog::RenameInactivePlaylist(_)))
                && self.menu.as_ref().is_some_and(|menu| menu.playlist_management.is_some())
            {
                15
            } else {
                5
            },
        )
        .into_any_element()
    }

    pub(super) fn section(&self, title: &str) -> AnyElement {
        div()
            .pt_4()
            .pb_1()
            .text_size(px(11.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(self.theme.accent)
            .child(title.to_uppercase())
            .into_any_element()
    }

    pub(super) fn row(&self, label: &str, desc: Option<&str>, control: AnyElement) -> AnyElement {
        self.aligned_row(label, desc, control, false)
    }

    fn aligned_row(&self, label: &str, desc: Option<&str>, control: AnyElement, top: bool) -> AnyElement {
        self.option_row(label, desc, control, top, true, false)
    }

    /// A settings row. A disabled row keeps its layout and is only dimmed;
    /// a nested row is indented under the option it depends on.
    fn option_row(
        &self,
        label: &str,
        desc: Option<&str>,
        control: AnyElement,
        top: bool,
        enabled: bool,
        nested: bool,
    ) -> AnyElement {
        let t = self.theme;
        // No explicit width: a percentage width turns off the column's stretch,
        // and inside the scroll area it can resolve to the content width.
        div()
            .flex()
            .when(top, |d| d.items_start())
            .when(!top, |d| d.items_center())
            .gap_4()
            .py_2()
            .when(nested, |d| d.pl_5())
            .border_b_1()
            .border_color(t.border.opacity(0.5))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .when(!enabled, |d| d.opacity(0.45))
                    .child(div().text_size(px(13.)).child(label.to_string()))
                    .when_some(desc, |d, s| {
                        d.child(div().text_size(px(11.)).text_color(t.text_dim).child(s.to_string()))
                    }),
            )
            .child(div().flex_none().when(!enabled, |d| d.opacity(0.45)).child(control))
            .into_any_element()
    }

    pub(super) fn toggle(
        &self,
        id: impl Into<SharedString>,
        on: bool,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        div()
            .id(id.into())
            .w(px(40.))
            .h(px(22.))
            .rounded_full()
            .p(px(3.))
            .flex()
            .cursor_pointer()
            .bg(if on { t.accent } else { t.track })
            .when(on, |d| d.justify_end())
            .child(div().size(px(16.)).rounded_full().bg(gpui::white()).shadow_sm())
            .on_click(cx.listener(move |this, _, _, cx| {
                f(this, cx);
                this.apply_settings(cx);
            }))
            .into_any_element()
    }

    /// A toggle row with a small button right after its label.
    #[allow(clippy::too_many_arguments)]
    fn row_with_extra(
        &self,
        label: &str,
        desc: Option<&str>,
        extra: AnyElement,
        id: &str,
        on: bool,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        div()
            .flex()
            .items_center()
            .gap_4()
            .py_2()
            .border_b_1()
            .border_color(t.border.opacity(0.5))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().text_size(px(13.)).child(label.to_string()))
                            .child(extra),
                    )
                    .when_some(desc, |d, s| {
                        d.child(div().text_size(px(11.)).text_color(t.text_dim).child(s.to_string()))
                    }),
            )
            .child(div().flex_none().child(self.toggle(format!("tg-{id}"), on, f, cx)))
            .into_any_element()
    }

    pub(super) fn toggle_row(
        &self,
        id: &str,
        label: &str,
        desc: Option<&str>,
        on: bool,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.row(label, desc, self.toggle(format!("tg-{id}"), on, f, cx))
    }

    /// A switch that can be disabled (it then shows the stored value but
    /// doesn't react) and nested under the option it depends on.
    #[allow(clippy::too_many_arguments)]
    fn option_toggle(
        &self,
        id: &str,
        label: &str,
        desc: &str,
        on: bool,
        enabled: bool,
        nested: bool,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let control = if enabled {
            self.toggle(format!("tg-{id}"), on, f, cx)
        } else {
            let t = self.theme;
            div()
                .w(px(40.))
                .h(px(22.))
                .rounded_full()
                .p(px(3.))
                .flex()
                .bg(if on { t.accent } else { t.track })
                .when(on, |d| d.justify_end())
                .child(div().size(px(16.)).rounded_full().bg(gpui::white()).shadow_sm())
                .into_any_element()
        };
        self.option_row(label, Some(desc), control, false, enabled, nested)
    }

    #[allow(clippy::too_many_arguments)]
    fn option_choice<T: Clone + PartialEq + 'static>(
        &self,
        id: &str,
        label: &str,
        desc: &str,
        options: Vec<(String, T)>,
        current: T,
        enabled: bool,
        f: impl Fn(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let control = if enabled {
            self.choice(id, options, current, f, cx)
        } else {
            let text = options.iter().find(|(_, v)| *v == current).map(|(l, _)| l.clone()).unwrap_or_default();
            div().text_size(px(13.)).child(text).into_any_element()
        };
        self.option_row(label, Some(desc), control, false, enabled, false)
    }

    fn thumbnail_display_mut(
        &mut self,
        timeline: bool,
        fullscreen: bool,
    ) -> &mut crate::settings::ThumbnailDisplaySettings {
        if timeline {
            self.settings.timeline_hover_display_mut(fullscreen)
        } else {
            &mut self.settings.playlist_side_display
        }
    }

    fn thumbnail_display_rows(&self, timeline: bool, fullscreen: bool, cx: &mut Context<Self>) -> AnyElement {
        use crate::settings::{ThumbnailDisplayMode, ThumbnailDisplaySize};
        let current = if timeline {
            self.settings.timeline_hover_display_settings(fullscreen)
        } else {
            self.settings.playlist_side_display
        };
        let prefix = if timeline && fullscreen {
            "timeline-fullscreen-hover-display"
        } else if timeline {
            "timeline-hover-display"
        } else {
            "playlist-side-display"
        };
        let mut rows = div().flex().flex_col();
        if timeline && fullscreen {
            let inherit = self.settings.timeline_fullscreen_hover_display.is_none();
            rows = rows.child(self.row(
                "Preview size settings",
                Some("Use the windowed display mode, size and scale, or configure fullscreen separately."),
                self.choice_impl(
                    "timeline-fullscreen-hover-display-inherit",
                    vec![("Same as in a window".into(), true), ("Independent".into(), false)],
                    inherit,
                    |t, v, cx| {
                        t.settings.set_timeline_hover_display_inherit(v);
                        t.settings.save();
                        cx.notify();
                    },
                    false,
                    cx,
                ),
            ));
            if inherit {
                return rows.into_any_element();
            }
        }
        let fixed = current.mode == ThumbnailDisplayMode::Fixed;
        let sizes = vec![
            ("Small (160 x 90)".into(), ThumbnailDisplaySize::Small),
            ("Medium (240 x 135)".into(), ThumbnailDisplaySize::Medium),
            ("Large (320 x 180)".into(), ThumbnailDisplaySize::Large),
            ("Extra large (480 x 270)".into(), ThumbnailDisplaySize::ExtraLarge),
        ];
        let mut scales: Vec<u32> = (50..=200).step_by(25).collect();
        if !scales.contains(&current.scale_percent()) {
            scales.push(current.scale_percent());
            scales.sort_unstable();
        }
        let scale_options = scales.into_iter().map(|n| (format!("{n}%"), n)).collect();
        let size_control = if fixed {
            self.choice_impl(
                &format!("{prefix}-size"),
                sizes,
                current.size,
                move |t, v, cx| {
                    t.thumbnail_display_mut(timeline, fullscreen).size = v;
                    t.settings.save();
                    cx.notify();
                },
                false,
                cx,
            )
        } else {
            let (w, h) = current.size.dimensions();
            div().text_size(px(13.)).child(format!("{w:.0} x {h:.0}")).into_any_element()
        };
        rows.child(self.row(
            "Display mode",
            Some("Fixed uses the selected display size. Native uses the cached image dimensions."),
            self.choice_impl(
                &format!("{prefix}-mode"),
                vec![("Fixed".into(), ThumbnailDisplayMode::Fixed), ("Native".into(), ThumbnailDisplayMode::Native)],
                current.mode,
                move |t, v, cx| {
                    t.thumbnail_display_mut(timeline, fullscreen).mode = v;
                    t.settings.save();
                    cx.notify();
                },
                false,
                cx,
            ),
        ))
        .child(self.option_row(
            "Display size",
            Some("Bounding box in logical pixels, before scaling. The image keeps its aspect ratio."),
            size_control,
            false,
            fixed,
            false,
        ))
        .child(self.row(
            "Display scale",
            Some("Scale the preview in either mode. The preview fits the available space."),
            self.choice_impl(
                &format!("{prefix}-scale"),
                scale_options,
                current.scale_percent(),
                move |t, v, cx| {
                    t.thumbnail_display_mut(timeline, fullscreen).scale_percent = v;
                    t.settings.save();
                    cx.notify();
                },
                false,
                cx,
            ),
        ))
        .into_any_element()
    }

    fn timeline_visualization_row(&self, fullscreen: bool, cx: &mut Context<Self>) -> AnyElement {
        use super::timeline_settings::{BARCODES, MAIN};
        let s = &self.settings;
        let mut cards = div().w(px(300.)).flex().flex_col().gap_2();
        if fullscreen {
            cards = cards.child(self.toggle_row(
                "thumb-fs-mode-inherit",
                "Same as in a window",
                None,
                s.timeline_fullscreen_visualization.is_none(),
                |t, _| {
                    t.settings.timeline_fullscreen_visualization =
                        if t.settings.timeline_fullscreen_visualization.is_none() {
                            Some(t.settings.timeline_visualization(false))
                        } else {
                            None
                        }
                },
                cx,
            ));
        }
        let control = cards
            .child(self.timeline_cards(&MAIN, fullscreen, cx))
            .child(self.timeline_bitrate_controls(cx))
            .child(self.timeline_barcode_controls(cx))
            .child(self.timeline_cards(&BARCODES, fullscreen, cx))
            .into_any_element();
        self.aligned_row(
            "Visualization type",
            Some("Choose the visual representation of the media above the seekbar."),
            control,
            true,
        )
    }

    fn visualization_number_row(&self, fullscreen: bool, height: bool, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.settings;
        let current = if height { s.visualization_height(fullscreen) } else { s.visualization_opacity(fullscreen) };
        let (min, max) = if height { (12, 96) } else { (50, 100) };
        let id = if height {
            "thumb-fs-height"
        } else if fullscreen {
            "thumb-fs-opacity"
        } else {
            "thumb-opacity"
        };
        let label = if height { "Visualization height" } else { "Visualization opacity" };
        let desc = if height {
            "Height of the visualization in logical pixels."
        } else {
            "Transparency of the visualization (100% is opaque)."
        };
        let mut control = div().flex().flex_col().w(px(190.)).gap_1();
        if fullscreen {
            let inherited =
                if height { s.timeline_fullscreen_height.is_none() } else { s.timeline_fullscreen_opacity.is_none() };
            control = control.child(
                div().flex().items_center().justify_between().text_size(px(11.)).child("Same as in a window").child(
                    self.toggle(
                        format!("{id}-inherit"),
                        inherited,
                        move |t, _| {
                            if height {
                                t.settings.timeline_fullscreen_height =
                                    if inherited { Some(t.settings.visualization_height(false)) } else { None };
                            } else {
                                t.settings.timeline_fullscreen_opacity =
                                    if inherited { Some(t.settings.visualization_opacity(false)) } else { None };
                            }
                        },
                        cx,
                    ),
                ),
            );
        }
        control = control.child(div().text_size(px(12.)).child(if height {
            format!("{current} px")
        } else {
            format!("{current}%")
        }));
        if s.visualization_enabled(fullscreen) {
            control = control.child(self.slider(
                id,
                (current - min) as f32 / (max - min) as f32,
                false,
                self.theme,
                move |t, f, _, _| {
                    let n = min + (f * (max - min) as f32).round() as u32;
                    match (fullscreen, height) {
                        (true, true) => t.settings.timeline_fullscreen_height = Some(n),
                        (true, false) => t.settings.timeline_fullscreen_opacity = Some(n),
                        (false, false) => t.settings.timeline_opacity = n,
                        (false, true) => {}
                    }
                },
                cx,
            ));
        }
        self.option_row(
            label,
            Some(desc),
            control.into_any_element(),
            false,
            s.visualization_enabled(fullscreen),
            false,
        )
    }

    fn thumbnail_height_row(&self, minimum: bool, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.settings;
        let max = s.timeline_filmstrip_height.clamp(12, 96);
        let min = s.timeline_filmstrip_min_height.clamp(12, max);
        let (label, current, limit, enabled) = if minimum {
            ("Minimum visualization height", min, max, s.visualization_enabled(false) && s.timeline_adaptive)
        } else {
            ("Visualization height", max, 96, s.visualization_enabled(false))
        };
        let mut control = div().w(px(190.)).child(div().text_size(px(12.)).child(format!("{current} px")));
        if enabled && limit > 12 {
            control = control.child(self.slider(
                if minimum { "thumb-min-height" } else { "thumb-height" },
                (current - 12) as f32 / (limit - 12) as f32,
                false,
                self.theme,
                move |t, f, _, _| {
                    let n = 12 + (f * (limit - 12) as f32).round() as u32;
                    if minimum {
                        t.settings.timeline_filmstrip_min_height = n;
                    } else {
                        t.settings.timeline_filmstrip_height = n;
                        t.settings.timeline_filmstrip_min_height = t.settings.timeline_filmstrip_min_height.min(n);
                    }
                },
                cx,
            ));
        }
        let desc = if minimum {
            "Smallest height the visualization shrinks to in narrow windows."
        } else {
            "Height of the visualization in logical pixels."
        };
        self.option_row(label, Some(desc), control.into_any_element(), false, enabled, minimum)
    }

    /// Settings rows for enlarging video: the upscaler, and the options of
    /// the chosen one.
    fn upscaling_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let s = &self.settings;
        let gpu = engine::gpu_upscaling_available();
        let options: Vec<(String, Upscaler)> =
            Upscaler::ALL.into_iter().filter(|u| gpu || !u.needs_libplacebo()).map(|u| (u.label().into(), u)).collect();
        let desc = if gpu {
            "For pictures smaller than the window. All but the first three run on the GPU through libplacebo (Vulkan)"
        } else {
            "GPU upscalers and shaders need FFmpeg built with libplacebo"
        };
        let mut rows = vec![self.row(
            "Upscaling",
            Some(desc),
            self.choice("upscale", options, s.upscaler, |t, v, _| t.settings.upscaler = v, cx),
        )];
        if !gpu || !s.upscaler.needs_libplacebo() {
            return rows;
        }
        match s.upscaler {
            Upscaler::Anime4K => {
                let modes = Anime4KMode::ALL
                    .into_iter()
                    .map(|m| {
                        let what = match m {
                            Anime4KMode::A => "blurry, 1080p sources",
                            Anime4KMode::B => "720p, aliasing or ringing",
                            Anime4KMode::C => "480p and SD",
                            Anime4KMode::AA => "stronger A",
                            Anime4KMode::BB => "stronger B",
                            Anime4KMode::CA => "C, then A",
                        };
                        (format!("{} ({what})", m.name()), m)
                    })
                    .collect();
                rows.push(self.row(
                    "Anime4K mode",
                    Some("Try A first; pick whichever looks best for the show"),
                    self.choice("a4kmode", modes, s.anime4k_mode, |t, v, _| t.settings.anime4k_mode = v, cx),
                ));
                rows.push(self.row(
                    "Anime4K quality",
                    Some("Fast suits laptops and integrated graphics"),
                    self.choice(
                        "a4kq",
                        vec![("High".into(), Anime4KQuality::High), ("Fast".into(), Anime4KQuality::Fast)],
                        s.anime4k_quality,
                        |t, v, _| t.settings.anime4k_quality = v,
                        cx,
                    ),
                ));
            }
            Upscaler::CustomShader => {
                let file = s.custom_shader.as_ref().map(|p| p.display().to_string());
                rows.push(
                    self.row(
                        "Shader file",
                        Some(
                            file.as_deref()
                                .unwrap_or("An mpv-style .glsl or .hook file (FSRCNNX, NNEDI3, SSimSuperRes, ...)"),
                        ),
                        self.text_button(
                            "shaderfile",
                            "Choose…",
                            false,
                            |_this, _, w, cx| {
                                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: true,
                                    directories: false,
                                    multiple: false,
                                    prompt: Some("Choose".into()),
                                });
                                cx.spawn_in(w, async move |this, cx| {
                                    if let Ok(Ok(Some(p))) = rx.await
                                        && let Some(p) = p.into_iter().next()
                                    {
                                        let _ = this.update(cx, |v, cx| {
                                            v.settings.custom_shader = Some(p);
                                            v.apply_settings(cx);
                                        });
                                    }
                                })
                                .detach();
                            },
                            cx,
                        )
                        .into_any_element(),
                    ),
                );
            }
            _ => {}
        }
        rows.push(self.toggle_row(
            "krig",
            "Better chroma (KrigBilateral)",
            Some("Sharper color edges, using the brightness detail"),
            s.shader_chroma,
            |t, _| t.settings.shader_chroma = !t.settings.shader_chroma,
            cx,
        ));
        rows.push(self.toggle_row(
            "cas",
            "Sharpen (AMD CAS)",
            Some("Contrast-adaptive sharpening after upscaling"),
            s.shader_sharpen,
            |t, _| t.settings.shader_sharpen = !t.settings.shader_sharpen,
            cx,
        ));
        rows
    }

    /// A dropdown button; choosing an option calls `f(index)`.
    /// The hardware decoding interface and GPU to use (more than one to
    /// choose from), each automatic by default.
    fn hw_choice_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use crate::engine::gpu::{self, HwApi};
        let s = &self.settings;
        let mut rows = Vec::new();
        let apis = HwApi::platform();
        if apis.len() > 1 {
            let options = std::iter::once(("Automatic".to_owned(), None))
                .chain(apis.iter().map(|a| (a.label().to_owned(), Some(*a))))
                .collect();
            rows.push(self.row(
                "Decoding interface",
                Some("Automatic tries the best one for your GPU first; if the chosen one can't decode a video, the others are tried, then software"),
                self.choice(
                    "hw-api",
                    options,
                    s.hw_api,
                    |t, v, cx| {
                        t.settings.hw_api = v;
                        t.apply_settings(cx);
                        t.reload_current(cx);
                    },
                    cx,
                ),
            ));
        }
        let gpus = gpu::list();
        if gpus.len() > 1 || s.hw_gpu.is_some() {
            let options = std::iter::once(("Automatic".to_owned(), None))
                .chain(gpus.iter().map(|g| (g.name.clone(), Some(g.id.clone()))))
                .collect();
            rows.push(self.row(
                "GPU",
                Some("The graphics card that decodes; one without the chosen interface uses its default card"),
                self.choice(
                    "hw-gpu",
                    options,
                    s.hw_gpu.clone(),
                    |t, v, cx| {
                        t.settings.hw_gpu = v;
                        t.apply_settings(cx);
                        t.reload_current(cx);
                    },
                    cx,
                ),
            ));
        }
        let options = [
            ("Same as playback".to_owned(), gpu::ThumbnailDecoding::Playback),
            ("Software".to_owned(), gpu::ThumbnailDecoding::Software),
        ]
        .into_iter()
        .chain(
            gpus.iter().filter(|_| gpus.len() > 1).map(|g| (g.name.clone(), gpu::ThumbnailDecoding::Gpu(g.id.clone()))),
        )
        .collect();
        rows.push(self.row(
            "Thumbnail decoding",
            Some("Where playlist pictures and filmstrips are decoded; another GPU than playback's makes them without slowing playback"),
            self.choice(
                "thumb-hw",
                options,
                s.thumbnail_decoding.clone(),
                |t, v, cx| {
                    t.settings.thumbnail_decoding = v;
                    t.apply_settings(cx);
                },
                cx,
            ),
        ));
        rows
    }

    pub(super) fn choice<T: Clone + PartialEq + 'static>(
        &self,
        id: &str,
        options: Vec<(String, T)>,
        current: T,
        f: impl Fn(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.choice_impl(id, options, current, f, true, cx)
    }

    fn choice_impl<T: Clone + PartialEq + 'static>(
        &self,
        id: &str,
        options: Vec<(String, T)>,
        current: T,
        f: impl Fn(&mut Self, T, &mut Context<Self>) + 'static,
        global: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = options.iter().find(|(_, v)| *v == current).map(|(l, _)| l.clone()).unwrap_or_else(|| "—".into());
        let f = std::rc::Rc::new(f);
        self.menu_choice(
            id,
            label,
            None,
            move |_| {
                options
                    .iter()
                    .map(|(label, value)| {
                        let (choice, apply) = (value.clone(), f.clone());
                        M::action(label.clone(), move |this, _, cx| {
                            apply(this, choice.clone(), cx);
                            if global {
                                this.apply_settings(cx);
                            }
                        })
                        .selected(*value == current)
                    })
                    .collect()
            },
            cx,
        )
    }

    /// `choice` with a color square before each option (and before the
    /// chosen one's name): (upper half, lower half).
    fn swatch_choice<T: Clone + PartialEq + 'static>(
        &self,
        id: &str,
        options: Vec<(String, T, (u32, u32))>,
        current: T,
        f: impl Fn(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = options.iter().find(|(_, v, _)| *v == current).map(|(l, ..)| l.clone()).unwrap_or_default();
        let f = std::rc::Rc::new(f);
        self.menu_choice(
            id,
            label,
            None,
            move |_| {
                options
                    .iter()
                    .map(|(label, value, (top, bottom))| {
                        let (choice, apply) = (value.clone(), f.clone());
                        M::action(label.clone(), move |this, _, cx| {
                            apply(this, choice.clone(), cx);
                            this.apply_settings(cx);
                        })
                        .selected(*value == current)
                        .swatch(*top, *bottom)
                    })
                    .collect()
            },
            cx,
        )
    }

    pub(super) fn menu_choice(
        &self,
        id: &str,
        label: String,
        leading_icon: Option<Icon>,
        items: impl Fn(&Self) -> Vec<M> + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let leading = leading_icon.map(|leading| icon(leading, px(14.), t.text).into_any_element());
        self.menu_choice_with(id, label, leading, items, cx)
    }

    /// The background chosen for transparent parts: a list with each
    /// one's square before its name (`backdrops`), the same wherever a
    /// background is chosen. `color`: Color's.
    pub(super) fn backdrop_choice(
        &self,
        id: &str,
        current: crate::engine::Backdrop,
        color: u32,
        set: impl Fn(&mut Self, crate::engine::Backdrop, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let swatch = super::backdrops::swatch(current, self.theme).into_any_element();
        let set = std::rc::Rc::new(set);
        self.menu_choice_with(
            id,
            super::backdrops::name(current),
            Some(swatch),
            move |_| {
                super::backdrops::choices(color)
                    .into_iter()
                    .map(|choice| {
                        let set = set.clone();
                        M::action(super::backdrops::name(choice), move |this, _, cx| set(this, choice, cx))
                            .selected(super::backdrops::same(choice, current))
                            .backdrop_swatch(choice)
                    })
                    .collect()
            },
            cx,
        )
    }

    /// `menu_choice` with any element before the label.
    fn menu_choice_with(
        &self,
        id: &str,
        label: String,
        leading: Option<AnyElement>,
        items: impl Fn(&Self) -> Vec<M> + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.menu_choice_width(id, label, leading, 170., items, cx)
    }

    /// `choice` `width` wide (in tables), showing the chosen one as `short`
    /// (the list keeps the full names).
    pub(super) fn narrow_choice<T: Clone + PartialEq + 'static>(
        &self,
        id: &str,
        options: Vec<(String, T)>,
        current: T,
        (short, width): (String, f32),
        f: impl Fn(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let f = std::rc::Rc::new(f);
        self.menu_choice_width(
            id,
            short,
            None,
            width,
            move |_| {
                options
                    .iter()
                    .map(|(label, value)| {
                        let (choice, apply) = (value.clone(), f.clone());
                        M::action(label.clone(), move |this, _, cx| {
                            apply(this, choice.clone(), cx);
                            this.apply_settings(cx);
                        })
                        .selected(*value == current)
                    })
                    .collect()
            },
            cx,
        )
    }

    fn menu_choice_width(
        &self,
        id: &str,
        label: String,
        leading: Option<AnyElement>,
        width: f32,
        items: impl Fn(&Self) -> Vec<M> + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let anchor = std::rc::Rc::new(std::cell::Cell::new(gpui::point(px(0.), px(0.))));
        let click_anchor = anchor.clone();
        div()
            .id(SharedString::from(format!("ch-{id}")))
            .relative()
            .when(width >= 170., |d| d.min_w(px(width)))
            .when(width < 170., |d| d.flex_none().w(px(width)))
            .h(px(30.))
            .px_3()
            .gap_2()
            .flex()
            .items_center()
            .rounded(px(7.))
            .bg(t.surface_alt)
            .border_1()
            .border_color(t.border)
            .cursor_pointer()
            .hover(|s| s.bg(t.hover))
            .children(leading)
            .child(div().flex_1().truncate().text_size(px(13.)).child(label))
            .child(icon(Icon::DropDown, px(12.), t.text_dim))
            .child(
                canvas(move |bounds, _, _| anchor.set(super::menu::below(bounds)), |_, _, _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let items = items(this);
                this.open_menu(items, click_anchor.get(), None, cx);
                cx.stop_propagation();
            }))
            .into_any_element()
    }

    fn stepper(
        &self,
        id: &str,
        text: String,
        f: impl Fn(&mut Self, i32, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let f = std::rc::Rc::new(f);
        let (f1, f2) = (f.clone(), f);
        let btn = |sid: String, label: &'static str| {
            div()
                .id(SharedString::from(sid))
                .size(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .bg(t.surface_alt)
                .border_1()
                .border_color(t.border)
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .child(label)
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(btn(format!("st-{id}-m"), "−").on_click(cx.listener(move |this, _, _, cx| {
                f1(this, -1, cx);
                this.apply_settings(cx);
            })))
            .child(div().min_w(px(70.)).flex().justify_center().text_size(px(13.)).child(text))
            .child(btn(format!("st-{id}-p"), "+").on_click(cx.listener(move |this, _, _, cx| {
                f2(this, 1, cx);
                this.apply_settings(cx);
            })))
            .into_any_element()
    }

    /// Editable font family field with a menu sourced from the cached fontdb catalog.
    /// The arrow shows all fonts when the field holds the selected family.
    /// A partially typed family filters the menu on the next arrow click.
    fn font_family_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let field = self.input_box("sub_font_family");
        let arrow = div()
            .id("subtitle-font-family-menu")
            .size(px(30.))
            .flex_none()
            .rounded(px(7.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface_alt)
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .hover(|d| d.bg(theme.hover))
            .child(icon(Icon::DropDown, px(13.), theme.text_dim))
            .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
                let entered = this.inputs.get("sub_font_family").map(|input| input.read(cx).text()).unwrap_or_default();
                // The input initially contains the selected font, not a search
                // query. On the first click show *all* families. Once the user
                // edits it to an incomplete name, treat that draft as a filter.
                let query = entered.trim();
                let filter = if query.eq_ignore_ascii_case(this.settings.sub_font_family.trim()) { "" } else { query };
                let mut items = vec![
                    M::action(format!("Default ({DEFAULT_SUB_FONT_FAMILY})"), |this, _, cx| {
                        this.select_subtitle_font("", cx)
                    })
                    .selected(this.settings.sub_font_family.is_empty()),
                ];

                // The existing GPUI menu already has a scrolling viewport,
                // so truncating to 80 families made the rest inaccessible.
                let matches = super::render::subtitle_font_families()
                    .iter()
                    .filter(|family| filter.is_empty() || family.to_lowercase().contains(&filter.to_lowercase()));
                for family in matches {
                    let chosen = family.clone();
                    let selected = this.settings.sub_font_family.eq_ignore_ascii_case(family);
                    items.push(
                        M::action(family.clone(), move |this, _, cx| {
                            this.select_subtitle_font(&chosen, cx);
                        })
                        .selected(selected),
                    );
                }
                let pos = ev.position();
                this.open_menu(items, gpui::point(pos.x - px(210.), pos.y + px(12.)), None, cx);
                cx.stop_propagation();
            }));
        div().flex().items_center().gap_1().child(field).child(arrow).into_any_element()
    }

    fn select_subtitle_font(&mut self, family: &str, cx: &mut Context<Self>) {
        if let Some(input) = self.inputs.get("sub_font_family").cloned() {
            // Update the visible field even when the value is unchanged.
            input.update(cx, |input, cx| input.set_text(family.to_owned(), cx));
        }
        if self.settings.sub_font_family != family {
            self.settings.sub_font_family = family.to_owned();
            self.settings.sub_font_weight =
                super::render::subtitle_weight_supported(family, self.settings.sub_font_weight);
            self.apply_settings(cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn input_box(&self, key: &'static str) -> AnyElement {
        self.input_box_width(key, 220.)
    }

    /// The text field `input` as a search field fills its box: a button
    /// inside it at its right end (a backspace key) clears it while it
    /// holds text. Every search field is made so.
    pub(super) fn search_field(
        &self,
        key: &'static str,
        input: gpui::Entity<super::text_input::TextInput>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let t = self.theme;
        let filled = !input.read(cx).text().is_empty();
        let field = input.clone();
        div().flex_1().min_w_0().flex().items_center().gap_1().child(div().flex_1().min_w_0().child(input)).when(
            filled,
            |d| {
                d.child(
                    div()
                        .id(SharedString::from(format!("{key}-clear")))
                        .flex_none()
                        .size(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.hover))
                        .child(super::widgets::icon(Icon::ClearField, px(14.), t.text_dim))
                        .tooltip(super::widgets::tooltip("Clear", t))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            field.update(cx, |i, cx| i.set_text(String::new(), cx));
                            window.focus(&field.focus_handle(cx));
                            this.on_input_changed(key, cx);
                            cx.notify();
                        })),
                )
            },
        )
    }

    /// A text field as wide as its parent.
    pub(super) fn input_box_fill(&self, key: &'static str) -> AnyElement {
        let t = self.theme;
        let Some(e) = self.inputs.get(key).cloned() else { return div().into_any_element() };
        div()
            .flex_1()
            .min_w_0()
            .h(px(30.))
            .px_2()
            .flex()
            .items_center()
            .rounded(px(7.))
            .bg(t.surface_alt)
            .border_1()
            .border_color(t.border)
            .child(e)
            .into_any_element()
    }

    pub(super) fn input_box_sized(&self, key: &'static str, width: f32) -> AnyElement {
        self.input_box_width(key, width)
    }

    fn input_box_width(&self, key: &'static str, width: f32) -> AnyElement {
        let t = self.theme;
        let Some(e) = self.inputs.get(key).cloned() else { return div().into_any_element() };
        div()
            .w(px(width))
            .h(px(30.))
            .px_2()
            .flex()
            .items_center()
            .rounded(px(7.))
            .bg(t.surface_alt)
            .border_1()
            .border_color(t.border)
            .child(e)
            .into_any_element()
    }

    fn tabs(&self, names: &[&str], current: usize, make: fn(usize) -> Dialog, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let mut col = div()
            .id("dialog-tabs")
            .w(px(170.))
            .flex_none()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p_2()
            .bg(t.surface_alt)
            .border_r_1()
            .border_color(t.border);
        for (i, n) in names.iter().enumerate() {
            col = col.child(
                div()
                    .id(SharedString::from(format!("tab-{n}")))
                    .px_3()
                    .h(px(32.))
                    // Keep full height in a short window; the list scrolls instead.
                    .flex_none()
                    .flex()
                    .items_center()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .when(i == current, |d| d.bg(t.accent_soft).text_color(t.accent))
                    .when(i != current, |d| d.hover(|s| s.bg(t.hover)))
                    .child(n.to_string())
                    .on_click(cx.listener(move |this, _, w, cx| this.show_dialog(make(i), w, cx))),
            );
        }
        col.into_any_element()
    }

    // ───────────────────────── dialogs ─────────────────────────

    fn recycle_bin_requests(&self, inbound: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let mut section = div().flex().flex_col().gap_1().child(div().text_size(px(14.)).child(if inbound {
            "Incoming restoration requests"
        } else {
            "Outgoing restoration requests"
        }));
        let mut empty = true;
        for row in self.trash_requests.iter().filter(|row| row.inbound == inbound) {
            empty = false;
            let operation = row.operation;
            let mut line =
                div().flex().items_center().gap_2().border_1().border_color(t.border).rounded(px(7.)).p_2().child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_size(px(13.)).child(row.label.clone()))
                        .child(div().text_size(px(12.)).text_color(t.text_dim).child(row.status.clone())),
                );
            if row.can_cancel && self.playlist_library.writable {
                line = line.child(self.text_button(
                    SharedString::from(format!("trash-request-{inbound}-{operation}")),
                    if inbound { "Reject request" } else { "Request cancellation" },
                    false,
                    move |this, _, _, cx| this.cancel_trash_request(inbound, operation, cx),
                    cx,
                ));
            }
            section = section.child(line);
        }
        if empty && self.trash_request_error.is_none() {
            section = section.child(div().text_size(px(12.)).text_color(t.text_dim).child("No pending requests."));
        }
        section.into_any_element()
    }

    fn recycle_bin_destination(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let target = self.trash_destination.as_ref()?;
        let record = self.trash_records.iter().find(|record| record.id == target.deletion)?;
        // A destination is retained only while a playlist name needs confirmation.
        if target.playlist.is_some() {
            return None;
        }
        let t = self.theme;
        let source = record.playlist().name.clone();
        let mut panel = div()
            .border_1()
            .border_color(t.border)
            .rounded(px(7.))
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_size(px(14.)).child(format!("Restore: {source}")))
            .child(div().text_size(px(13.)).child(format!("Destination collection: {}", target.collection_name)));
        panel = panel.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child("Playlist name:")
                .child(self.input_box_width("trash_restore_name", 300.)),
        );
        panel = panel.child(
            div()
                .text_size(px(12.))
                .text_color(t.text_dim)
                .child("A playlist with the original name already exists. Choose another name."),
        );
        panel = panel.child(
            div()
                .text_size(px(12.))
                .text_color(t.text_dim)
                .child("If the destination is open in another window, restoration is requested automatically."),
        );
        let mut buttons = div().flex().flex_wrap().gap_2();
        if self.playlist_library.writable {
            buttons = buttons.child(self.text_button(
                "trash-cross-restore",
                "Restore",
                true,
                |this, _, w, cx| {
                    w.focus(&this.focus);
                    this.restore_trash_to_collection(cx);
                },
                cx,
            ));
        }
        buttons = buttons.child(self.text_button(
            "trash-cross-restore-cancel",
            "Cancel",
            false,
            |this, _, w, cx| {
                this.trash_destination = None;
                this.trash_message = None;
                w.focus(&this.focus);
                cx.notify();
            },
            cx,
        ));
        Some(panel.child(buttons).into_any_element())
    }

    fn trash_record_selectable(&self, deletion: uuid::Uuid) -> bool {
        self.playlist_library.writable
            && !self.playlist_library.is_temporary()
            && !self.trash_requests.iter().any(|row| !row.inbound && row.deletion == deletion)
    }

    fn trash_selected_batch(&self) -> TrashBatch {
        // Never iterate the hash map to execute restores: the deletion list
        // has a defined (newest-first) order.
        self.trash_records
            .iter()
            .filter_map(|record| {
                self.trash_record_selectable(record.id)
                    .then(|| self.trash_selection.get(&record.id).cloned().map(|selection| (record.id, selection)))
                    .flatten()
            })
            .collect()
    }

    pub(super) fn trash_select_all_visible(&mut self, cx: &mut Context<Self>) {
        if self.dialog != Some(Dialog::RecycleBin) || !self.playlist_library.writable {
            return;
        }
        let filter = self.inputs.get("trash_filter").map(|input| input.read(cx).text()).unwrap_or_default();
        let query = SearchQuery::new(&filter);
        let visible: TrashBatch = self
            .trash_records
            .iter()
            .filter_map(|record| {
                if !self.trash_record_selectable(record.id) {
                    return None;
                }
                trash_visible_selection(record, &query).map(|selection| (record.id, selection))
            })
            .collect();
        for (deletion, selection) in visible {
            self.trash_selection.entry(deletion).and_modify(|old| old.merge(&selection)).or_insert(selection);
        }
        self.trash_purge_confirmation = None;
        cx.notify();
    }

    fn trash_toggle_visible(&mut self, deletion: uuid::Uuid, visible: &TrashSelection, cx: &mut Context<Self>) {
        if !self.trash_record_selectable(deletion) || visible.count() == 0 {
            return;
        }
        let all_selected = self
            .trash_selection
            .get(&deletion)
            .is_some_and(|selected| selected.intersection_count(visible) == visible.count());
        if all_selected {
            if self.trash_selection.get_mut(&deletion).is_some_and(|selected| selected.remove_visible(visible)) {
                self.trash_selection.remove(&deletion);
            }
        } else {
            self.trash_selection
                .entry(deletion)
                .and_modify(|old| old.merge(visible))
                .or_insert_with(|| visible.clone());
        }
        self.trash_purge_confirmation = None;
        cx.notify();
    }

    fn trash_checkbox(
        &self,
        id: SharedString,
        selected: usize,
        total: usize,
        tip: &str,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let mark = if selected == 0 {
            "☐"
        } else if selected == total {
            "☑"
        } else {
            "⊟"
        };
        div()
            .id(id)
            .size(px(26.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|d| d.bg(t.hover))
            .text_size(px(18.))
            .text_color(if selected > 0 { t.accent } else { t.text_dim })
            .child(mark)
            .tooltip(tooltip(tip.to_owned(), t))
            .on_click(cx.listener(on_click))
            .into_any_element()
    }

    fn trash_toolbar_button(
        &self,
        id: &'static str,
        label: &'static str,
        enabled: bool,
        primary: bool,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if enabled {
            self.text_button(id, label, primary, on_click, cx).into_any_element()
        } else {
            div()
                .h(px(30.))
                .px_3()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(7.))
                .border_1()
                .border_color(self.theme.border)
                .text_size(px(13.))
                .text_color(self.theme.text_disabled)
                .child(label)
                .into_any_element()
        }
    }

    fn trash_alternate_actions(
        &self,
        batch: &TrashBatch,
        playlist_label: &str,
        collection_label: &str,
        anchor: std::rc::Rc<std::cell::Cell<gpui::Point<gpui::Pixels>>>,
    ) -> Vec<M> {
        let items_only =
            !batch.is_empty() && batch.iter().all(|(_, selection)| matches!(selection, TrashSelection::Items(_)));
        let playlists_only =
            !batch.is_empty() && batch.iter().all(|(_, selection)| matches!(selection, TrashSelection::Playlist));
        let mut actions = Vec::new();
        if items_only {
            let deletions: std::collections::HashSet<_> = batch.iter().map(|(deletion, _)| *deletion).collect();
            let originals: std::collections::HashSet<_> = self
                .trash_records
                .iter()
                .filter(|record| deletions.contains(&record.id))
                .map(|record| record.playlist().id)
                .collect();
            let has_alternative = self
                .playlist_library
                .playlist_summary_headers(false)
                .iter()
                .any(|playlist| originals.len() > 1 || !originals.contains(&playlist.id));
            if has_alternative {
                let batch = batch.clone();
                let anchor = anchor.clone();
                actions.push(M::action(playlist_label.to_owned(), move |this, w, cx| {
                    this.open_trash_batch_playlist_picker(batch.clone(), None, anchor.get(), w, cx);
                }));
            }
        }
        if (items_only || playlists_only) && self.playlist_library.collection_id().is_some() {
            let batch = batch.clone();
            actions.push(M::action(collection_label.to_owned(), move |this, w, cx| {
                this.open_trash_batch_collection_picker(batch.clone(), anchor.get(), w, cx);
            }));
        }
        actions
    }

    fn open_trash_record_actions(
        &mut self,
        deletion: uuid::Uuid,
        item: Option<playlist::collections::PlaylistItemId>,
        pos: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        use playlist::collections::trash::TrashContent;
        if !self.trash_record_selectable(deletion) {
            return;
        }
        let Some(record) = self.trash_records.iter().find(|record| record.id == deletion) else { return };
        let whole = matches!(&record.content, TrashContent::Playlist { .. });
        let selection = match &record.content {
            TrashContent::Playlist { .. } if item.is_none() => TrashSelection::Playlist,
            TrashContent::Items { removed, .. } => match item {
                Some(id) if removed.contains(&id) => TrashSelection::Items(vec![id]),
                Some(_) => return,
                None => TrashSelection::Items(removed.clone()),
            },
            _ => return,
        };
        let mut actions = Vec::new();
        if whole {
            let name = &record.playlist().name;
            if self.playlist_library.valid_name(name, false) {
                actions.push(
                    M::action("Restore playlist", move |this, _, cx| {
                        this.restore_trash_record(deletion, None, None, true, cx);
                    })
                    .icon(Icon::Reset),
                );
            } else {
                let suggested = self.playlist_library.suggested_name(name);
                actions.push(
                    M::action(format!("Restore as {suggested}"), move |this, _, cx| {
                        this.restore_trash_record_as(deletion, None, None, true, Some(suggested.clone()), cx);
                    })
                    .icon(Icon::Reset),
                );
            }
        } else if self.playlist_library.playlist_index(record.playlist().id).is_some() {
            actions.push(
                M::action(if item.is_some() { "Restore" } else { "Restore all" }, move |this, _, cx| {
                    this.restore_trash_record(deletion, item, None, false, cx);
                })
                .icon(Icon::Reset),
            );
        }
        actions.extend(self.trash_alternate_actions(
            &vec![(deletion, selection.clone())],
            if item.is_some() { "Restore to another playlist…" } else { "Restore all to another playlist…" },
            if whole {
                "Restore playlist to another collection…"
            } else if item.is_some() {
                "Restore to another collection…"
            } else {
                "Restore all to another collection…"
            },
            std::rc::Rc::new(std::cell::Cell::new(pos)),
        ));
        if !actions.is_empty() {
            actions.push(M::Separator);
        }
        actions.push(
            M::action("Delete permanently…", move |this, _, cx| {
                this.confirm_trash_purge(vec![(deletion, selection.clone())], cx);
            })
            .icon(Icon::Delete),
        );
        if !actions.is_empty() {
            self.open_menu(actions, pos, None, cx);
        }
    }

    fn recycle_bin_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        self.trash_previews.begin_render();
        use playlist::collections::trash::TrashContent;
        let t = self.theme;
        let filter = self.inputs.get("trash_filter").map(|input| input.read(cx).text()).unwrap_or_default();
        let query = SearchQuery::new(&filter);
        let visible: Vec<_> = self
            .trash_records
            .iter()
            .filter_map(|record| trash_visible_selection(record, &query).map(|selection| (record, selection)))
            .collect();
        let selected = self.trash_selected_batch();
        let selected_count: usize = selected.iter().map(|(_, selection)| selection.count()).sum();
        let visible_count: usize = visible
            .iter()
            .filter(|(record, _)| self.trash_record_selectable(record.id))
            .map(|(_, selection)| selection.count())
            .sum();
        let visible_selected: usize = visible
            .iter()
            .filter(|(record, _)| self.trash_record_selectable(record.id))
            .filter_map(|(record, visible)| {
                self.trash_selection.get(&record.id).map(|selected| selected.intersection_count(visible))
            })
            .sum();
        let hidden = selected_count.saturating_sub(visible_selected);
        let summary = if hidden > 0 {
            format!("{selected_count} selected ({hidden} hidden by filter)")
        } else {
            format!("{selected_count} selected")
        };

        let trash_box = self.inputs.get("trash_filter").cloned().map(|e| {
            let t = self.theme;
            div()
                .w(px(320.))
                .h(px(30.))
                .px_2()
                .flex()
                .items_center()
                .rounded(px(7.))
                .bg(t.surface_alt)
                .border_1()
                .border_color(t.border)
                .child(self.search_field("trash_filter", e, cx))
        });
        let mut search = div().flex().flex_wrap().items_center().gap_2().children(trash_box);
        search = search
            .child(self.trash_toolbar_button(
                "trash-select-all",
                "Select all",
                visible_count > visible_selected,
                false,
                |this, _, w, cx| {
                    w.focus(&this.focus);
                    this.trash_select_all_visible(cx);
                },
                cx,
            ))
            .child(self.trash_toolbar_button(
                "trash-deselect-all",
                "Deselect all",
                selected_count > 0,
                false,
                |this, _, w, cx| {
                    w.focus(&this.focus);
                    this.trash_selection.clear();
                    this.trash_purge_confirmation = None;
                    cx.notify();
                },
                cx,
            ));
        let destination_anchor = std::rc::Rc::new(std::cell::Cell::new(gpui::point(px(0.), px(0.))));
        let alternate =
            self.trash_alternate_actions(&selected, "Other playlist…", "Other collection…", destination_anchor.clone());
        let click_anchor = destination_anchor.clone();
        let mixed = selected.iter().any(|(_, selection)| matches!(selection, TrashSelection::Playlist))
            && selected.iter().any(|(_, selection)| matches!(selection, TrashSelection::Items(_)));
        let restore_batch = selected.clone();
        let purge_selected = selected.clone();
        let delete_button = div()
            .id("trash-delete-selected")
            .flex_none()
            .h(px(30.))
            .px_3()
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .rounded(px(7.))
            .border_1()
            .border_color(t.border)
            .text_size(px(13.))
            .child(icon(Icon::Delete, px(14.), if selected_count > 0 { t.text } else { t.text_disabled }))
            .child("Delete selected…")
            .when(selected_count == 0, |d| d.text_color(t.text_disabled))
            .when(selected_count > 0, |d| {
                d.bg(t.surface_alt).cursor_pointer().hover(|s| s.bg(t.hover)).on_click(cx.listener(
                    move |this, _, w, cx| {
                        w.focus(&this.focus);
                        this.confirm_trash_purge(purge_selected.clone(), cx);
                    },
                ))
            });
        let selection_actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .child(self.trash_toolbar_button(
                "trash-restore-selected",
                "Restore selected",
                selected_count > 0,
                false,
                move |this, _, w, cx| {
                    w.focus(&this.focus);
                    this.restore_trash_batch(restore_batch.clone(), TrashBatchTarget::Original, cx);
                },
                cx,
            ))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(self.trash_toolbar_button(
                        "trash-selected-destination",
                        "Restore to…",
                        !alternate.is_empty(),
                        false,
                        move |this, _, w, cx| {
                            w.focus(&this.focus);
                            this.open_menu(alternate.clone(), click_anchor.get(), None, cx);
                        },
                        cx,
                    ))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                destination_anchor.set(super::menu::below(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            )
            .child(delete_button);
        let mut selection_bar = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).text_color(t.text_dim).child(summary))
                .child(selection_actions),
        );
        if mixed {
            selection_bar = selection_bar.child(
                div()
                    .w_full()
                    .text_size(px(11.))
                    .text_color(t.text_dim)
                    .child("Select only playlists or only media items to choose a common destination."),
            );
        }
        let toolbar = div()
            .flex_none()
            .px_3()
            .pb_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.text_dim)
                    .child(format!("Collection: {}", self.playlist_library.collection_label())),
            )
            .child(search)
            .child(selection_bar);

        let mut list = div().p_3().flex().flex_col().gap_2();
        if visible.iter().any(|(_, selection)| matches!(selection, TrashSelection::Playlist)) {
            list = list.child(div().text_size(px(12.)).text_color(t.text_dim).child("Deleted playlists"));
        }
        for (record, visible_selection) in &visible {
            if !matches!(visible_selection, TrashSelection::Playlist) {
                continue;
            }
            let deletion = record.id;
            let before = record.playlist();
            let whole = matches!(&record.content, TrashContent::Playlist { .. });
            let pending = self.trash_requests.iter().any(|row| !row.inbound && row.deletion == deletion);
            let writable = self.trash_record_selectable(deletion);
            let original_available = self.playlist_library.playlist_index(before.id).is_some();
            let count = match &record.content {
                TrashContent::Playlist { .. } => before.entries.len(),
                TrashContent::Items { removed, .. } => removed.len(),
            };
            let checked = self.trash_selection.get(&deletion);
            let group_selected = checked.map(|selected| selected.intersection_count(visible_selection)).unwrap_or(0);
            let group_total = visible_selection.count();
            let mut group = div().border_1().border_color(t.border).rounded(px(7.)).overflow_hidden().flex().flex_col();
            let mut header = div().flex().items_center().gap_2().px_2().py_1().bg(t.surface_alt);
            if writable {
                let ids = (*visible_selection).clone();
                header = header.child(self.trash_checkbox(
                    SharedString::from(format!("trash-group-select-{deletion}")),
                    group_selected,
                    group_total,
                    if whole { "Select deleted playlist" } else { "Select or deselect matching items in this group" },
                    move |this, _, w, cx| {
                        w.focus(&this.focus);
                        this.trash_toggle_visible(deletion, &ids, cx);
                    },
                    cx,
                ));
            } else {
                header = header.child(div().w(px(26.)).flex_none());
            }
            if whole {
                header = header.child(self.trash_preview_element(deletion, None, Icon::Playlist, cx));
            }
            let count_label = if whole {
                format!("Deleted playlist · {count} item(s)")
            } else if count != group_total {
                format!("{group_total} of {count} deleted items")
            } else {
                format!("{count} deleted item(s)")
            };
            let detail = format!("{} · {count_label}", trash_deleted_at(record.deleted_at_unix_secs));
            header = header.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(before.name.clone()))
                    .child(div().truncate().text_size(px(11.)).text_color(t.text_dim).child(detail)),
            );
            if pending {
                header = header.child(div().text_size(px(12.)).text_color(t.text_dim).child("Restoration pending"));
            }
            if writable
                && ((whole && self.playlist_library.valid_name(&before.name, false)) || (!whole && original_available))
            {
                header = header.child(self.icon_button(
                    SharedString::from(format!("trash-restore-{deletion}")),
                    Icon::Reset,
                    if whole {
                        "Restore playlist"
                    } else {
                        "Restore all items in this deletion, including filtered items"
                    },
                    t,
                    move |this, _, w, cx| {
                        w.focus(&this.focus);
                        this.restore_trash_record(deletion, None, None, whole, cx);
                    },
                    cx,
                ));
            }
            if writable {
                let anchor = std::rc::Rc::new(std::cell::Cell::new(gpui::point(px(0.), px(0.))));
                let click_anchor = anchor.clone();
                header = header.child(
                    div()
                        .relative()
                        .flex_none()
                        .child(self.icon_button(
                            SharedString::from(format!("trash-group-menu-{deletion}")),
                            Icon::More,
                            "Deletion actions",
                            t,
                            move |this, _, w, cx| {
                                w.focus(&this.focus);
                                this.open_trash_record_actions(deletion, None, click_anchor.get(), cx);
                            },
                            cx,
                        ))
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    anchor.set(super::menu::below(bounds));
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                        ),
                );
            }
            group = group.child(header);
            if whole && !query.is_empty() && query.score(&[SearchField::new(&before.name)]).is_none() {
                let mut matching = before.entries.iter().filter(|entry| {
                    trash_entry_matches(
                        &query,
                        &before.name,
                        entry.custom_title.as_deref(),
                        &entry.source.display_name(),
                    )
                });
                let names: Vec<_> = matching
                    .by_ref()
                    .take(3)
                    .map(|entry| entry.custom_title.clone().unwrap_or_else(|| entry.source.display_name()))
                    .collect();
                let remaining = matching.count();
                let suffix = if remaining > 0 { format!(" (+{remaining} more)") } else { String::new() };
                group = group.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(px(12.))
                        .text_color(t.text_dim)
                        .child(format!("Matching items: {}{suffix}", names.join(", "))),
                );
            }
            list = list.child(group);
        }
        // The display groups by persistent playlist identity, while each batch
        // retains the original deletion IDs required by transactional restore.
        let groups = trash_playlist_groups(&visible);
        if !groups.is_empty() {
            list = list.child(div().text_size(px(12.)).text_color(t.text_dim).child("Deleted media items"));
        }
        let mut selected_by_playlist: std::collections::HashMap<_, TrashBatch> = std::collections::HashMap::new();
        for record in &self.trash_records {
            if !self.trash_record_selectable(record.id) {
                continue;
            }
            if let Some(selection @ TrashSelection::Items(_)) = self.trash_selection.get(&record.id) {
                selected_by_playlist.entry(record.playlist().id).or_default().push((record.id, selection.clone()));
            }
        }
        let playlist_names: std::collections::HashMap<_, _> = self
            .playlist_library
            .playlist_summary_headers(false)
            .into_iter()
            .map(|playlist| (playlist.id, playlist.name))
            .collect();
        for (playlist_id, records) in groups {
            let mut group = div().border_1().border_color(t.border).rounded(px(7.)).overflow_hidden().flex().flex_col();
            let batch: TrashBatch = records
                .iter()
                .filter(|(record, _)| self.trash_record_selectable(record.id))
                .map(|(record, selection)| (record.id, (**selection).clone()))
                .collect();
            let group_selection = selected_by_playlist.remove(&playlist_id).unwrap_or_default();
            let group_total: usize = batch.iter().map(|(_, selection)| selection.count()).sum();
            let group_selected: usize = batch
                .iter()
                .filter_map(|(id, selection)| {
                    self.trash_selection.get(id).map(|selected| selected.intersection_count(selection))
                })
                .sum();
            let display_count: usize = records.iter().map(|(_, selection)| selection.count()).sum();
            let name =
                playlist_names.get(&playlist_id).cloned().unwrap_or_else(|| records[0].0.playlist().name.clone());
            let original_available = self.playlist_library.playlist_index(playlist_id).is_some();
            let mut header = div().flex().items_center().gap_2().px_2().py_1().bg(t.surface_alt);
            if group_total > 0 {
                header = header.child(self.trash_checkbox(
                    SharedString::from(format!("trash-playlist-select-{playlist_id}")),
                    group_selected,
                    group_total,
                    "Select or deselect matching items in this playlist",
                    move |this, _, w, cx| {
                        w.focus(&this.focus);
                        let deselect = batch.iter().all(|(id, visible)| {
                            this.trash_selection
                                .get(id)
                                .is_some_and(|selected| selected.intersection_count(visible) == visible.count())
                        });
                        for (id, visible) in &batch {
                            if !this.trash_record_selectable(*id) {
                                continue;
                            }
                            if deselect {
                                if this
                                    .trash_selection
                                    .get_mut(id)
                                    .is_some_and(|selected| selected.remove_visible(visible))
                                {
                                    this.trash_selection.remove(id);
                                }
                            } else {
                                this.trash_selection
                                    .entry(*id)
                                    .and_modify(|old| old.merge(visible))
                                    .or_insert_with(|| visible.clone());
                            }
                        }
                        this.trash_purge_confirmation = None;
                        cx.notify();
                    },
                    cx,
                ));
            } else {
                header = header.child(div().w(px(26.)).flex_none());
            }
            header = header.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(name))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.text_dim)
                            .child(format!("{display_count} deleted item(s)")),
                    ),
            );
            if !group_selection.is_empty() && original_available {
                let batch = group_selection.clone();
                header = header.child(self.icon_button(
                    SharedString::from(format!("trash-playlist-restore-{playlist_id}")),
                    Icon::Reset,
                    "Restore selected items from this playlist",
                    t,
                    move |this, _, w, cx| {
                        w.focus(&this.focus);
                        this.restore_trash_batch(batch.clone(), TrashBatchTarget::Original, cx);
                    },
                    cx,
                ));
            }
            let anchor = std::rc::Rc::new(std::cell::Cell::new(gpui::point(px(0.), px(0.))));
            let click_anchor = anchor.clone();
            let mut actions = Vec::new();
            let batch = group_selection.clone();
            actions.push(
                M::action("Restore", move |this, _, cx| {
                    this.restore_trash_batch(batch.clone(), TrashBatchTarget::Original, cx);
                })
                .icon(Icon::Reset)
                .enabled(original_available && !group_selection.is_empty()),
            );
            let alternate = self.trash_alternate_actions(
                &group_selection,
                "Restore to another playlist…",
                "Restore to another collection…",
                anchor.clone(),
            );
            if alternate.is_empty() {
                actions.push(M::action("Restore to another playlist…", |_, _, _| {}).enabled(false));
                actions.push(M::action("Restore to another collection…", |_, _, _| {}).enabled(false));
            } else {
                actions.extend(alternate);
            }
            actions.push(M::Separator);
            let purge_batch = group_selection.clone();
            actions.push(
                M::action("Delete permanently…", move |this, _, cx| {
                    this.confirm_trash_purge(purge_batch.clone(), cx);
                })
                .icon(Icon::Delete)
                .enabled(!group_selection.is_empty()),
            );
            header = header.child(
                div()
                    .relative()
                    .flex_none()
                    .child(self.icon_button(
                        SharedString::from(format!("trash-playlist-menu-{playlist_id}")),
                        Icon::More,
                        "Selected items in this playlist",
                        t,
                        move |this, _, w, cx| {
                            w.focus(&this.focus);
                            this.open_menu(actions.clone(), click_anchor.get(), None, cx);
                        },
                        cx,
                    ))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                anchor.set(super::menu::below(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            );
            group = group.child(header);
            for (record, visible_selection) in records {
                let deletion = record.id;
                let before = record.playlist();
                let writable = self.trash_record_selectable(deletion);
                let pending = self.trash_requests.iter().any(|row| !row.inbound && row.deletion == deletion);
                let checked = self.trash_selection.get(&deletion);
                if let TrashSelection::Items(ids) = visible_selection {
                    let ids: std::collections::HashSet<_> = ids.iter().copied().collect();
                    let selected_ids: std::collections::HashSet<_> = match checked {
                        Some(TrashSelection::Items(ids)) => ids.iter().copied().collect(),
                        _ => std::collections::HashSet::new(),
                    };
                    for entry in before.entries.iter().filter(|entry| ids.contains(&entry.id)) {
                        let id = entry.id;
                        let checked = selected_ids.contains(&id);
                        let filename = entry.source.display_name();
                        let name = entry.custom_title.clone().unwrap_or_else(|| filename.clone());
                        let mut row = div()
                            .id(SharedString::from(format!("trash-row-{deletion}-{id}")))
                            .h(px(42.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .border_t_1()
                            .border_color(t.border)
                            .when(checked, |d| d.bg(t.accent_soft))
                            .hover(|d| d.bg(t.hover));
                        if writable {
                            row = row.child(self.trash_checkbox(
                                SharedString::from(format!("trash-select-{deletion}-{id}")),
                                if checked { 1 } else { 0 },
                                1,
                                "Select deleted item",
                                move |this, _, w, cx| {
                                    w.focus(&this.focus);
                                    this.trash_toggle_visible(deletion, &TrashSelection::Items(vec![id]), cx);
                                },
                                cx,
                            ));
                        } else {
                            row = row.child(div().w(px(26.)).flex_none());
                        }
                        let media_icon = if matches!(&entry.source, crate::engine::MediaSource::Cd { .. }) {
                            Icon::Audio
                        } else {
                            Icon::Video
                        };
                        row = row.child(self.trash_preview_element(deletion, Some(id), media_icon, cx)).child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().truncate().text_size(px(13.)).child(name.clone()))
                                .child(div().truncate().text_size(px(11.)).text_color(t.text_dim).child(if pending {
                                    format!("{} · Restoration pending", trash_deleted_at(record.deleted_at_unix_secs))
                                } else {
                                    trash_deleted_at(record.deleted_at_unix_secs)
                                })),
                        );
                        if writable && original_available {
                            row = row.child(self.icon_button(
                                SharedString::from(format!("trash-item-{deletion}-{id}")),
                                Icon::Reset,
                                "Restore to original playlist",
                                t,
                                move |this, _, w, cx| {
                                    w.focus(&this.focus);
                                    this.restore_trash_record(deletion, Some(id), None, false, cx);
                                },
                                cx,
                            ));
                        }
                        if writable {
                            let anchor = std::rc::Rc::new(std::cell::Cell::new(gpui::point(px(0.), px(0.))));
                            let click_anchor = anchor.clone();
                            row = row.child(
                                div()
                                    .relative()
                                    .flex_none()
                                    .child(self.icon_button(
                                        SharedString::from(format!("trash-item-menu-{deletion}-{id}")),
                                        Icon::More,
                                        "Item actions",
                                        t,
                                        move |this, _, w, cx| {
                                            w.focus(&this.focus);
                                            this.open_trash_record_actions(deletion, Some(id), click_anchor.get(), cx);
                                        },
                                        cx,
                                    ))
                                    .child(
                                        canvas(
                                            move |bounds, _, _| {
                                                anchor.set(super::menu::below(bounds));
                                            },
                                            |_, _, _, _| {},
                                        )
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .size_full(),
                                    ),
                            );
                            row = row.on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, w, cx| {
                                    w.focus(&this.focus);
                                    this.open_trash_record_actions(deletion, Some(id), ev.position, cx);
                                    cx.stop_propagation();
                                }),
                            );
                        }
                        group = group.child(row);
                    }
                }
            }
            list = list.child(group);
        }
        if visible.is_empty() {
            list = list.child(div().text_color(t.text_dim).child(if self.trash_records.is_empty() {
                "No deleted items available."
            } else {
                "No deleted items match the search."
            }));
        }
        // Keep empty request panels out of the way. Pending operations and
        // errors remain accessible even when the deleted content is filtered.
        if !self.playlist_library.is_temporary() {
            if let Some(error) = &self.trash_request_error {
                list = list.child(div().text_size(px(12.)).text_color(t.danger).child(error.clone()));
            }
            for inbound in [true, false] {
                if self.trash_requests.iter().any(|row| row.inbound == inbound) {
                    list = list.child(self.recycle_bin_requests(inbound, cx));
                }
            }
            if self.trash_requests.iter().any(|row| row.inbound) {
                list = list.child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.text_dim)
                        .child("New incoming requests are applied automatically after Recycle Bin closes."),
                );
            }
        }
        let pane = div().h(px(620.)).min_h_0().flex().flex_col().child(toolbar).child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(t.border)
                .child(
                    div()
                        .id("trash-records-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.modal_scroll)
                        .child(list),
                )
                .child(scrollbar("trash-records-bar", &self.modal_scroll, t)),
        );

        let retention_label = match self.settings.trash_retention_days {
            0 => "Keep: Forever".to_owned(),
            days => format!("Keep: {days} days"),
        };
        // Empty ignores the search filter but never includes pending requests.
        let empty_batch: TrashBatch = self
            .trash_records
            .iter()
            .filter(|record| self.trash_record_selectable(record.id))
            .map(|record| {
                (
                    record.id,
                    match &record.content {
                        TrashContent::Playlist { .. } => TrashSelection::Playlist,
                        TrashContent::Items { removed, .. } => TrashSelection::Items(removed.clone()),
                    },
                )
            })
            .collect();
        let can_empty = !empty_batch.is_empty();
        let buttons = div().flex().flex_wrap().items_center().gap_2()
            .child(self.text_button("trash-retention", retention_label, false, |this, ev, _, cx| {
                let actions = [(0u32, "Forever"), (30, "30 days"), (90, "90 days")].into_iter().map(|(days, label)| {
                    M::action(label, move |this, _, cx| {
                        this.settings.trash_retention_days = days;
                        this.settings.save();
                        this.trash_purge_confirmation = None;
                        this.trash_message = Some("Retention updated. Expired deletions are removed the next time Recycle Bin opens. Media files are never deleted.".into());
                        cx.notify();
                    }).selected(this.settings.trash_retention_days == days)
                }).collect();
                this.open_menu(actions, ev.position(), None, cx);
            }, cx))
            .child(self.trash_toolbar_button("trash-empty", "Empty Recycle Bin…", can_empty, false,
                move |this, _, w, cx| {
                    w.focus(&this.focus);
                    this.confirm_trash_purge(empty_batch.clone(), cx);
                }, cx))
            .child(div().flex_1())
            .child(self.text_button("trash-refresh", "Refresh", false, |this, _, _, cx| {
                this.trash_previews.clear();
                this.trash_message = None;
                this.trash_purge_confirmation = None;
                this.refresh_trash_after_transfer(cx);
            }, cx))
            .child(self.text_button("trash-close", "Close", true, |this, _, w, cx| this.close_dialog(w, cx), cx));
        let mut footer = div().w_full().flex().flex_col().gap_2();
        if let Some(message) = &self.trash_message {
            footer = footer.child(div().text_size(px(12.)).child(message.clone()));
        }
        if let Some(destination) = self.recycle_bin_destination(cx) {
            footer = footer.child(destination);
        }
        if let Some(batch) = &self.trash_purge_confirmation {
            let count: usize = batch.iter().map(|(_, selection)| selection.count()).sum();
            footer = footer.child(div().flex().flex_wrap().items_center().gap_2()
                .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(t.danger)
                    .child(format!("Permanently remove {count} deleted object(s), including objects not shown by the current filter? Pending restorations and media files are not removed.")))
                .child(self.text_button("trash-confirm-purge", "Delete permanently", false,
                    |this, _, _, cx| this.purge_trash_batch(cx), cx))
                .child(self.text_button("trash-cancel-purge", "Cancel", false,
                    |this, _, _, cx| { this.trash_purge_confirmation = None; cx.notify(); }, cx)));
        }
        let footer = footer.child(buttons).into_any_element();
        self.modal_impl("Recycle Bin", 760., pane.into_any_element(), Some(footer), true, cx)
    }

    pub(super) fn refresh_transaction_rows(&mut self) {
        if let Some(Dialog::Transactions(show_history)) = self.dialog {
            self.transaction_rows = self.collection_transactions_menu(show_history);
            self.transaction_refresh_at = std::time::Instant::now();
        }
    }

    fn transaction_row(&self, row: &M, depth: usize, index: &mut usize, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        match row {
            M::Header(label) => div().text_size(px(13.)).text_color(t.text_dim).child(label.clone()).into_any_element(),
            M::Separator => div().h(px(1.)).bg(t.border).into_any_element(),
            M::Action { label, enabled, run, .. } => {
                *index += 1;
                if *enabled {
                    let run = run.clone();
                    div()
                        .flex()
                        .items_center()
                        .child(
                            self.text_button(
                                SharedString::from(format!("transaction-action-{}", *index)),
                                label.clone(),
                                false,
                                move |this, _, w, cx| {
                                    run(this, w, cx);
                                    this.refresh_transaction_rows();
                                    cx.notify();
                                },
                                cx,
                            )
                            .h(px(26.))
                            .px_2(),
                        )
                        .into_any_element()
                } else {
                    div().text_color(t.text_disabled).text_size(px(13.)).child(label.clone()).into_any_element()
                }
            }
            M::Submenu { label, items, .. } if label.as_ref() == "Automatically remove history after" => {
                let selected = items
                    .iter()
                    .find_map(|item| match item {
                        M::Action { label, checked: Some(true), .. } => Some(label.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "Unknown".into());
                let enabled = items.iter().any(|item| matches!(item, M::Action { enabled: true, .. }));
                let options = items.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().flex_1().text_size(px(13.)).child(label.clone()))
                    .child(
                        div()
                            .id("transaction-retention-dropdown")
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w(px(120.))
                            .h(px(28.))
                            .px_2()
                            .rounded(px(6.))
                            .bg(t.surface_alt)
                            .border_1()
                            .border_color(t.border)
                            .child(div().flex_1().child(selected))
                            .child(icon(Icon::DropDown, px(12.), t.text_dim))
                            .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(t.hover)))
                            .when(!enabled, |d| d.text_color(t.text_disabled))
                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                if enabled {
                                    this.open_menu(options.clone(), ev.position(), None, cx);
                                    cx.stop_propagation();
                                }
                            })),
                    )
                    .into_any_element()
            }
            M::Submenu { label, items, .. } => {
                let mut group = div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).text_size(px(14.)).child(label.clone()));
                if depth > 0 {
                    group = group.p_2().rounded(px(6.)).border_1().border_color(t.border);
                }
                // Leaf records: show the first status and all direct actions on
                // one line; keep longer diagnostic details below it.
                let inline = depth > 0
                    && matches!(items.first(), Some(M::Header(_)))
                    && items.iter().any(|item| matches!(item, M::Action { .. }))
                    && !items.iter().any(|item| matches!(item, M::Submenu { .. }));
                if inline {
                    let mut line =
                        div().flex().items_center().gap_2().flex_wrap().child(
                            div().flex_1().min_w_0().child(self.transaction_row(&items[0], depth + 1, index, cx)),
                        );
                    for item in items.iter().filter(|item| matches!(item, M::Action { .. })) {
                        line = line.child(self.transaction_row(item, depth + 1, index, cx));
                    }
                    group = group.child(line);
                    for item in items.iter().skip(1).filter(|item| !matches!(item, M::Action { .. })) {
                        group = group.child(self.transaction_row(item, depth + 1, index, cx));
                    }
                } else {
                    for item in items {
                        group = group.child(self.transaction_row(item, depth + 1, index, cx));
                    }
                }
                group.into_any_element()
            }
        }
    }

    /// " and the 3 playlists in it" when `id` has sub-playlists.
    fn sub_playlists_note(&self, id: crate::playlist::collections::PlaylistId) -> String {
        match self.playlist_library.playlist_descendants(id).len() {
            0 => String::new(),
            1 => " and the playlist in it".into(),
            n => format!(" and the {n} playlists in it"),
        }
    }

    fn background_tasks_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        use super::background_tasks::{GenerationPauses, GenerationQueue, TaskKind, TaskState};
        let t = self.theme;
        let mut tasks: Vec<_> = self.background_tasks.snapshots().collect();
        let queued = tasks.iter().filter(|task| task.state == TaskState::Queued).count();
        let finished = tasks.iter().filter(|task| task.state.terminal()).count();
        let active = tasks.len() - queued - finished;
        tasks.retain(|task| {
            self.background_kind_filter.is_none_or(|kind| task.info.kind == kind)
                && self.background_state_filter.is_none_or(|state| task.state == state)
        });
        // Independent queues have no single global execution order. Show their
        // physical order; playback and compatibility may override dispatch.
        let positions = self.background_queue_positions();
        tasks.sort_by_key(|task| {
            let group = if task.state.terminal() {
                2
            } else if task.state == TaskState::Queued {
                1
            } else {
                0
            };
            let (queue, index) =
                if group == 1 { positions.get(&task.id).copied().unwrap_or((usize::MAX, usize::MAX)) } else { (0, 0) };
            (group, queue, index, std::cmp::Reverse(task.id))
        });
        let mut list = div().p_3().flex().flex_col().gap_2();
        if tasks.is_empty() {
            list = list.child(div().text_color(t.text_dim).child("No matching background tasks."));
        }
        for task in tasks {
            let kind = task.info.kind.label();
            let task_icon = match task.info.kind {
                TaskKind::PlaylistThumbnail => Icon::Screenshot,
                TaskKind::Filmstrip => Icon::Filmstrip,
                TaskKind::Waveform | TaskKind::Applause | TaskKind::Sequence | TaskKind::Export => Icon::Waveform,
                TaskKind::SourceBarcodes | TaskKind::StreamBitrate => Icon::Barcode,
            };
            let description = task.info.description.trim();
            let detail = if description.is_empty() || description.eq_ignore_ascii_case(kind) {
                kind.to_owned()
            } else if description.starts_with("Playback filmstrip") {
                description.to_owned()
            } else {
                format!("{kind} · {description}")
            };
            let state = match task.state {
                TaskState::Queued => "Queued",
                TaskState::Running => "Running",
                TaskState::Pausing => "Pausing",
                TaskState::Paused => "Paused",
                TaskState::Cancelling => "Cancelling",
                TaskState::Completed => "Completed",
                TaskState::Cancelled => "Cancelled",
                TaskState::Failed => "Failed",
            };
            let name = task.info.path.file_name().unwrap_or(task.info.path.as_os_str()).to_string_lossy().into_owned();
            let status = match task.percent {
                Some(percent) => format!("{state} · {percent}%"),
                None => state.to_owned(),
            };
            let status = if task.state == TaskState::Queued {
                match positions.get(&task.id) {
                    Some((_, index)) => format!("{status} · Queue #{}", index + 1),
                    None => status,
                }
            } else {
                status
            };
            let status = if task.state == TaskState::Queued
                && self.background_tasks.generation_pauses().is_paused(task.info.kind.generation_queue())
            {
                format!("{status} · Queue paused")
            } else {
                status
            };
            let id = task.id;
            let mut header = div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id(SharedString::from(format!("background-kind-{id:?}")))
                        .flex_none()
                        .child(icon(task_icon, px(18.), t.text))
                        .tooltip(tooltip(kind, t)),
                )
                .child(div().flex_1().min_w_0().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(name))
                .child(div().text_size(px(12.)).text_color(t.text_dim).child(status));
            if !self.background_tasks.generation_pauses().is_paused(task.info.kind.generation_queue()) {
                match task.state {
                    TaskState::Running => {
                        header = header.child(self.icon_button(
                            SharedString::from(format!("background-pause-{id:?}")),
                            Icon::Pause,
                            "Pause task",
                            t,
                            move |this, _, _, cx| {
                                this.pause_background_task(id, cx);
                            },
                            cx,
                        ));
                    }
                    TaskState::Pausing | TaskState::Paused => {
                        header = header.child(self.icon_button(
                            SharedString::from(format!("background-resume-{id:?}")),
                            Icon::Play,
                            "Resume task",
                            t,
                            move |this, _, _, cx| {
                                this.resume_background_task(id, cx);
                            },
                            cx,
                        ));
                    }
                    _ => {}
                }
            }
            if task.state == TaskState::Queued {
                header = header.child(self.icon_button(
                    SharedString::from(format!("background-priority-{id:?}")),
                    Icon::Up,
                    "Move to front of generation queue",
                    t,
                    move |this, _, _, cx| {
                        this.prioritize_background_task(id, cx);
                    },
                    cx,
                ));
            }
            if !task.state.terminal() && task.state != TaskState::Cancelling {
                header = header.child(self.icon_button(
                    SharedString::from(format!("background-cancel-{id:?}")),
                    Icon::Stop,
                    "Cancel task",
                    t,
                    move |this, _, _, cx| {
                        this.cancel_background_task(id, cx);
                    },
                    cx,
                ));
            }
            let mut row = div()
                .flex()
                .flex_col()
                .gap_1()
                .pb_2()
                .border_b_1()
                .border_color(t.border)
                .child(header)
                .child(div().truncate().text_size(px(12.)).text_color(t.text_dim).child(detail))
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(t.text_dim)
                        .child(task.info.path.to_string_lossy().into_owned()),
                );
            if let Some(percent) = task.percent {
                row = row.child(
                    div()
                        .h(px(4.))
                        .w_full()
                        .rounded(px(2.))
                        .bg(t.track)
                        .child(div().h_full().w(relative(f32::from(percent) / 100.)).rounded(px(2.)).bg(t.accent)),
                );
            }
            if let Some(error) = &task.error {
                row = row.child(div().text_size(px(12.)).child(error.clone()));
            }
            list = list.child(row);
        }
        let pauses = self.background_tasks.generation_pauses();
        let all_paused = pauses == GenerationPauses::all(true);
        let summary = format!(
            "{active} active · {queued} queued · {finished} finished{}",
            if all_paused {
                " · All queues paused"
            } else if pauses.any() {
                " · Some queues paused"
            } else {
                ""
            }
        );
        let mut queue_controls = div().flex().items_center().flex_wrap().gap_2();
        for (queue, id, label, glyph) in [
            (GenerationQueue::Thumbnails, "background-queue-thumbnails", "Thumbnails", Icon::Filmstrip),
            (GenerationQueue::Waveforms, "background-queue-waveforms", "Waveforms", Icon::Waveform),
            (GenerationQueue::Barcodes, "background-queue-barcodes", "Barcodes", Icon::Barcode),
            (GenerationQueue::Bitrate, "background-queue-bitrate", "Bitrate", Icon::Barcode),
        ] {
            let paused = pauses.is_paused(queue);
            queue_controls = queue_controls.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(icon(glyph, px(16.), t.text))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .child(format!("{label}: {}", if paused { "Paused" } else { "Enabled" })),
                    )
                    .child(self.icon_button(
                        id,
                        if paused { Icon::Play } else { Icon::Pause },
                        if paused { "Resume queue" } else { "Pause queue" },
                        t,
                        move |this, _, _, cx| {
                            let paused = this.background_tasks.generation_pauses().is_paused(queue);
                            this.set_generation_queue_paused(queue, !paused, cx);
                        },
                        cx,
                    )),
            );
        }
        let toolbar = div()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(summary))
                    .when(!all_paused, |d| {
                        d.child(self.text_button(
                            "background-pause-all",
                            "Pause all",
                            false,
                            |this, _, _, cx| this.pause_all_background_tasks(cx),
                            cx,
                        ))
                    })
                    .when(pauses.any(), |d| {
                        d.child(self.text_button(
                            "background-resume-all",
                            "Resume all",
                            false,
                            |this, _, _, cx| this.resume_all_background_tasks(cx),
                            cx,
                        ))
                    })
                    .child(self.text_button(
                        "background-cancel-all",
                        "Cancel all…",
                        false,
                        |this, _, w, cx| {
                            this.background_cancel_confirmation = true;
                            this.modal_drag_origin = None;
                            w.focus(&this.focus);
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(queue_controls)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.choice_impl(
                        "background-kind-filter",
                        vec![
                            ("All task types".into(), None),
                            ("Playlist thumbnails".into(), Some(TaskKind::PlaylistThumbnail)),
                            ("Filmstrips".into(), Some(TaskKind::Filmstrip)),
                            ("Audio waveforms".into(), Some(TaskKind::Waveform)),
                            ("Source barcodes".into(), Some(TaskKind::SourceBarcodes)),
                            ("Stream bitrate".into(), Some(TaskKind::StreamBitrate)),
                            ("Applause tracks".into(), Some(TaskKind::Applause)),
                            ("Sequences".into(), Some(TaskKind::Sequence)),
                            ("Exports".into(), Some(TaskKind::Export)),
                        ],
                        self.background_kind_filter,
                        |this, value, cx| {
                            this.background_kind_filter = value;
                            this.modal_scroll.set_offset(gpui::Point::default());
                            cx.notify();
                        },
                        false,
                        cx,
                    ))
                    .child(self.choice_impl(
                        "background-state-filter",
                        vec![
                            ("All states".into(), None),
                            ("Queued".into(), Some(TaskState::Queued)),
                            ("Running".into(), Some(TaskState::Running)),
                            ("Pausing".into(), Some(TaskState::Pausing)),
                            ("Paused".into(), Some(TaskState::Paused)),
                            ("Cancelling".into(), Some(TaskState::Cancelling)),
                            ("Completed".into(), Some(TaskState::Completed)),
                            ("Cancelled".into(), Some(TaskState::Cancelled)),
                            ("Failed".into(), Some(TaskState::Failed)),
                        ],
                        self.background_state_filter,
                        |this, value, cx| {
                            this.background_state_filter = value;
                            this.modal_scroll.set_offset(gpui::Point::default());
                            cx.notify();
                        },
                        false,
                        cx,
                    ))
                    .child(div().flex_1())
                    .when(finished > 0, |d| {
                        d.child(self.text_button(
                            "background-clear-history",
                            "Clear finished",
                            false,
                            |this, _, _, cx| {
                                this.background_tasks.clear_finished();
                                this.modal_scroll.set_offset(gpui::Point::default());
                                cx.notify();
                            },
                            cx,
                        ))
                    }),
            )
            .child(div().text_size(px(11.)).text_color(t.text_dim).child("History retains up to 100 finished tasks."));
        let (width, height) = self.settings.background_tasks_size;
        let size = (width.max(480.), height.max(300.));
        let body = div().relative().h(px(size.1)).min_h_0().flex().flex_col().child(toolbar).child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("background-tasks-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.modal_scroll)
                        .child(list),
                )
                .child(scrollbar("background-tasks-bar", &self.modal_scroll, t)),
        );
        let footer = self
            .text_button("background-tasks-close", "Close", false, |this, _, w, cx| this.close_dialog(w, cx), cx)
            .into_any_element();
        self.modal_impl("Background Tasks", size.0, body.into_any_element(), Some(footer), true, cx)
    }

    /// The confirmation covers the entire parent modal, including its title and footer.
    fn background_cancel_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        div()
            .id("background-cancel-confirmation-overlay")
            .absolute()
            .inset_0()
            .bg(t.backdrop)
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(440.))
                    .max_w(relative(0.94))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.surface)
                    .shadow_lg()
                    .child(div().text_size(px(16.)).font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Cancel all background tasks?"))
                    .child("All running tasks will be stopped and queued tasks will be removed. Existing cache files will be kept.")
                    .child(div().flex().justify_end().gap_2()
                        .child(self.text_button("background-cancel-all-back", "Keep tasks", true,
                            |this, _, w, cx| this.close_dialog(w, cx), cx))
                        .child(self.text_button("background-cancel-all-confirm", "Cancel all tasks", false,
                            |this, _, w, cx| {
                                this.close_dialog(w, cx);
                                this.cancel_all_background_tasks(cx);
                            }, cx).text_color(t.danger).border_color(t.danger))),
            )
            .into_any_element()
    }

    fn transactions_dialog(&self, show_history: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let mut list = div().p_3().flex().flex_col().gap_2();
        let mut index = 0;
        for row in &self.transaction_rows {
            list = list.child(self.transaction_row(row, 0, &mut index, cx));
        }
        let toolbar = div()
            .flex()
            .gap_2()
            .p_3()
            .border_b_1()
            .border_color(t.border)
            .child(self.text_button(
                "transactions-active",
                "Active",
                !show_history,
                |this, _, _, cx| {
                    this.dialog = Some(Dialog::Transactions(false));
                    this.modal_scroll.set_offset(gpui::Point::default());
                    this.refresh_transaction_rows();
                    cx.notify();
                },
                cx,
            ))
            .child(self.text_button(
                "transactions-all",
                "Include history",
                show_history,
                |this, _, _, cx| {
                    this.dialog = Some(Dialog::Transactions(true));
                    this.modal_scroll.set_offset(gpui::Point::default());
                    this.refresh_transaction_rows();
                    cx.notify();
                },
                cx,
            ));
        let body = div().h(px(520.)).min_h_0().flex().flex_col().child(toolbar).child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("transactions-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.modal_scroll)
                        .child(list),
                )
                .child(scrollbar("transactions-bar", &self.modal_scroll, t)),
        );
        let footer = self
            .text_button(
                "transactions-close",
                "Close",
                false,
                |this, _, w, cx| {
                    this.close_dialog(w, cx);
                },
                cx,
            )
            .into_any_element();
        self.modal_impl("Transactions", 680., body.into_any_element(), Some(footer), true, cx)
    }

    fn visualization_selection_dialog(&self, force: bool, cx: &mut Context<Self>) -> AnyElement {
        use super::player::VisualizationTarget;
        use crate::settings::BarcodeImportRules;
        let selection = self.visualization_selection;
        let options = self.visualization_options();
        let target = match &self.visualization_target {
            Some(VisualizationTarget::Playback(source)) => {
                source.path.file_name().unwrap_or(source.path.as_os_str()).to_string_lossy().into_owned()
            }
            Some(VisualizationTarget::PlaylistItems { ids, .. }) => {
                if ids.len() == 1 {
                    "1 playlist item".into()
                } else {
                    format!("{} playlist items", ids.len())
                }
            }
            Some(VisualizationTarget::InactivePlaylist { playlist, .. }) => {
                let name = self.playlist_library.playlist_browse_name(*playlist).unwrap_or("Selected playlist");
                match self.generation_scope(*playlist).len() - 1 {
                    0 => name.to_owned(),
                    1 => format!("{name} and the playlist in it"),
                    n => format!("{name} and the {n} playlists in it"),
                }
            }
            None => String::new(),
        };
        let mut body = div().p_4().flex().flex_col().gap_2().child(div().truncate().child(target)).child(
            div()
                .flex()
                .gap_2()
                .child(self.text_button(
                    "barcode-select-all",
                    "Select all",
                    false,
                    move |this, _, _, cx| {
                        this.visualization_selection = options;
                        cx.notify();
                    },
                    cx,
                ))
                .child(self.text_button(
                    "barcode-clear-all",
                    "Clear all",
                    false,
                    |this, _, _, cx| {
                        this.visualization_selection = Default::default();
                        cx.notify();
                    },
                    cx,
                )),
        );
        for (index, (label, enabled, available)) in [
            ("Filmstrip thumbnails", selection.filmstrip, options.filmstrip),
            ("Audio waveform and bitrate", selection.waveform, options.waveform),
            ("Video bitrate", selection.bitrate_video, options.bitrate_video),
            (
                "Audio bitrate",
                selection.bitrate_audio || selection.waveform,
                options.bitrate_audio && !selection.waveform,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            if !available {
                continue;
            }
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.trash_checkbox(
                        format!("visualization-select-{index}").into(),
                        usize::from(enabled),
                        1,
                        label,
                        move |this, _, _, cx| {
                            let selection = &mut this.visualization_selection;
                            let enabled = match index {
                                0 => &mut selection.filmstrip,
                                1 => &mut selection.waveform,
                                2 => &mut selection.bitrate_video,
                                _ => &mut selection.bitrate_audio,
                            };
                            *enabled = !*enabled;
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(label),
            );
        }
        if options.barcodes.enabled_modes().next().is_some() {
            body = body.child(self.section("Source barcodes"));
        }
        for (index, mode) in BarcodeImportRules::MODES.into_iter().enumerate() {
            if !options.barcodes.enabled(mode) {
                continue;
            }
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.trash_checkbox(
                        format!("barcode-select-{index}").into(),
                        usize::from(selection.barcodes.enabled(mode)),
                        1,
                        super::timeline_settings::label(mode),
                        move |this, _, _, cx| {
                            let rules = &mut this.visualization_selection.barcodes;
                            rules.set_enabled(mode, !rules.enabled(mode));
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(super::timeline_settings::label(mode)),
            );
        }
        let mut footer = div().flex().gap_2().child(self.text_button(
            "barcode-select-cancel",
            "Cancel",
            false,
            |this, _, w, cx| this.close_dialog(w, cx),
            cx,
        ));
        if selection.any() && self.visualization_target.is_some() {
            footer = footer.child(self.text_button(
                "barcode-select-submit",
                if force { "Regenerate" } else { "Generate missing" },
                true,
                move |this, _, w, cx| this.submit_visualization_selection(force, w, cx),
                cx,
            ));
        }
        self.modal(
            if force { "Regenerate visualizations" } else { "Generate missing visualizations" },
            440.,
            body.into_any_element(),
            Some(footer.into_any_element()),
            cx,
        )
    }

    pub fn render_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.dialog?;
        // Keep text input colors in sync with the theme.
        let t = self.theme;
        for e in self.inputs.values() {
            e.update(cx, |i, _| i.colors = (t.text, t.text_disabled, t.accent_soft, t.accent));
        }
        Some(match d {
            Dialog::Settings(tab) => self.settings_dialog(tab, cx),
            Dialog::SelectVisualizations(force) => self.visualization_selection_dialog(force, cx),
            Dialog::Effects(tab) => self.effects_dialog(tab, cx),
            Dialog::MediaInfo => self.media_info_dialog(cx),
            Dialog::BitrateAnalysis => self.modal("Bitrate Analysis", 640., self.bitrate_panel_body(cx), None, cx),
            Dialog::WebRemote => self.modal("Web Remote", 380., self.web_remote_dialog(cx), None, cx),
            Dialog::WebRemoteSettings => {
                self.modal("Web Remote Settings", 460., self.web_remote_settings(cx), None, cx)
            }
            Dialog::BarcodeStatistics(mode) => {
                let footer = self.barcode_statistics_generation_target(mode).map(|_| {
                    self.text_button(
                        "generate-barcode-statistics",
                        "Generate from source (G)",
                        true,
                        |_, _, window, cx| {
                            window.dispatch_action(Box::new(super::actions::GenerateBarcodeStatistics), cx)
                        },
                        cx,
                    )
                    .into_any_element()
                });
                self.modal("Barcode Statistics", 420., self.barcode_statistics_body(mode), footer, cx)
            }
            Dialog::CollectionThumbnailQuality => self.collection_thumbnail_quality_dialog(cx),
            Dialog::CollectionImportRules(owner) => self.collection_import_rules_dialog(owner, cx),
            Dialog::PlaylistImportRules(owner, id) => self.playlist_import_rules_dialog(owner, id, cx),
            Dialog::PlaylistThumbnailQuality(owner, id) => self.playlist_thumbnail_quality_dialog(owner, id, cx),
            Dialog::RecycleBin => self.recycle_bin_dialog(cx),
            Dialog::Transactions(show_history) => self.transactions_dialog(show_history, cx),
            Dialog::BackgroundTasks => self.background_tasks_dialog(cx),
            Dialog::SwitchCollectionDrafts(source, destination) => {
                let body = div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(format!(
                        "Collection ‘{}’ contains unsaved playlist changes. Save them before switching?",
                        self.playlist_library.collection_label()
                    ))
                    .child("Discarding changes also clears Undo and Redo history for this collection.")
                    .into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button(
                        "switch-drafts-cancel",
                        "Cancel",
                        false,
                        |this, _, w, cx| this.close_dialog(w, cx),
                        cx,
                    ))
                    .child(self.text_button(
                        "switch-drafts-discard",
                        "Discard and switch",
                        false,
                        move |this, _, w, cx| this.resolve_collection_switch_drafts(source, destination, false, w, cx),
                        cx,
                    ))
                    .child(self.text_button(
                        "switch-drafts-save",
                        "Save and switch",
                        true,
                        move |this, _, w, cx| this.resolve_collection_switch_drafts(source, destination, true, w, cx),
                        cx,
                    ))
                    .into_any_element();
                self.modal("Unsaved playlist changes", 560., body, Some(footer), cx)
            }
            Dialog::ResolveDestinationMove(collection, attempt, show_history) => {
                let body = div().p_4().flex().flex_col().gap_2()
                    .child("Keep the received playlist as an independent playlist? The original playlist will not be removed by this move.")
                    .child("Close the source collection and switch away from the received playlist first. Collection Undo/Redo history may be cleared.")
                    .into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button(
                        "resolve-received-cancel",
                        "Cancel",
                        false,
                        move |this, _, w, cx| {
                            this.show_dialog(Dialog::Transactions(show_history), w, cx);
                        },
                        cx,
                    ))
                    .child(self.text_button(
                        "resolve-received-confirm",
                        "Keep received playlist",
                        true,
                        move |this, _, w, cx| {
                            if this.playlist_library.collection_id() == collection {
                                this.resolve_destination_move(attempt, cx);
                            } else {
                                this.osd("The collection has changed. Open Transactions again.", cx);
                            }
                            this.show_dialog(Dialog::Transactions(show_history), w, cx);
                        },
                        cx,
                    ))
                    .into_any_element();
                self.modal("Resolve move", 500., body, Some(footer), cx)
            }

            Dialog::ResolveSourceMove(collection, attempt, show_history) => {
                let body = div().p_4().flex().flex_col().gap_2()
                    .child("Keep the original playlist and stop this move? If the destination already received the playlist, it will be kept as an independent playlist. Close the destination collection first.")
                    .child("If the destination is missing, its received playlist may still need separate resolution when it returns. Collection Undo/Redo history may be cleared.")
                    .into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button(
                        "resolve-move-cancel",
                        "Cancel",
                        false,
                        move |this, _, w, cx| {
                            this.show_dialog(Dialog::Transactions(show_history), w, cx);
                        },
                        cx,
                    ))
                    .child(self.text_button(
                        "resolve-move-confirm",
                        "Keep original",
                        true,
                        move |this, _, w, cx| {
                            if this.playlist_library.collection_id() == collection {
                                this.resolve_source_move(attempt, cx);
                            } else {
                                this.osd("The collection has changed. Open Transactions again.", cx);
                            }
                            this.show_dialog(Dialog::Transactions(show_history), w, cx);
                        },
                        cx,
                    ))
                    .into_any_element();
                self.modal("Resolve move", 500., body, Some(footer), cx)
            }

            Dialog::OpenUrl => {
                let body = div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(t.text_dim)
                            .child("Network stream or file path (HTTP, HTTPS, HLS, RTSP, RTMP, SRT, FTP, …):"),
                    )
                    .child(div().w_full().child(self.input_box("url")).child(div()))
                    .into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button(
                        "url-add",
                        "Add to Playlist",
                        false,
                        |this, _, w, cx| {
                            let t = this.inputs.get("url").map(|i| i.read(cx).text()).unwrap_or_default();
                            if !t.trim().is_empty() {
                                this.close_dialog(w, cx);
                                this.enqueue(vec![playlist::source_for_arg(t.trim())], w, cx);
                            }
                        },
                        cx,
                    ))
                    .child(self.text_button(
                        "url-open",
                        "Play",
                        true,
                        |this, _, w, cx| this.on_input_submit("url", w, cx),
                        cx,
                    ))
                    .into_any_element();
                self.modal("Open URL", 560., body, Some(footer), cx)
            }
            Dialog::EditPlaylistItemTitle(id) => {
                let body = div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child("Set a title for this playlist item without changing the media file. Leave empty to reset.")
                    .child(self.input_box("playlist_item_title"))
                    .into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button(
                        "playlist-item-title-reset",
                        "Reset Title",
                        false,
                        move |this, _, w, cx| this.set_playlist_item_title(id, "", w, cx),
                        cx,
                    ))
                    .child(self.text_button(
                        "playlist-item-title-confirm",
                        "Apply",
                        true,
                        |this, _, w, cx| this.on_input_submit("playlist_item_title", w, cx),
                        cx,
                    ))
                    .into_any_element();
                self.modal("Edit item title", 420., body, Some(footer), cx)
            }
            Dialog::NewCollection | Dialog::RenameCollection | Dialog::PromoteCollection => {
                let rename = self.dialog == Some(Dialog::RenameCollection);
                let promote = self.dialog == Some(Dialog::PromoteCollection);
                let body = div().p_4().child(self.input_box("collection_name")).into_any_element();
                let footer = self
                    .text_button(
                        "collection-name-confirm",
                        if rename {
                            "Rename"
                        } else if promote {
                            "Save"
                        } else {
                            "Create"
                        },
                        true,
                        |this, _, w, cx| this.on_input_submit("collection_name", w, cx),
                        cx,
                    )
                    .into_any_element();
                self.modal(
                    if rename {
                        "Rename collection"
                    } else if promote {
                        "Save temporary collection"
                    } else {
                        "New collection"
                    },
                    380.,
                    body,
                    Some(footer),
                    cx,
                )
            }
            Dialog::NamePlaylist(_) | Dialog::RenameInactivePlaylist(_) => {
                let rename = d != Dialog::NamePlaylist(false);
                let body = div().p_4().child(self.input_box("playlist_name")).into_any_element();
                let footer = self
                    .text_button(
                        "playlist-name-confirm",
                        if rename { "Rename" } else { "Create" },
                        true,
                        |this, _, w, cx| this.on_input_submit("playlist_name", w, cx),
                        cx,
                    )
                    .into_any_element();
                self.modal(if rename { "Rename playlist" } else { "New playlist" }, 380., body, Some(footer), cx)
            }
            Dialog::DuplicatePlaylist | Dialog::DuplicateInactivePlaylist(..) => {
                let body = div().p_4().child(self.input_box("playlist_name")).into_any_element();
                let footer = self
                    .text_button(
                        "playlist-duplicate-confirm",
                        "Duplicate",
                        true,
                        |this, _, w, cx| this.on_input_submit("playlist_name", w, cx),
                        cx,
                    )
                    .into_any_element();
                self.modal("Duplicate playlist", 380., body, Some(footer), cx)
            }
            Dialog::DeleteCollection => {
                let body = div().p_4().child(format!(
                    "Remove collection ‘{}’ from the collection list? Its saved files will be retained for recovery. No media files will be deleted.",
                    self.playlist_library.collection_label()
                )).into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button(
                        "collection-delete-cancel",
                        "Cancel",
                        false,
                        |this, _, w, cx| this.close_dialog(w, cx),
                        cx,
                    ))
                    .child(self.text_button(
                        "collection-delete-confirm",
                        "Delete",
                        true,
                        |this, _, w, cx| this.delete_collection_workspace(w, cx),
                        cx,
                    ))
                    .into_any_element();
                self.modal("Delete collection", 420., body, Some(footer), cx)
            }
            Dialog::DeletePlaylist => {
                let body = div()
                    .p_4()
                    .child(format!(
                        "Delete the saved playlist ‘{}’{}? This does not delete any media files.",
                        self.playlist_library.name(),
                        self.playlist_library
                            .active_playlist_id()
                            .map_or(String::new(), |id| self.sub_playlists_note(id))
                    ))
                    .into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button(
                        "playlist-delete-cancel",
                        "Cancel",
                        false,
                        |this, _, w, cx| this.close_dialog(w, cx),
                        cx,
                    ))
                    .child(self.text_button(
                        "playlist-delete-confirm",
                        "Delete",
                        true,
                        |this, _, w, cx| this.delete_playlist_workspace(w, cx),
                        cx,
                    ))
                    .into_any_element();
                self.modal("Delete playlist", 420., body, Some(footer), cx)
            }
            Dialog::DeleteInactivePlaylist(collection, id) => {
                let body = div()
                    .p_4()
                    .child(format!(
                        "Delete the saved playlist ‘{}’{}? This does not delete any media files.",
                        self.playlist_library.playlist_browse_name(id).unwrap_or("Unavailable playlist"),
                        self.sub_playlists_note(id)
                    ))
                    .into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button(
                        "playlist-delete-cancel",
                        "Cancel",
                        false,
                        |this, _, w, cx| this.close_dialog(w, cx),
                        cx,
                    ))
                    .child(self.text_button(
                        "playlist-delete-confirm",
                        "Delete",
                        true,
                        move |this, _, w, cx| this.delete_inactive_playlist_workspace(collection, id, w, cx),
                        cx,
                    ))
                    .into_any_element();
                self.modal("Delete playlist", 420., body, Some(footer), cx)
            }
            Dialog::MarkerEdit(start) => self.marker_dialog(start, cx),
            Dialog::Markers => self.marker_table_dialog(cx),
            Dialog::ScheduleMarkers => self.schedule_dialog(cx),
            Dialog::ExportVideo => self.export_video_dialog(cx),
            Dialog::LosslessCut => self.lossless_cut_dialog(cx),
            Dialog::RenameFile(_) => {
                let body = div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_size(px(13.)).text_color(t.text_dim).child(
                        "The file in NAVP's store and the timeline's name. Other playlists and timelines that use it won't find it under the new name.",
                    ))
                    .child(self.input_box_width("rename_file", 380.))
                    .into_any_element();
                let footer = self
                    .text_button(
                        "rename-file-ok",
                        "Rename",
                        true,
                        |this, _, w, cx| this.on_input_submit("rename_file", w, cx),
                        cx,
                    )
                    .into_any_element();
                self.modal("Rename file", 420., body, Some(footer), cx)
            }
            Dialog::SyncGroupName => {
                use super::playlist_groups::SyncGroupEdit;
                let location = matches!(self.sync_group_edit, Some(SyncGroupEdit::Location(_)));
                let clock = matches!(self.sync_group_edit, Some(SyncGroupEdit::ClockStart(_)));
                let new = location || clock || matches!(self.sync_group_edit, Some(SyncGroupEdit::New(_)));
                let note = if clock {
                    "As its camera's clock says. If the clock was wrong, change it to when the recording really started."
                } else if location {
                    "Where the selected recordings were made. Each location is synchronized by its own sound, and the time-of-day camera's clock places them in the day."
                } else if new {
                    "The selected recordings go on a track of their own when they are synchronized."
                } else {
                    "The track's name when these recordings are synchronized. Leave it empty for the camera's own name."
                };
                let body = div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_size(px(13.)).text_color(t.text_dim).child(note))
                    .child(self.input_box_width("sync_group_name", 380.))
                    .into_any_element();
                let button = self
                    .text_button(
                        "sync-group-ok",
                        if clock {
                            "Set real time"
                        } else if new {
                            "Make"
                        } else {
                            "Rename"
                        },
                        true,
                        |this, _, w, cx| this.on_input_submit("sync_group_name", w, cx),
                        cx,
                    )
                    .into_any_element();
                let footer = if clock {
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(self.toggle(
                            "tg-clock-sets-camera",
                            self.clock_sets_camera,
                            |this, cx| {
                                this.clock_sets_camera = !this.clock_sets_camera;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(div().text_size(px(13.)).mr_2().child("Set time-of-day camera"))
                        .child(button)
                        .into_any_element()
                } else {
                    button
                };
                let title = if clock {
                    "Real start time"
                } else if location {
                    "New location"
                } else if new {
                    "New sync group"
                } else {
                    "Rename sync group"
                };
                self.modal(title, 420., body, Some(footer), cx)
            }
            Dialog::TimeFrame => {
                let t = self.theme;
                let field = |label: &'static str, key: &'static str| {
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(div().w(px(44.)).text_color(t.text_dim).child(label))
                        .child(self.input_box_width(key, 220.))
                };
                let body = div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(field("From", "frame_from"))
                    .child(field("To", "frame_to"))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.text_dim)
                            .child("By the cameras' clock: YYYY-MM-DD hh:mm"),
                    )
                    .into_any_element();
                let footer = self
                    .text_button("frame-ok", "Set", true, |this, _, w, cx| this.on_input_submit("frame_to", w, cx), cx)
                    .into_any_element();
                self.modal("Time frame", 360., body, Some(footer), cx)
            }
            Dialog::RenameLutFolder => {
                let body = div().p_4().child(self.input_box_width("lut_folder_name", 340.)).into_any_element();
                let footer = self
                    .text_button(
                        "lut-folder-ok",
                        "Rename",
                        true,
                        |this, _, w, cx| this.on_input_submit("lut_folder_name", w, cx),
                        cx,
                    )
                    .into_any_element();
                self.modal("Rename LUT folder", 380., body, Some(footer), cx)
            }
            Dialog::NewName => {
                let title = self.pending_new.as_ref().map_or("Name", |t| t.title());
                let body = div().p_4().child(self.input_box_width("new_name", 380.)).into_any_element();
                let footer = self
                    .text_button(
                        "new-name-ok",
                        "Make",
                        true,
                        |this, _, w, cx| this.on_input_submit("new_name", w, cx),
                        cx,
                    )
                    .into_any_element();
                self.modal(title, 420., body, Some(footer), cx)
            }
            Dialog::SubclipTitle => {
                let body = div().p_4().child(self.input_box_width("subclip_title", 340.)).into_any_element();
                let footer = self
                    .text_button(
                        "subclip-ok",
                        "Name",
                        true,
                        |this, _, w, cx| this.on_input_submit("subclip_title", w, cx),
                        cx,
                    )
                    .into_any_element();
                self.modal("Subclip title", 380., body, Some(footer), cx)
            }
            Dialog::JumpTo => {
                let dur = self.player.duration();
                let body = div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_size(px(13.)).text_color(t.text_dim).child(
                        match self.video_frame_rate().filter(|_| self.sequence.is_none()) {
                            Some(fps) => format!(
                                "Duration: {} ({} frames). A number alone is a frame (from 0); with : a time{}.",
                                format_time(dur),
                                (dur * fps).round() as u64,
                                if self.settings.precise_time { ", its last part a frame" } else { "" }
                            ),
                            None => format!("Duration: {}", format_time(dur)),
                        },
                    ))
                    .child(self.input_box("jump"))
                    .into_any_element();
                let footer = self
                    .text_button("jump-go", "Go", true, |this, _, w, cx| this.on_input_submit("jump", w, cx), cx)
                    .into_any_element();
                self.modal("Jump to", 380., body, Some(footer), cx)
            }
            Dialog::OpenDisc => self.disc_dialog(cx),
            Dialog::About => {
                let built = navp_build_time::build_time!();
                let built = local_timestamp(built, true).unwrap_or_else(|| utc_timestamp(built, true));
                let body = div()
                    .p_6()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .text_center()
                    .child(img(ImageSource::Resource(Resource::Embedded("app-icon-256.png".into()))).size(px(80.)))
                    .child(div().text_size(px(22.)).font_weight(gpui::FontWeight::SEMIBOLD).child(APP_DISPLAY_NAME))
                    .child(
                        div()
                            .text_color(t.text_dim)
                            .child(format!("Version {} · Built {built}", env!("CARGO_PKG_VERSION"))),
                    )
                    // The project's page: a link, and a button that only copies it
                    // for those who'd rather the player didn't open a browser.
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .text_size(px(13.))
                            .child(
                                div()
                                    .id("about-github")
                                    .text_color(t.accent)
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child("GitHub")
                                    .tooltip(tooltip(env!("CARGO_PKG_REPOSITORY").to_owned(), t))
                                    .on_click(|_, _, cx| cx.open_url(env!("CARGO_PKG_REPOSITORY"))),
                            )
                            .child(
                                div()
                                    .id("about-github-copy")
                                    .p_1()
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.hover))
                                    .child(icon(Icon::Copy, px(13.), t.text_dim))
                                    .tooltip(tooltip("Copy the link".to_owned(), t))
                                    .on_click(|_, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            env!("CARGO_PKG_REPOSITORY").to_string(),
                                        ))
                                    }),
                            ),
                    )
                    .child(
                        div().mt_2().text_size(px(13.)).child(
                            "An advanced media player: play, review and organize video, music, streams and DVDs.",
                        ),
                    )
                    .child(div().mt_3().text_size(px(12.)).text_color(t.text_dim).child(format!(
                        "Playback engine: FFmpeg {} (libavcodec, libavformat, libavfilter, libswscale, libswresample)",
                        ffmpeg_version()
                    )))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_dim)
                            .child("User interface: GPUI · Audio output: cpal"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_dim)
                            .child("Icons: Papirus by the Papirus Development Team (GPL-3.0), or your desktop theme"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .text_size(px(12.))
                            .text_color(t.text_dim)
                            .child(format!(
                                "Bundled subtitle font: {} · © 2020 The Open Sans Project Authors ·",
                                BUNDLED_SUB_FONT_FAMILY
                            ))
                            .child(
                                div()
                                    .id("subtitle-font-license")
                                    .text_color(t.accent)
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(t.text))
                                    .child("SIL OFL 1.1")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.show_dialog(Dialog::SubtitleFontLicense, w, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .mt_2()
                            .text_size(px(12.))
                            .text_color(t.text_dim)
                            .child("© 2026 NAVP contributors · Portions © MavPlayer contributors"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .text_size(px(12.))
                            .text_color(t.text_dim)
                            .child("Licensed under the")
                            .child(
                                div()
                                    .id("navp-license")
                                    .text_color(t.accent)
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(t.text))
                                    .child("GNU General Public License v3")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.show_dialog(Dialog::License, w, cx);
                                    })),
                            )
                            .child("or later, with no warranty"),
                    )
                    .into_any_element();
                self.modal(&super::about_title(), 520., body, None, cx)
            }
            Dialog::License => {
                let mut body = div().p_4().flex().flex_col().gap_1();
                for line in include_str!("../../LICENSE").lines() {
                    body = body.child(div().text_size(px(12.)).child(line.to_owned()));
                }
                let back = self
                    .text_button(
                        "license-back",
                        "Back to About",
                        false,
                        |this, _, w, cx| this.show_dialog(Dialog::About, w, cx),
                        cx,
                    )
                    .into_any_element();
                self.modal(
                    &format!("{APP_DISPLAY_NAME} - GNU General Public License v3"),
                    650.,
                    body.into_any_element(),
                    Some(back),
                    cx,
                )
            }
            Dialog::SubtitleFontLicense => {
                let mut body = div().p_4().flex().flex_col().gap_1();
                for line in include_str!("../../assets/fonts/OFL.txt").lines() {
                    body = body.child(div().text_size(px(12.)).child(line.to_owned()));
                }
                let back = self
                    .text_button(
                        "font-license-back",
                        "Back to About",
                        false,
                        |this, _, w, cx| this.show_dialog(Dialog::About, w, cx),
                        cx,
                    )
                    .into_any_element();
                self.modal(
                    &format!("{BUNDLED_SUB_FONT_FAMILY} - SIL Open Font License 1.1"),
                    650.,
                    body.into_any_element(),
                    Some(back),
                    cx,
                )
            }
            Dialog::SurveillanceSystem(id) => {
                let name = self.playlist_library.playlist_name(id).unwrap_or_default().to_owned();
                let cameras = self.camera_children(id).len();
                let body = div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_size(px(13.))
                    .child(format!("The playlist “{name}” holds {cameras} surveillance cameras' folders."))
                    .child(
                        "Make it a Surveillance system: all their recordings in one sequence by time, \
                         a camera at a time or all of them together? Each camera keeps its own sequence.",
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_dim)
                            .child("Later: the playlist's menu, “Surveillance system: its cameras in one sequence”."),
                    )
                    .into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button(
                        "system-no",
                        "Not Now",
                        false,
                        move |this, _, w, cx| {
                            this.decline_surveillance_system(id);
                            this.close_dialog(w, cx);
                        },
                        cx,
                    ))
                    .child(self.text_button(
                        "system-yes",
                        "Make the Surveillance System",
                        true,
                        move |this, _, w, cx| {
                            this.close_dialog(w, cx);
                            this.set_surveillance_system(id, true, cx);
                        },
                        cx,
                    ))
                    .into_any_element();
                self.modal("Surveillance system", 480., body, Some(footer), cx)
            }
            Dialog::SurveillanceFolder(id, cameras) => {
                let name = self
                    .playlist_library
                    .playlist_place(id)
                    .and_then(|p| p.live.as_ref())
                    .map(|l| l.path.display().to_string())
                    .unwrap_or_default();
                let body = div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_size(px(13.))
                    .child(if cameras > 1 {
                        format!("This folder holds the recordings of {cameras} surveillance cameras.")
                    } else {
                        "This folder looks like a surveillance camera's recordings.".to_owned()
                    })
                    .child(if cameras > 1 {
                        "Make it a Surveillance system: all their recordings in one sequence by time, a camera at \
                         a time or all of them together, taking in new recordings as they come?"
                    } else {
                        "Make them one sequence by time, which takes in new recordings as they come?"
                    })
                    .child(div().text_size(px(12.)).text_color(t.text_dim).child(name))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_dim)
                            .child("Later: the linked folder's menu, “Surveillance cameras: one sequence by time”."),
                    )
                    .into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button("cam-no", "Not Now", false, |this, _, w, cx| this.close_dialog(w, cx), cx))
                    .child(self.text_button(
                        "cam-yes",
                        if cameras > 1 { "Make the Surveillance System" } else { "Make the Sequence" },
                        true,
                        move |this, _, w, cx| {
                            this.close_dialog(w, cx);
                            this.set_camera_folder(id, true, cx);
                        },
                        cx,
                    ))
                    .into_any_element();
                self.modal(
                    if cameras > 1 { "Surveillance system" } else { "Surveillance cameras" },
                    480.,
                    body,
                    Some(footer),
                    cx,
                )
            }
            Dialog::Integrate => {
                let body = div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_size(px(13.))
                    .child(format!("Add {APP_DISPLAY_NAME} to your application menu and to “Open With” for video, audio and disc files?"))
                    .child(div().text_color(t.text_dim).child(
                        "This creates a launcher in ~/.local/share/applications that points at this AppImage. You can remove it later from the Media menu or with --remove-integration.",
                    ))
                    .into_any_element();
                let footer = div()
                    .flex()
                    .gap_2()
                    .child(self.text_button("int-no", "Not Now", false, |this, _, w, cx| this.close_dialog(w, cx), cx))
                    .child(self.text_button(
                        "int-yes",
                        "Integrate",
                        true,
                        |this, _, w, cx| {
                            match crate::integration::integrate() {
                                Ok(p) => this.osd(format!("Added to the application menu ({})", p.display()), cx),
                                Err(e) => this.osd(format!("Integration failed: {e}"), cx),
                            }
                            this.close_dialog(w, cx);
                        },
                        cx,
                    ))
                    .into_any_element();
                let _ = window;
                self.modal("Desktop Integration", 480., body, Some(footer), cx)
            }
        })
    }

    // ───────────────────────── keyboard shortcuts ─────────────────────────

    /// The Keyboard Shortcuts category: a search box over every command,
    /// with its keys to remove, add or reset.
    fn shortcuts_pane(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let query = self.inputs.get("shortcut_search").map(|i| i.read(cx).text()).unwrap_or_default();
        let q = query.trim().to_lowercase();
        let overrides = self.settings.key_bindings.clone();
        let mut list = div().flex().flex_col().px_4().pb_3();
        let mut group = "";
        let mut shown = 0;
        for c in keymap::COMMANDS {
            let keys = keymap::keys_for(c, &overrides);
            let hit = q.is_empty()
                || c.label.to_lowercase().contains(&q)
                || c.group.to_lowercase().contains(&q)
                || keys.iter().any(|k| keymap::shortcut(k).to_lowercase().contains(&q) || k.to_lowercase() == q);
            if !hit {
                continue;
            }
            if c.group != group {
                group = c.group;
                list = list.child(self.section(group));
            }
            shown += 1;
            list = list.child(self.shortcut_row(c, keys, overrides.contains_key(c.id), cx));
        }
        if shown == 0 {
            list = list.child(
                div()
                    .py_8()
                    .flex()
                    .justify_center()
                    .text_color(t.text_dim)
                    .child(format!("Nothing matches “{}”", query.trim())),
            );
        }
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .flex_1()
                    .h(px(30.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(px(7.))
                    .bg(t.surface_alt)
                    .border_1()
                    .border_color(t.border)
                    .children(
                        self.inputs
                            .get("shortcut_search")
                            .cloned()
                            .map(|e| self.search_field("shortcut_search", e, cx)),
                    ),
            )
            .when(!overrides.is_empty(), |d| {
                d.child(self.text_button(
                    "keys-reset-all",
                    "Reset All",
                    false,
                    |this, _, _, cx| {
                        this.settings.key_bindings.clear();
                        this.keymap_changed(Some("All shortcuts are back to their defaults".into()), cx);
                    },
                    cx,
                ))
            });
        let footer_text = match (&self.shortcut_note, self.capturing_key) {
            (_, Some(_)) => "Press the new key combination, or Esc to cancel".to_string(),
            (Some(n), None) => n.clone(),
            (None, None) => "+ adds a key, × removes one. Double-click the video for fullscreen.".to_string(),
        };
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .id("shortcut-list")
                            .flex_1()
                            .min_w_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.modal_scroll)
                            .child(list),
                    )
                    .child(scrollbar("shortcut-bar", &self.modal_scroll, t)),
            )
            .child(
                div()
                    .flex_none()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(t.border)
                    .text_size(px(12.))
                    .text_color(if self.capturing_key.is_some() { t.accent } else { t.text_dim })
                    .child(footer_text),
            )
            .into_any_element()
    }

    fn shortcut_row(
        &self,
        c: &'static Command,
        keys: Vec<String>,
        changed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let capturing = self.capturing_key == Some(c.id);
        let small_btn = |id: String, ic: Icon, size: f32| {
            div()
                .id(SharedString::from(id))
                .size(px(size))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .child(icon(ic, px(size * 0.6), t.text_dim))
        };
        let mut chips = div().flex().flex_wrap().items_center().justify_end().gap_1();
        for k in keys {
            let label = keymap::shortcut(&k);
            let k2 = k.clone();
            chips = chips.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .h(px(24.))
                    .pl_2()
                    .pr(px(2.))
                    .rounded(px(5.))
                    .bg(t.surface_alt)
                    .border_1()
                    .border_color(t.border)
                    .text_size(px(12.))
                    .child(label)
                    .child(
                        small_btn(format!("key-rm-{}-{k}", c.id), Icon::WindowClose, 18.)
                            .tooltip(super::widgets::tooltip("Remove this shortcut", t))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_key(c, &k2, cx))),
                    ),
            );
        }
        if capturing {
            chips = chips.child(
                div()
                    .h(px(24.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(t.accent)
                    .bg(t.accent_soft)
                    .text_color(t.accent)
                    .text_size(px(12.))
                    .child("Press a key…"),
            );
        } else {
            chips = chips.child(
                small_btn(format!("key-add-{}", c.id), Icon::Add, 24.)
                    .tooltip(super::widgets::tooltip("Add a shortcut", t))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.capturing_key = Some(c.id);
                        this.shortcut_note = None;
                        cx.notify();
                    })),
            );
        }
        div()
            .flex()
            .items_center()
            .gap_3()
            .py(px(4.))
            .pr(px(SCROLLBAR_W))
            .border_b_1()
            .border_color(t.border.opacity(0.4))
            .when(capturing, |d| d.bg(t.accent_soft.opacity(0.5)))
            .child(div().flex_1().min_w_0().text_size(px(13.)).child(c.label))
            .child(chips)
            .child(div().w(px(24.)).flex_none().when(changed, |d| {
                d.child(
                    small_btn(format!("key-reset-{}", c.id), Icon::Reset, 24.)
                        .tooltip(super::widgets::tooltip("Back to the default", t))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.settings.key_bindings.remove(c.id);
                            let k = c.keys.iter().map(|k| keymap::shortcut(k)).collect::<Vec<_>>().join(", ");
                            let k = if k.is_empty() { "no keys".to_string() } else { k };
                            this.keymap_changed(Some(format!("“{}” is back to {k}", c.label)), cx);
                        })),
                )
            }))
            .into_any_element()
    }

    fn remove_key(&mut self, c: &'static Command, key: &str, cx: &mut Context<Self>) {
        let mut keys = keymap::keys_for(c, &self.settings.key_bindings);
        keys.retain(|k| k != key);
        keymap::set_keys(c, keys, &mut self.settings.key_bindings);
        self.keymap_changed(Some(format!("Removed {} from “{}”", keymap::shortcut(key), c.label)), cx);
    }

    /// The keystroke recorded for the command the dialog is waiting on. The
    /// key moves there from any command that had it.
    pub fn capture_keystroke(&mut self, ks: &gpui::Keystroke, cx: &mut Context<Self>) {
        let Some(c) = self.capturing_key.take().and_then(keymap::command) else { return };
        let m = &ks.modifiers;
        if ks.key == "escape" && !(m.control || m.alt || m.shift || m.platform) {
            self.shortcut_note = None;
            cx.notify();
            return;
        }
        let key = ks.unparse();
        let mut moved_from = Vec::new();
        for other in keymap::COMMANDS.iter().filter(|o| o.id != c.id) {
            let mut keys = keymap::keys_for(other, &self.settings.key_bindings);
            let before = keys.len();
            keys.retain(|k| !keymap::same_keys(k, &key));
            if keys.len() != before {
                keymap::set_keys(other, keys, &mut self.settings.key_bindings);
                moved_from.push(format!("“{}”", other.label));
            }
        }
        let mut keys = keymap::keys_for(c, &self.settings.key_bindings);
        if !keys.iter().any(|k| keymap::same_keys(k, &key)) {
            keys.push(key.clone());
        }
        keymap::set_keys(c, keys, &mut self.settings.key_bindings);
        let mut note = format!("{} now does “{}”", keymap::shortcut(&key), c.label);
        if !moved_from.is_empty() {
            note.push_str(&format!(" (taken from {})", moved_from.join(", ")));
        }
        self.keymap_changed(Some(note), cx);
    }

    fn keymap_changed(&mut self, note: Option<String>, cx: &mut Context<Self>) {
        keymap::apply(cx, &self.settings.key_bindings);
        // The native menu reads its key equivalents when it is built.
        #[cfg(target_os = "macos")]
        super::actions::set_native_menus(cx);
        self.settings.save();
        self.shortcut_note = note;
        cx.notify();
    }

    pub(super) fn refresh_collection_thumbnail_quality(&mut self) {
        let old = self.settings.thumbnail_policy_context();
        self.settings.collection_thumbnail_overrides = match self.playlist_library.collection_thumbnail_overrides() {
            Ok(value) => value,
            Err(err) => {
                log::warn!("Could not read collection thumbnail quality: {err}");
                Default::default()
            }
        };
        self.settings.playlist_thumbnail_overrides = self.playlist_library.snapshot().thumbnail_quality;
        if old != self.settings.thumbnail_policy_context() {
            self.thumbnail_policy_changed();
        }
    }

    fn thumbnail_policy_changed(&mut self) {
        self.playlist_previews.profile_changed();
        self.cache_badges.invalidate_read_cache();
        self.collection_panel.invalidate_media_previews();
        self.trash_previews.clear();
    }

    fn collection_import_rules_dialog(
        &self,
        owner: Option<playlist::collections::CollectionId>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let parent = self.settings.import_rules();
        let body = if self.playlist_library.collection_id() != owner
            || owner.is_none()
            || self.playlist_library.is_temporary()
            || !self.playlist_library.writable
        {
            div().p_4().child("Reopen the collection for editing.").into_any_element()
        } else {
            match self.playlist_library.collection_import_overrides() {
                Ok(current) => {
                    macro_rules! rule {
                        ($field:ident, $label:literal, $parent:expr) => {{
                            let options = vec![
                                (format!("Inherit ({})", if $parent { "Enabled" } else { "Disabled" }), None),
                                ("Enabled".into(), Some(true)),
                                ("Disabled".into(), Some(false)),
                            ];
                            self.row(
                                $label,
                                None,
                                self.choice_impl(
                                    concat!("collection-import-", stringify!($field)),
                                    options,
                                    current.$field,
                                    move |this, value, cx| {
                                        if this.playlist_library.collection_id() != owner {
                                            return;
                                        }
                                        match this.playlist_library.collection_import_overrides() {
                                            Ok(mut overrides) => {
                                                overrides.$field = value;
                                                if let Err(err) =
                                                    this.playlist_library.set_collection_import_overrides(overrides)
                                                {
                                                    this.osd(
                                                        format!("Could not save collection import rules: {err}"),
                                                        cx,
                                                    );
                                                }
                                            }
                                            Err(err) => {
                                                this.osd(format!("Could not read collection import rules: {err}"), cx)
                                            }
                                        }
                                        cx.notify();
                                    },
                                    false,
                                    cx,
                                ),
                            )
                        }};
                    }
                    div()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(self.playlist_library.collection_label().to_owned())
                        .child("Inherit uses the global Import Rules setting.")
                        .child(self.section("Video thumbnails"))
                        .child(rule!(representative_thumbnail, "Playlist thumbnails", parent.representative_thumbnail))
                        .child(rule!(filmstrip, "Timeline filmstrip", parent.filmstrip))
                        .child(self.section("Audio waveforms"))
                        .child(rule!(waveform_audio, "Audio files", parent.waveform_audio))
                        .child(rule!(waveform_video, "Video files", parent.waveform_video))
                        .child(rule!(audio_sync, "Audio synchronization data", parent.audio_sync))
                        .child(self.section("Bitrate analysis"))
                        .child(rule!(bitrate_video, "Video bitrate", parent.bitrate_video))
                        .child(rule!(bitrate_audio, "Audio bitrate", parent.bitrate_audio))
                        .child(self.section("Source-resolution barcodes"))
                        .child(rule!(average_color, "Average color", parent.barcodes.average_color))
                        .child(rule!(compressed_frames, "Compressed frames", parent.barcodes.compressed_frames))
                        .child(rule!(dominant_colors, "Dominant colors", parent.barcodes.dominant_colors))
                        .child(rule!(average_brightness, "Average brightness", parent.barcodes.average_brightness))
                        .child(rule!(brightness_range, "Brightness range", parent.barcodes.brightness_range))
                        .child(rule!(saturation, "Color saturation", parent.barcodes.saturation))
                        .child(rule!(visual_complexity, "Visual complexity", parent.barcodes.visual_complexity))
                        .child(rule!(frame_difference, "Frame difference", parent.barcodes.frame_difference))
                        .child(rule!(tone_colors, "Color by tone", parent.barcodes.tone_colors))
                        .child(rule!(orange_teal, "Orange and teal", parent.barcodes.orange_teal))
                        .child(rule!(color_cast, "Color cast", parent.barcodes.color_cast))
                        .child(rule!(color_contrast, "Color contrast", parent.barcodes.color_contrast))
                        .child(
                            "Overrides are saved immediately. Collection-specific import behavior is not active yet.",
                        )
                        .into_any_element()
                }
                Err(err) => {
                    div().p_4().child(format!("Could not read collection import rules: {err}")).into_any_element()
                }
            }
        };
        let footer = self
            .text_button("collection-import-close", "Close", false, |this, _, w, cx| this.close_dialog(w, cx), cx)
            .into_any_element();
        self.modal("Collection import rules", 580., body, Some(footer), cx)
    }

    fn playlist_import_rules_dialog(
        &self,
        owner: Option<playlist::collections::CollectionId>,
        id: playlist::collections::PlaylistId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = if self.playlist_library.collection_id() != owner || !self.playlist_library.writable {
            div().p_4().child("Reopen the playlist for editing.").into_any_element()
        } else {
            match (
                self.playlist_library.collection_import_overrides(),
                self.playlist_library.playlist_browse_snapshot(id),
            ) {
                (Ok(collection), Some(snapshot)) => {
                    let parent = collection.resolve(self.settings.import_rules());
                    let current = snapshot.import_rules;
                    macro_rules! rule {
                        ($field:ident, $label:literal, $parent:expr) => {{
                            let options = vec![
                                (format!("Inherit ({})", if $parent { "Enabled" } else { "Disabled" }), None),
                                ("Enabled".into(), Some(true)),
                                ("Disabled".into(), Some(false)),
                            ];
                            self.row(
                                $label,
                                None,
                                self.choice_impl(
                                    concat!("playlist-import-", stringify!($field)),
                                    options,
                                    current.$field,
                                    move |this, value, cx| {
                                        if this.playlist_library.collection_id() != owner {
                                            return;
                                        }
                                        match this.playlist_library.playlist_browse_snapshot(id) {
                                            Some(snapshot) => {
                                                let mut overrides = snapshot.import_rules;
                                                overrides.$field = value;
                                                if let Err(err) =
                                                    this.playlist_library.set_playlist_import_overrides(id, overrides)
                                                {
                                                    this.osd(
                                                        format!("Could not save playlist import rules: {err}"),
                                                        cx,
                                                    );
                                                }
                                            }
                                            None => this.osd("Playlist no longer exists", cx),
                                        }
                                        cx.notify();
                                    },
                                    false,
                                    cx,
                                ),
                            )
                        }};
                    }
                    div()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(self.playlist_library.playlist_browse_name(id).unwrap_or_default().to_owned())
                        .child("Inherit uses the effective collection Import Rules setting.")
                        .child(self.section("Video thumbnails"))
                        .child(rule!(representative_thumbnail, "Playlist thumbnails", parent.representative_thumbnail))
                        .child(rule!(filmstrip, "Timeline filmstrip", parent.filmstrip))
                        .child(self.section("Audio waveforms"))
                        .child(rule!(waveform_audio, "Audio files", parent.waveform_audio))
                        .child(rule!(waveform_video, "Video files", parent.waveform_video))
                        .child(rule!(audio_sync, "Audio synchronization data", parent.audio_sync))
                        .child(self.section("Bitrate analysis"))
                        .child(rule!(bitrate_video, "Video bitrate", parent.bitrate_video))
                        .child(rule!(bitrate_audio, "Audio bitrate", parent.bitrate_audio))
                        .child(self.section("Source-resolution barcodes"))
                        .child(rule!(average_color, "Average color", parent.barcodes.average_color))
                        .child(rule!(compressed_frames, "Compressed frames", parent.barcodes.compressed_frames))
                        .child(rule!(dominant_colors, "Dominant colors", parent.barcodes.dominant_colors))
                        .child(rule!(average_brightness, "Average brightness", parent.barcodes.average_brightness))
                        .child(rule!(brightness_range, "Brightness range", parent.barcodes.brightness_range))
                        .child(rule!(saturation, "Color saturation", parent.barcodes.saturation))
                        .child(rule!(visual_complexity, "Visual complexity", parent.barcodes.visual_complexity))
                        .child(rule!(frame_difference, "Frame difference", parent.barcodes.frame_difference))
                        .child(rule!(tone_colors, "Color by tone", parent.barcodes.tone_colors))
                        .child(rule!(orange_teal, "Orange and teal", parent.barcodes.orange_teal))
                        .child(rule!(color_cast, "Color cast", parent.barcodes.color_cast))
                        .child(rule!(color_contrast, "Color contrast", parent.barcodes.color_contrast))
                        .child("Overrides are saved immediately. Playlist-specific import behavior is not active yet.")
                        .into_any_element()
                }
                (Err(err), _) => {
                    div().p_4().child(format!("Could not read collection import rules: {err}")).into_any_element()
                }
                (_, None) => div().p_4().child("Playlist no longer exists").into_any_element(),
            }
        };
        let footer = self
            .text_button("playlist-import-close", "Close", false, |this, _, w, cx| this.close_dialog(w, cx), cx)
            .into_any_element();
        self.modal("Playlist import rules", 580., body, Some(footer), cx)
    }

    fn collection_thumbnail_quality_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::engine::thumbnails::{ThumbnailFrequency as F, ThumbnailResolution as R};
        let owner = self.playlist_library.collection_id();
        let parent = self.settings.global_thumbnail_policy();
        let body = match self.playlist_library.collection_thumbnail_overrides() {
            Ok(current) => {
                let mut frequencies = vec![(format!("Use global setting ({:?})", parent.frequency), None)];
                frequencies.extend(
                    [
                        ("Low (0.5x)", F::Low),
                        ("Standard (1x)", F::Standard),
                        ("High (2x)", F::High),
                        ("Very High (3x)", F::VeryHigh),
                        ("Ultra (4x)", F::Ultra),
                    ]
                    .into_iter()
                    .map(|(label, value)| (label.into(), Some(value))),
                );
                let mut resolutions = vec![(format!("Use global setting ({:?})", parent.resolution), None)];
                resolutions.extend(
                    [
                        ("Low (160 x 90)", R::Low),
                        ("Standard (240 x 135)", R::Standard),
                        ("High (320 x 180)", R::High),
                        ("Very High (480 x 270)", R::VeryHigh),
                        ("Ultra (640 x 360)", R::Ultra),
                    ]
                    .into_iter()
                    .map(|(label, value)| (label.into(), Some(value))),
                );
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(self.playlist_library.collection_label().to_owned())
                    .child(self.row(
                        "Thumbnail frequency",
                        None,
                        self.choice_impl(
                            "collection-thumb-frequency",
                            frequencies,
                            current.frequency,
                            move |this, value, cx| {
                                if this.playlist_library.collection_id() != owner {
                                    return;
                                }
                                match this.playlist_library.collection_thumbnail_overrides() {
                                    Ok(mut overrides) => {
                                        overrides.frequency = value;
                                        this.save_collection_thumbnail_quality(overrides, cx);
                                    }
                                    Err(err) => {
                                        this.osd(format!("Could not read collection thumbnail quality: {err}"), cx)
                                    }
                                }
                            },
                            false,
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Thumbnail resolution",
                        None,
                        self.choice_impl(
                            "collection-thumb-resolution",
                            resolutions,
                            current.resolution,
                            move |this, value, cx| {
                                if this.playlist_library.collection_id() != owner {
                                    return;
                                }
                                match this.playlist_library.collection_thumbnail_overrides() {
                                    Ok(mut overrides) => {
                                        overrides.resolution = value;
                                        this.save_collection_thumbnail_quality(overrides, cx);
                                    }
                                    Err(err) => {
                                        this.osd(format!("Could not read collection thumbnail quality: {err}"), cx)
                                    }
                                }
                            },
                            false,
                            cx,
                        ),
                    ))
                    .child("Changes apply immediately. Existing cache files are kept.")
                    .into_any_element()
            }
            Err(err) => {
                div().p_4().child(format!("Could not read collection thumbnail quality: {err}")).into_any_element()
            }
        };
        let footer = self
            .text_button("collection-quality-close", "Close", false, |this, _, w, cx| this.close_dialog(w, cx), cx)
            .into_any_element();
        self.modal("Collection thumbnail quality", 580., body, Some(footer), cx)
    }

    fn save_collection_thumbnail_quality(
        &mut self,
        overrides: crate::playlist::collections::thumbnail_quality::ThumbnailOverrides,
        cx: &mut Context<Self>,
    ) {
        match self.playlist_library.set_collection_thumbnail_overrides(overrides) {
            Ok(()) => {
                self.refresh_collection_thumbnail_quality();
                self.update_thumbnails(self.in_fullscreen);
            }
            Err(err) => self.osd(format!("Could not save collection thumbnail quality: {err}"), cx),
        }
        cx.notify();
    }

    fn playlist_thumbnail_quality_dialog(
        &self,
        owner: Option<playlist::collections::CollectionId>,
        id: playlist::collections::PlaylistId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::engine::thumbnails::{ThumbnailFrequency as F, ThumbnailResolution as R};
        let parent = self.settings.collection_thumbnail_policy();
        let body = match self
            .playlist_library
            .playlist_browse_snapshot(id)
            .filter(|_| self.playlist_library.collection_id() == owner)
        {
            Some(snapshot) => {
                let current = snapshot.thumbnail_quality;
                let mut frequencies = vec![(format!("Inherit from collection ({:?})", parent.frequency), None)];
                frequencies.extend(
                    [
                        ("Low (0.5x)", F::Low),
                        ("Standard (1x)", F::Standard),
                        ("High (2x)", F::High),
                        ("Very High (3x)", F::VeryHigh),
                        ("Ultra (4x)", F::Ultra),
                    ]
                    .into_iter()
                    .map(|(label, value)| (label.into(), Some(value))),
                );
                let mut resolutions = vec![(format!("Inherit from collection ({:?})", parent.resolution), None)];
                resolutions.extend(
                    [
                        ("Low (160 x 90)", R::Low),
                        ("Standard (240 x 135)", R::Standard),
                        ("High (320 x 180)", R::High),
                        ("Very High (480 x 270)", R::VeryHigh),
                        ("Ultra (640 x 360)", R::Ultra),
                    ]
                    .into_iter()
                    .map(|(label, value)| (label.into(), Some(value))),
                );
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(self.playlist_library.playlist_browse_name(id).unwrap_or_default().to_owned())
                    .child(self.row(
                        "Thumbnail frequency",
                        None,
                        self.choice_impl(
                            "playlist-quality-frequency",
                            frequencies,
                            current.frequency,
                            move |this, value, cx| {
                                if this.playlist_library.collection_id() != owner {
                                    return;
                                }
                                match this.playlist_library.playlist_browse_snapshot(id) {
                                    Some(snapshot) => {
                                        let mut overrides = snapshot.thumbnail_quality;
                                        overrides.frequency = value;
                                        this.save_playlist_thumbnail_quality(id, overrides, cx);
                                    }
                                    None => this.osd("Playlist no longer exists", cx),
                                }
                            },
                            false,
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Thumbnail resolution",
                        None,
                        self.choice_impl(
                            "playlist-quality-resolution",
                            resolutions,
                            current.resolution,
                            move |this, value, cx| {
                                if this.playlist_library.collection_id() != owner {
                                    return;
                                }
                                match this.playlist_library.playlist_browse_snapshot(id) {
                                    Some(snapshot) => {
                                        let mut overrides = snapshot.thumbnail_quality;
                                        overrides.resolution = value;
                                        this.save_playlist_thumbnail_quality(id, overrides, cx);
                                    }
                                    None => this.osd("Playlist no longer exists", cx),
                                }
                            },
                            false,
                            cx,
                        ),
                    ))
                    .child("Changes apply immediately. Existing cache files are kept.")
                    .into_any_element()
            }
            None => div().p_4().child("Playlist no longer exists").into_any_element(),
        };
        let footer = self
            .text_button("playlist-quality-close", "Close", false, |this, _, w, cx| this.close_dialog(w, cx), cx)
            .into_any_element();
        self.modal("Playlist thumbnail quality", 580., body, Some(footer), cx)
    }

    fn save_playlist_thumbnail_quality(
        &mut self,
        id: playlist::collections::PlaylistId,
        overrides: crate::playlist::collections::thumbnail_quality::ThumbnailOverrides,
        cx: &mut Context<Self>,
    ) {
        let previous = self.playlist_library.playlist_browse_snapshot(id).map(|s| s.thumbnail_quality);
        match self.playlist_library.set_playlist_thumbnail_overrides(id, overrides) {
            Ok(()) => {
                self.refresh_parked_playlist_quality(id, previous);
                if self.playlist_library.active_playlist_id() == Some(id) {
                    self.refresh_collection_thumbnail_quality();
                    self.update_thumbnails(self.in_fullscreen);
                }
                self.collection_panel.invalidate_media_previews();
            }
            Err(err) => self.osd(format!("Could not save playlist thumbnail quality: {err}"), cx),
        }
        cx.notify();
    }

    fn source_barcode_recipe_rows(
        &self,
        mode: Option<crate::settings::TimelineVisualization>,
        index: usize,
        recipe: crate::settings::SourceBarcodeRecipe,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::settings::{SourceBarcodeHeight, SourceBarcodeSampling, SourceBarcodeWidth};
        let mut rows = div()
            .flex()
            .flex_col()
            .child(self.row(
                "Sampling frequency",
                Some("Requested source frames per video"),
                self.choice(
                    &format!("barcode-sampling-{index}"),
                    SourceBarcodeSampling::ALL.into_iter().map(|v| (format!("{v:?} ({})", v.count()), v)).collect(),
                    recipe.sampling,
                    move |t, v, _| t.settings.source_barcode_profiles.edit_recipe(mode, |r| r.sampling = v),
                    cx,
                ),
            ))
            .child(self.row(
                "Output width",
                Some("Raster width, independent of sampling frequency"),
                self.choice(
                    &format!("barcode-width-{index}"),
                    SourceBarcodeWidth::ALL.into_iter().map(|v| (format!("{} px", v.pixels()), v)).collect(),
                    recipe.width,
                    move |t, v, _| t.settings.source_barcode_profiles.edit_recipe(mode, |r| r.width = v),
                    cx,
                ),
            ));
        if mode.is_none() || mode.and_then(|m| recipe.dimensions(m)).is_some_and(|(_, h)| h > 1) {
            rows = rows.child(self.row(
                "Output height",
                Some("Only applies to multi-row barcodes"),
                self.choice(
                    &format!("barcode-height-{index}"),
                    SourceBarcodeHeight::ALL.into_iter().map(|v| (format!("{} px", v.pixels()), v)).collect(),
                    recipe.height,
                    move |t, v, _| t.settings.source_barcode_profiles.edit_recipe(mode, |r| r.height = v),
                    cx,
                ),
            ));
        }
        rows.into_any_element()
    }

    fn settings_dialog(&mut self, tab: usize, cx: &mut Context<Self>) -> AnyElement {
        if tab == SHORTCUTS_TAB {
            let pane = self.shortcuts_pane(cx);
            return self.tabbed_pane(
                "Preferences",
                820.,
                (self.settings.preferences_height.max(360.), true),
                (SETTINGS_TABS, tab, Dialog::Settings),
                pane,
                cx,
            );
        }
        let s = self.settings.clone();
        let system: Vec<String> = engine::system_languages().iter().map(|l| engine::language_name(l)).collect();
        let sub_langs_hint = format!(
            "Most preferred first, then your system's ({}). Shown by themselves when the audio is in another language",
            if system.is_empty() { "none found".to_string() } else { system.join(", ") }
        );
        let mut c = div().flex_1().min_w_0().px_5().pb_4().flex().flex_col();
        match tab {
            0 => {
                c = c
                    .child(self.section("Appearance"))
                    .child(self.row(
                        "Theme",
                        None,
                        self.choice(
                            "theme",
                            vec![
                                ("Follow system".into(), ThemeMode::System),
                                ("Dark".into(), ThemeMode::Dark),
                                ("Light".into(), ThemeMode::Light),
                            ],
                            s.theme,
                            |this, v, cx| {
                                this.settings.theme = v;
                                this.theme = match v {
                                    ThemeMode::Dark => super::theme::Theme::dark(),
                                    ThemeMode::Light => super::theme::Theme::light(),
                                    ThemeMode::System => this.theme,
                                };
                                cx.notify();
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Icons",
                        Some("Use your desktop's icon theme, or always the bundled Papirus icons"),
                        self.choice(
                            "icons",
                            vec![("Desktop theme".into(), IconTheme::System), ("Papirus".into(), IconTheme::Papirus)],
                            s.icon_theme,
                            |this, v, _| this.settings.icon_theme = v,
                            cx,
                        ),
                    ))
                    .child(self.toggle_row(
                        "menubar",
                        "Show menu bar",
                        Some("Hidden menus stay reachable with right-click"),
                        s.show_menubar,
                        |t, _| t.settings.show_menubar = !t.settings.show_menubar,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "osd",
                        "On-screen messages",
                        Some("Volume, seek position, track changes…"),
                        s.osd_messages,
                        |t, _| t.settings.osd_messages = !t.settings.osd_messages,
                        cx,
                    ))
                    .child(self.row(
                        "Hide controls after",
                        Some("In fullscreen and while the mouse is idle; off: the controls always show. For videos: sync and surveillance sequences keep their own (buttons in their timeline's header); right-click the control bar to change it for what plays"),
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(self.toggle(
                                "tg-autohide",
                                s.controls_autohide,
                                |t, _| t.settings.controls_autohide = !t.settings.controls_autohide,
                                cx,
                            ))
                            // The wait is set only while hiding is on.
                            .child(
                                div().when(!s.controls_autohide, |d| d.opacity(0.4)).child(self.stepper(
                                    "autohide",
                                    format!("{:.1} s", s.controls_autohide_secs),
                                    |t, d, _| {
                                        if t.settings.controls_autohide {
                                            t.settings.controls_autohide_secs =
                                                (t.settings.controls_autohide_secs + d as f64 * 0.5).clamp(0.5, 10.0)
                                        }
                                    },
                                    cx,
                                )),
                            )
                            .into_any_element(),
                    ))
                    .child(self.toggle_row(
                        "fs-controls-beside",
                        "Controls don't cover the picture",
                        Some("When the controls show, the picture moves up and shrinks to make room for them. For videos: sync and surveillance sequences keep their own"),
                        s.fullscreen_controls_beside,
                        |t, _| t.settings.fullscreen_controls_beside = !t.settings.fullscreen_controls_beside,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "fs-glass",
                        "Frosted glass under the fullscreen controls",
                        Some("The picture beneath the controls is blurred, fading in from their top, so they read better over a busy picture"),
                        s.fullscreen_glass,
                        |t, _| t.settings.fullscreen_glass = !t.settings.fullscreen_glass,
                        cx,
                    ))
                    .when(s.fullscreen_glass, |d| {
                        d.child(self.row(
                            "Glass darkness",
                            Some("How much the glass is darkened: more, the controls read better; less, more of the picture shows through"),
                            self.stepper(
                                "glass-darken",
                                format!("{:.0}%", s.fullscreen_glass_darken * 100.),
                                |t, d, cx| {
                                    let most = crate::ui::glass::DARKEN_MOST;
                                    let now = (t.settings.fullscreen_glass_darken * 20.).round() + d as f32;
                                    t.settings.fullscreen_glass_darken = (now / 20.).clamp(0., most);
                                    cx.notify();
                                },
                                cx,
                            ),
                        ))
                    })
                    .child(self.row(
                        "Music visualizer",
                        Some("While only sound plays: its spectrum around or under the cover art, over the cover blurred, rather than an empty screen"),
                        self.choice(
                            "music-visualizer-style",
                            {
                                use crate::settings::MusicVisualizerStyle as M;
                                vec![
                                    ("None".into(), None),
                                    ("Ribbon around the cover".into(), Some(M::Ribbon)),
                                    ("Ring around the cover".into(), Some(M::Ring)),
                                    ("Bars under the cover".into(), Some(M::Bars)),
                                    ("Spectrogram under the cover".into(), Some(M::Spectrogram)),
                                    ("Vectorscope beside the cover".into(), Some(M::Vectorscope)),
                                ]
                            },
                            s.music_visualizer.then_some(s.music_visualizer_style),
                            |t, v, _| {
                                t.settings.music_visualizer = v.is_some();
                                if let Some(style) = v {
                                    t.settings.music_visualizer_style = style;
                                }
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Cover art",
                        Some("How a sound file's cover art shows while it plays: not at all, in the middle on black, or in the middle over itself blurred, filling the area"),
                        self.choice(
                            "cover-art-view",
                            {
                                use crate::settings::CoverArtView as C;
                                vec![
                                    ("None".into(), C::Hide),
                                    ("In the middle".into(), C::Center),
                                    ("Over a blurred fill".into(), C::Blurred),
                                ]
                            },
                            s.cover_art_view,
                            |t, v, _| t.settings.cover_art_view = v,
                            cx,
                        ),
                    ))
                    .child(self.toggle_row(
                        "cover-title",
                        "Title under the cover art",
                        Some("A sound file's title, artist and album under its cover art; without a cover they are always in the middle"),
                        s.cover_art_title,
                        |t, _| t.settings.cover_art_title = !t.settings.cover_art_title,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "hideseek",
                        "Hide the seek bar while a timeline shows",
                        Some("A sequence's timeline has a playhead of its own: without the seek bar the picture gets more room"),
                        s.hide_seek_bar_with_timeline,
                        |t, _| t.settings.hide_seek_bar_with_timeline = !t.settings.hide_seek_bar_with_timeline,
                        cx,
                    ))
                    .child(self.section("Time"))
                    .child(self.toggle_row(
                        "remaining",
                        "Remaining time",
                        Some("The control bar shows the time left in place of the time now"),
                        s.show_remaining_time,
                        |t, _| t.settings.show_remaining_time = !t.settings.show_remaining_time,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "totaltime",
                        "Total time",
                        Some("The length under the time in the control bar"),
                        s.show_total_time,
                        |t, _| t.settings.show_total_time = !t.settings.show_total_time,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "framerate",
                        "Frame rate",
                        Some("Beside the time: the frame rate playing (orange a little below, red far below) and the one due"),
                        s.show_frame_rate,
                        |t, _| t.settings.show_frame_rate = !t.settings.show_frame_rate,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "precisetime",
                        "Precise time (to the frame)",
                        Some("Shows the time to the frame in the control bar and over the seek bar, and Jump to… takes it (hh:mm:ss:ff)"),
                        s.precise_time,
                        |t, _| t.settings.precise_time = !t.settings.precise_time,
                        cx,
                    ))
                    .child(self.section("Window"))
                    .child(self.toggle_row(
                        "fit",
                        "Resize window to fit video",
                        Some("Grows the window for larger videos; never shrinks it"),
                        s.fit_window_to_video,
                        |t, _| t.settings.fit_window_to_video = !t.settings.fit_window_to_video,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "followshape",
                        "Keep the window to the video's shape",
                        Some("Resizing the window keeps the picture without black bars around it; another file or a panel opened or closed resizes the window to fit"),
                        s.window_follows_video,
                        |t, _| t.settings.window_follows_video = !t.settings.window_follows_video,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "startfs",
                        "Start in fullscreen",
                        None,
                        s.start_fullscreen,
                        |t, _| t.settings.start_fullscreen = !t.settings.start_fullscreen,
                        cx,
                    ))
                    .child(self.section("Mouse"))
                    .child(self.toggle_row(
                        "clickpause",
                        "Click video to play/pause",
                        None,
                        s.single_click_pause,
                        |t, _| t.settings.single_click_pause = !t.settings.single_click_pause,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "dragvideo",
                        "Drag video to move window",
                        Some("Move the player window by dragging the video area"),
                        s.drag_video_to_move_window,
                        |t, _| {
                            t.settings.drag_video_to_move_window = !t.settings.drag_video_to_move_window;
                            t.window_move_origin = None;
                        },
                        cx,
                    ))
                    .child(self.toggle_row(
                        "dblfs",
                        "Double-click for fullscreen",
                        None,
                        s.double_click_fullscreen,
                        |t, _| t.settings.double_click_fullscreen = !t.settings.double_click_fullscreen,
                        cx,
                    ))
                    .child(self.row(
                        "Mouse wheel over videos",
                        Some("With sound, and over sound alone · Ctrl and the wheel: zoom for volume, volume for zoom"),
                        self.choice("wheel", wheel_choices(), s.scroll_action, |t, v, _| t.settings.scroll_action = v, cx),
                    ))
                    .child(self.row(
                        "Mouse wheel over videos without sound",
                        Some("Animations, image sequences, surveillance clips without a microphone"),
                        self.choice(
                            "wheel-silent",
                            wheel_choices(),
                            s.scroll_action_silent,
                            |t, v, _| t.settings.scroll_action_silent = v,
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Mouse wheel over multicam sequences",
                        Some("Surveillance cameras too"),
                        self.choice(
                            "wheel-multicam",
                            wheel_choices(),
                            s.scroll_action_multicam,
                            |t, v, _| t.settings.scroll_action_multicam = v,
                            cx,
                        ),
                    ));
                #[cfg(target_os = "linux")]
                if crate::integration::is_appimage() {
                    let integrated = crate::integration::is_integrated();
                    let integration_label = if integrated {
                        format!("{APP_DISPLAY_NAME} is in your application menu")
                    } else {
                        format!("Add {APP_DISPLAY_NAME} to your application menu")
                    };
                    c = c.child(self.section("Desktop integration")).child(
                        self.row(
                            &integration_label,
                            Some("Creates or removes a launcher for this AppImage"),
                            self.text_button(
                                "integrate",
                                if integrated { "Remove" } else { "Integrate" },
                                !integrated,
                                move |this, _, _, cx| {
                                    let r = if integrated {
                                        crate::integration::unintegrate().map(|_| "Integration removed".to_string())
                                    } else {
                                        crate::integration::integrate().map(|p| format!("Added {}", p.display()))
                                    };
                                    match r {
                                        Ok(m) => this.osd(m, cx),
                                        Err(e) => this.osd(format!("Failed: {e}"), cx),
                                    }
                                    cx.notify();
                                },
                                cx,
                            )
                            .into_any_element(),
                        ),
                    );
                }
                c = c.child(self.bar_controls_section(cx));
            }
            1 => {
                let video = s.timeline_thumbnails;
                let audio = s.timeline_waveform;
                let shown = s.visualization_enabled(false) || s.visualization_enabled(true);
                let playlist_memory = self.playlist_previews.decoded_preview_memory();
                let mut preview_memory = format!(
                    "This window · Timeline {} · Playlist {}",
                    format_size(self.thumbnails.decoded_preview_bytes()),
                    format_size(playlist_memory.decoded_bytes),
                );
                if playlist_memory.additional_prefetch_bytes > 0 {
                    preview_memory.push_str(&format!(
                        " · {} reserved for prefetch",
                        format_size(playlist_memory.additional_prefetch_bytes),
                    ));
                }
                c = c.w_full()
                    .child(self.section("Video thumbnails"))
                    .child(self.option_toggle(
                        "thumb-enabled", "Video thumbnails",
                        "Frames sampled from a video, used for the timeline preview, filmstrip and video barcodes, chapter pictures and playlist scrubbing.",
                        video, true, false, |t, _| t.settings.timeline_thumbnails = !t.settings.timeline_thumbnails, cx,
                    ))
                    .child(self.option_toggle(
                        "filmstrip-auto-playback", "Create automatically on playback",
                        "Sample the current video when playback starts, unless a filmstrip is already cached.",
                        s.filmstrip_auto_playback, video, true,
                        |t, _| t.settings.filmstrip_auto_playback = !t.settings.filmstrip_auto_playback, cx,
                    ))
                    .child(self.row(
                        "Sample between keyframes",
                        Some("Applies to thumbnails and video barcodes. Auto retries with intervening frames if the first pass finds fewer than half the requested samples."),
                        self.choice("thumbnail-non-keyframes", [
                            ("Off", crate::engine::thumbnails::FrameSampling::Fast),
                            ("Auto", crate::engine::thumbnails::FrameSampling::Auto),
                            ("On", crate::engine::thumbnails::FrameSampling::BetweenKeyframes),
                        ].into_iter().map(|(label, value)| (label.into(), value)).collect(), s.source_barcode_profiles.frame_sampling,
                            |t, mode, _| {
                                if t.settings.source_barcode_profiles.frame_sampling != mode {
                                    t.settings.source_barcode_profiles.frame_sampling = mode;
                                    t.thumbnail_policy_changed();
                                }
                            }, cx),
                    ))
                    .child(self.option_toggle(
                        "chapter-thumbnails", "Show in the chapter list", "Show a picture from each chapter next to its title, once the video has video thumbnails.",
                        s.chapter_thumbnails, video, true, |t, _| t.settings.chapter_thumbnails = !t.settings.chapter_thumbnails, cx,
                    ))
                    .child(self.section("Audio waveforms"))
                    .child(self.option_toggle(
                        "waveform-enabled", "Audio waveforms",
                        "Analyze how loud the audio is over time, for the waveform visualizations and the waveforms in the playlist.",
                        audio, true, false, |t, _| t.settings.timeline_waveform = !t.settings.timeline_waveform, cx,
                    ))
                    .child(self.option_toggle(
                        "half-waveform", "Half waveforms",
                        "Show only the louder side of the sound, from the bottom up at the full height, as Resolve can: quieter passages read better. In the seek bar, a sequence's timeline and its hover card.",
                        s.half_waveform, audio, true, |t, _| t.settings.half_waveform = !t.settings.half_waveform, cx,
                    ))
                    .child(self.option_toggle(
                        "waveform-playback-audio", "Analyze audio files on playback",
                        "Analyze music and other files without video when playback starts.",
                        s.waveform_on_playback(false), audio, true,
                        |t, _| t.settings.set_waveform_on_playback(false, !t.settings.waveform_on_playback(false)), cx,
                    ))
                    .child(self.option_toggle(
                        "waveform-playback-video", "Analyze videos on playback",
                        "Analyze the soundtrack when playback starts. A selected waveform visualization can request analysis either way.",
                        s.waveform_on_playback(true), audio, true,
                        |t, _| t.settings.set_waveform_on_playback(true, !t.settings.waveform_on_playback(true)), cx,
                    ))
                    .child(self.section("Bitrate analysis"))
                    .child(self.option_toggle(
                        "bitrate-auto-playback", "Analyze video bitrate on playback",
                        "Read the selected video stream in the background when its bitrate analysis is missing.",
                        s.bitrate_auto_playback, true, false,
                        |t, _| t.settings.bitrate_auto_playback = !t.settings.bitrate_auto_playback, cx,
                    ))
                    .child(self.section("Timeline"))
                    .child(self.option_toggle(
                        "timeline-hover-playhead", "Mark the previewed time",
                        "While hovering over the timeline, draw a line on the visualization where the previewed frame is.",
                        s.timeline_hover_playhead, shown, false, |t, _| t.settings.timeline_hover_playhead = !t.settings.timeline_hover_playhead, cx,
                    ))
                    .child(self.section("Timeline in a window"))
                    .child(self.option_toggle(
                        "thumb-hover", "Preview on hover", "Show the nearest video thumbnail above the timeline while hovering over it.",
                        s.timeline_hover_enabled(false), video, false,
                        |t, _| t.settings.set_timeline_hover(false, !t.settings.timeline_hover_enabled(false)), cx,
                    ))
                    .child(self.thumbnail_display_rows(true, false, cx))
                    .child(self.timeline_visualization_row(false, cx))
                    .child(self.visualization_number_row(false, false, cx))
                    .child(self.thumbnail_height_row(false, cx))
                    .child(self.option_toggle(
                        "thumb-adaptive", "Adapt height to window width", "Make the visualization lower in narrow windows.",
                        s.timeline_adaptive, s.visualization_enabled(false), false,
                        |t, _| t.settings.timeline_adaptive = !t.settings.timeline_adaptive, cx,
                    ))
                    .child(self.thumbnail_height_row(true, cx))
                    .child(self.section("Timeline in fullscreen"))
                    .child(self.option_choice("thumb-fullscreen-hover", "Preview on hover", "Show the nearest video thumbnail above the timeline while hovering over it.",
                        vec![("Same as in a window".into(), None), ("On".into(), Some(true)), ("Off".into(), Some(false))],
                        s.timeline_fullscreen_hover, video, |t, v, _| t.settings.timeline_fullscreen_hover = v, cx))
                    .child(self.thumbnail_display_rows(true, true, cx))
                    .child(self.timeline_visualization_row(true, cx))
                    .child(self.visualization_number_row(true, false, cx))
                    .child(self.visualization_number_row(true, true, cx))
                    .child(self.section("Thumbnail generation quality"))
                    .child(self.row(
                        "Thumbnail frequency", Some("Number of video samples relative to Standard. Existing filmstrip files are kept."),
                        self.choice("thumb-frequency", [
                            ("Low (0.5x)", crate::engine::thumbnails::ThumbnailFrequency::Low),
                            ("Standard (1x)", crate::engine::thumbnails::ThumbnailFrequency::Standard),
                            ("High (2x)", crate::engine::thumbnails::ThumbnailFrequency::High),
                            ("Very High (3x)", crate::engine::thumbnails::ThumbnailFrequency::VeryHigh),
                            ("Ultra (4x)", crate::engine::thumbnails::ThumbnailFrequency::Ultra),
                        ].into_iter().map(|(label, value)| (label.into(), value)).collect(), s.thumbnail_frequency,
                            |t, v, _| {
                                if t.settings.thumbnail_frequency != v {
                                    t.settings.thumbnail_frequency = v;
                                    t.thumbnail_policy_changed();
                                }
                            }, cx),
                    ))
                    .child(self.row(
                        "Thumbnail resolution", Some("Maximum thumbnail dimensions. Higher resolutions use more memory and disk space."),
                        self.choice("thumb-resolution", [
                            ("Low (160 x 90)", crate::engine::thumbnails::ThumbnailResolution::Low),
                            ("Standard (240 x 135)", crate::engine::thumbnails::ThumbnailResolution::Standard),
                            ("High (320 x 180)", crate::engine::thumbnails::ThumbnailResolution::High),
                            ("Very High (480 x 270)", crate::engine::thumbnails::ThumbnailResolution::VeryHigh),
                            ("Ultra (640 x 360)", crate::engine::thumbnails::ThumbnailResolution::Ultra),
                        ].into_iter().map(|(label, value)| (label.into(), value)).collect(), s.thumbnail_resolution,
                            |t, v, _| {
                                if t.settings.thumbnail_resolution != v {
                                    t.settings.thumbnail_resolution = v;
                                    t.thumbnail_policy_changed();
                                }
                            }, cx),
                    ))
                    .child(self.section("Thumbnail and waveform cache"))
                    .child(self.row(
                        "Cache directory",
                        Some(&s.thumbnail_cache_dir().display().to_string()),
                        div().flex().gap_2()
                            .child(self.text_button("thumbdir-reset", "Restore default", false, |t, _, _, cx| {
                                t.set_generation_cache_directory(None, cx);
                            }, cx))
                            .child(self.text_button("thumbdir", "Choose…", false, |_, _, w, cx| {
                                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: Some("Choose".into()),
                                });
                                cx.spawn_in(w, async move |this, cx| {
                                    if let Ok(Ok(Some(p))) = rx.await
                                        && let Some(p) = p.into_iter().next()
                                    {
                                        let _ = this.update(cx, |v, cx| {
                                            v.set_generation_cache_directory(Some(p), cx);
                                        });
                                    }
                                }).detach();
                            }, cx))
                            .into_any_element(),
                    ))
                    .child(self.row(
                        "Keep unused thumbnails for", None,
                        self.choice("thumb-days", [("7 days", 7), ("14 days", 14), ("30 days", 30), ("90 days", 90),
                            ("180 days", 180), ("1 year", 365), ("Forever", 0)].into_iter()
                            .map(|(label, value)| (label.into(), value)).collect(), s.thumbnail_cache_days,
                            |t, v, _| t.settings.thumbnail_cache_days = v, cx),
                    ))
                    .child(self.row(
                        "Maximum cache size", None,
                        self.choice("thumb-mb", [("256 MB", 256), ("512 MB", 512), ("1 GB", 1024), ("2 GB", 2048),
                            ("5 GB", 5120), ("10 GB", 10240), ("Unlimited", 0)].into_iter()
                            .map(|(label, value)| (label.into(), value)).collect(), s.thumbnail_cache_mb,
                            |t, v, _| t.settings.thumbnail_cache_mb = v, cx),
                    ))
                    .child(self.row(
                        "Surveillance cameras: keep the cache of deleted recordings for",
                        Some("Cameras delete their oldest recordings to make room. Their cache goes this long after NAVP first finds one missing; nothing counts as missing while the folder can't be reached."),
                        self.choice("cam-deleted-days", [("1 day", 1), ("2 days", 2), ("3 days", 3), ("5 days", 5),
                            ("1 week", 7), ("2 weeks", 14)].into_iter()
                            .map(|(label, value)| (label.into(), value)).collect(), s.surveillance_deleted_cache_days,
                            |t, v, _| t.settings.surveillance_deleted_cache_days = v, cx),
                    ))
                    .child(self.toggle_row(
                        "cam-cache-global", "Surveillance cameras' recordings follow the rules above", None,
                        !s.surveillance_cache_own,
                        |t, _| t.settings.surveillance_cache_own = !t.settings.surveillance_cache_own, cx,
                    ))
                    .when(s.surveillance_cache_own, |d| {
                        d.child(self.row(
                            "Keep their unused thumbnails for", None,
                            self.choice("cam-days", [("7 days", 7), ("14 days", 14), ("30 days", 30),
                                ("90 days", 90), ("1 year", 365), ("While they exist", 0)].into_iter()
                                .map(|(label, value)| (label.into(), value)).collect(), s.surveillance_cache_days,
                                |t, v, _| t.settings.surveillance_cache_days = v, cx),
                        ))
                        .child(self.row(
                            "Their maximum cache size", None,
                            self.choice("cam-mb", [("1 GB", 1024), ("2 GB", 2048), ("5 GB", 5120),
                                ("10 GB", 10240), ("20 GB", 20480), ("50 GB", 51200), ("Unlimited", 0)].into_iter()
                                .map(|(label, value)| (label.into(), value)).collect(), s.surveillance_cache_mb,
                                |t, v, _| t.settings.surveillance_cache_mb = v, cx),
                        ))
                    })
                    .child(self.row(
                        "Decoded thumbnail RAM budget", Some(&preview_memory),
                        self.choice("thumb-ram-mb", [("64 MiB", 64), ("128 MiB", 128), ("256 MiB", 256),
                            ("512 MiB", 512), ("1 GiB", 1024), ("2 GiB", 2048), ("4 GiB", 4096), ("8 GiB", 8192)]
                            .into_iter().map(|(label, value)| (label.into(), value)).collect(),
                            (s.thumbnail_decoded_ram_bytes() / (1024 * 1024)) as u32,
                            |t, v, _| t.settings.thumbnail_decoded_ram_mb = v, cx),
                    ))
                    .child(self.row(
                        "Keep unused synchronization data for", None,
                        self.choice("sync-days", sync_days_choices(), s.sync_cache_days,
                            |t, v, _| t.settings.sync_cache_days = v, cx),
                    ))
                    .child(self.row(
                        "Audio synchronization cache", Some(&self.thumbnails.sync_cache_label()),
                        self.text_button("sync-cache-clear", "Clear", false, |t, _, _, cx| {
                            t.thumbnails.clear_sync_cache(&t.settings);
                            cx.notify();
                        }, cx).into_any_element(),
                    ))
                    .child(self.row(
                        "Current cache size", Some(&self.thumbnails.cache_label()),
                        self.text_button("thumb-clear", "Clear cache", false, |t, _, _, cx| {
                            t.playlist_previews.clear();
                            t.playlist_bitrate.reset();
                            t.cancel_automatic_bitrate();
                            t.thumbnails.clear_cache(&t.settings);
                            cx.notify();
                        }, cx).into_any_element(),
                    ));
            }
            2 => {
                use crate::settings::PlaylistThumbnails;
                let video = s.timeline_thumbnails;
                let playlist_desc = match s.playlist_thumbnails {
                    PlaylistThumbnails::None => "Show only an icon for each item.",
                    PlaylistThumbnails::StaticInline => "Show one picture from each video next to its title.",
                    PlaylistThumbnails::Inline => {
                        "Show a picture next to each title. Moving the pointer across a row scrubs through its video thumbnails."
                    }
                    PlaylistThumbnails::InlineSide => {
                        "Show a picture next to each title and a larger preview on hover. Scrub across the row when filmstrip frames are available."
                    }
                    PlaylistThumbnails::Hover => {
                        "Show a large preview beside the playlist while scrubbing across a row."
                    }
                };
                let playlist_desc = if s.playlist_thumbnails.scrubbing() && !video {
                    format!("{playlist_desc} Scrubbing needs video thumbnails, which are turned off.")
                } else if s.playlist_thumbnails.scrubbing() {
                    format!("{playlist_desc} Scrubbing works on videos that have video thumbnails.")
                } else {
                    playlist_desc.to_string()
                };
                c = c
                    .child(self.section("Windowed"))
                    .child(self.toggle_row(
                        "playlist-window-visible",
                        "Show playlist",
                        None,
                        self.show_playlist,
                        |t, _| {
                            t.show_playlist = !t.show_playlist;
                            t.settings.set_playlist_visibility(false, t.show_playlist);
                            t.playlist_autohide_open = false;
                        },
                        cx,
                    ))
                    .child(self.toggle_row(
                        "playlist-window-autohide",
                        "Autohide playlist",
                        Some("Reveal the enabled playlist at the right edge."),
                        s.playlist_autohide,
                        |t, _| {
                            t.settings.set_playlist_autohide_for(false, !t.settings.playlist_autohide);
                            t.playlist_autohide_open = false;
                        },
                        cx,
                    ))
                    .child(self.section("Fullscreen"))
                    .child(self.toggle_row(
                        "playlist-fs-visible",
                        "Show playlist",
                        None,
                        s.fullscreen_playlist_initially_visible(),
                        |t, _| {
                            let visible = !t.settings.fullscreen_playlist_initially_visible();
                            t.settings.set_playlist_visibility(true, visible);
                            t.fs_playlist = visible;
                            t.playlist_autohide_open = false;
                        },
                        cx,
                    ))
                    .child(self.toggle_row(
                        "playlist-fs-autohide",
                        "Autohide playlist",
                        Some("Reveal the enabled playlist at the right edge in fullscreen."),
                        s.playlist_autohide_for(true),
                        |t, _| {
                            let enabled = t.settings.playlist_autohide_for(true);
                            t.settings.set_playlist_autohide_for(true, !enabled);
                            t.playlist_autohide_open = false;
                        },
                        cx,
                    ))
                    .child(self.section("Search"))
                    .child(self.toggle_row(
                        "wider_search_skips_camera_files",
                        "Leave camera files out of wider searches",
                        Some(
                            "Searching this collection or all collections skips files a camera or recorder \
                             numbered (C0001, DSC01234, GX010123): seldom looked for by name, and many.",
                        ),
                        s.wider_search_skips_camera_files,
                        |t, _| t.settings.wider_search_skips_camera_files = !t.settings.wider_search_skips_camera_files,
                        cx,
                    ))
                    .child(self.section("Playlist labels"))
                    .child(self.option_toggle(
                        "playlist-compact-title",
                        "Prefer media title without inline thumbnails",
                        "Use the custom or embedded title instead of the file name when available.",
                        s.playlist_compact_prefer_title,
                        true,
                        false,
                        |t, _| t.settings.playlist_compact_prefer_title = !t.settings.playlist_compact_prefer_title,
                        cx,
                    ))
                    .child(self.option_choice(
                        "playlist-inline-labels",
                        "Labels with inline thumbnails",
                        "Show the title, file name or both.",
                        vec![
                            ("Title".into(), crate::settings::PlaylistLabels::Title),
                            ("File name".into(), crate::settings::PlaylistLabels::FileName),
                            ("Title and file name".into(), crate::settings::PlaylistLabels::Both),
                        ],
                        s.playlist_inline_labels,
                        true,
                        |t, v, _| t.settings.playlist_inline_labels = v,
                        cx,
                    ))
                    .child(self.section("Thumbnail display"))
                    .child(self.playlist_mode_cards(PlaylistThumbnails::ALL.len(), cx))
                    .child(div().text_size(px(12.)).text_color(self.theme.text_dim).child(playlist_desc))
                    .child(self.section("Side preview size"))
                    .child(self.thumbnail_display_rows(false, false, cx))
                    .child(self.toggle_row(
                        "playlist-stream-info",
                        "Video/audio info on hover",
                        Some("The video's and sound's formats under the picture on hover (codec, size, frame rate, bits, channels)"),
                        s.playlist_hover_stream_info,
                        |t, _| t.settings.playlist_hover_stream_info = !t.settings.playlist_hover_stream_info,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "playlist-scrub-bitrate",
                        "Bitrate while scrubbing",
                        Some("Show video and audio bitrate from saved analysis beside the playlist."),
                        s.playlist_scrub_bitrate,
                        |t, _| t.settings.playlist_scrub_bitrate = !t.settings.playlist_scrub_bitrate,
                        cx,
                    ));
            }
            3 => {
                c = c
                    .child(self.section("Playback"))
                    .child(self.toggle_row(
                        "resume",
                        "Resume where you left off",
                        Some("Remembers the position of files you didn't finish"),
                        s.resume_playback,
                        |t, _| t.settings.resume_playback = !t.settings.resume_playback,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "startpaused",
                        "Start files paused",
                        Some("Opened files wait for Play instead of starting right away"),
                        s.start_paused,
                        |t, _| t.settings.start_paused = !t.settings.start_paused,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "keep-speed",
                        "Keep the speed for the next file",
                        Some("Off, another file starts at normal speed (1×); a file playing again in a loop keeps its speed"),
                        s.keep_speed_between_files,
                        |t, _| t.settings.keep_speed_between_files = !t.settings.keep_speed_between_files,
                        cx,
                    ))
                    .child(self.row(
                        "When switching playlists",
                        Some("Applies when entering a playlist without explicitly choosing an item."),
                        self.choice(
                            "playlist-entry-playback",
                            PlaylistEntryPlayback::choices(),
                            s.playlist_entry_playback,
                            |t, v, _| t.settings.playlist_entry_playback = v,
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "On application startup",
                        Some("Applies when restoring the previous playlist without opening files explicitly."),
                        self.choice(
                            "startup-playlist-playback",
                            PlaylistEntryPlayback::choices(),
                            s.startup_playlist_playback,
                            |t, v, _| t.settings.startup_playlist_playback = v,
                            cx,
                        ),
                    ))
                    .child(self.toggle_row(
                        "autonext",
                        "Play next item automatically",
                        None,
                        s.auto_play_next,
                        |t, _| t.settings.auto_play_next = !t.settings.auto_play_next,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "play_sub_playlists",
                        "Play on into sub-playlists",
                        Some("After a playlist's own items. Each playlist can choose otherwise (its menu)."),
                        s.play_sub_playlists,
                        |t, _| t.settings.play_sub_playlists = !t.settings.play_sub_playlists,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "hide_empty_folders",
                        "Hide empty folders",
                        Some("Subfolders of linked folders with no media in them or below them"),
                        s.hide_empty_folders,
                        |t, _| t.settings.hide_empty_folders = !t.settings.hide_empty_folders,
                        cx,
                    ))
                    .child(self.row(
                        "Opening files",
                        None,
                        self.choice(
                            "openmode",
                            vec![
                                ("Replaces the playlist".into(), OpenMode::Replace),
                                ("Adds to the playlist".into(), OpenMode::Append),
                            ],
                            s.open_mode,
                            |t, v, _| t.settings.open_mode = v,
                            cx,
                        ),
                    ))
                    .child(self.row(
                        &format!("When {APP_DISPLAY_NAME} is already open"),
                        Some("Opening files from a file manager or the command line"),
                        self.choice(
                            "whenrunning",
                            vec![
                                ("Open a new window".into(), RunningMode::NewWindow),
                                ("Add to playlist and play".into(), RunningMode::PlayNow),
                                ("Add to playlist".into(), RunningMode::Enqueue),
                                ("Replace playlist and play".into(), RunningMode::Replace),
                            ],
                            s.when_running,
                            |t, v, _| t.settings.when_running = v,
                            cx,
                        ),
                    ))
                    .child(self.toggle_row(
                        "tray",
                        "Keep running in the system tray",
                        Some(&format!("Closing the window leaves {APP_DISPLAY_NAME} in the tray, so files open almost instantly. Quit from the tray icon's menu")),
                        s.keep_in_tray,
                        |t, cx| {
                            t.settings.keep_in_tray = !t.settings.keep_in_tray;
                            super::shell::set_tray(&t.settings, t.settings.keep_in_tray, cx);
                        },
                        cx,
                    ))
                    .child(self.toggle_row(
                        "trayplay",
                        "Play in the background",
                        Some("Closing the window while a file is open hides it in the system tray, and playback goes on. The tray icon's menu then has Play/Pause, Previous and Next"),
                        s.tray_playback,
                        |t, cx| {
                            t.settings.tray_playback = !t.settings.tray_playback;
                            super::shell::set_tray(&t.settings, t.settings.tray_playback, cx);
                        },
                        cx,
                    ))
                    .child(self.row(
                        "While dragging the progress bar",
                        None,
                        self.choice(
                            "seekdrag",
                            vec![
                                ("Keep playing".into(), SeekDragMode::KeepPlaying),
                                ("Pause until released".into(), SeekDragMode::Pause),
                            ],
                            s.seek_drag,
                            |t, v, _| t.settings.seek_drag = v,
                            cx,
                        ),
                    ))
                    .child(self.toggle_row(
                        "exact",
                        "Exact seeking",
                        Some("Land on the exact frame instead of the nearest keyframe"),
                        s.exact_seeks,
                        |t, _| t.settings.exact_seeks = !t.settings.exact_seeks,
                        cx,
                    ))
                    .child(self.section("Steps"))
                    .child(self.row(
                        "Short seek",
                        Some("Left / Right"),
                        self.stepper(
                            "seek",
                            format!("{} s", s.seek_step),
                            |t, d, _| t.settings.seek_step = (t.settings.seek_step + d as f64).clamp(1.0, 60.0),
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Long seek",
                        Some("Ctrl + Left / Right"),
                        self.stepper(
                            "seekl",
                            format!("{} s", s.seek_step_large),
                            |t, d, _| {
                                t.settings.seek_step_large =
                                    (t.settings.seek_step_large + d as f64 * 10.0).clamp(10.0, 600.0)
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Volume step",
                        None,
                        self.stepper(
                            "vstep",
                            format!("{} %", s.volume_step),
                            |t, d, _| t.settings.volume_step = (t.settings.volume_step + d as f64).clamp(1.0, 20.0),
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Maximum volume",
                        Some("Above 100 % amplifies quiet media"),
                        self.stepper(
                            "vmax",
                            format!("{} %", s.max_volume),
                            |t, d, _| {
                                t.settings.max_volume = (t.settings.max_volume as i32 + d * 10).clamp(100, 150) as u32
                            },
                            cx,
                        ),
                    ))
                    .child(self.section("Screenshots"))
                    .child(
                        self.row(
                            "Save screenshots to",
                            Some(&s.screenshot_dir().display().to_string()),
                            self.text_button(
                                "shotdir",
                                "Choose…",
                                false,
                                |_this, _, w, cx| {
                                    let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                                        files: false,
                                        directories: true,
                                        multiple: false,
                                        prompt: Some("Choose".into()),
                                    });
                                    cx.spawn_in(w, async move |this, cx| {
                                        if let Ok(Ok(Some(p))) = rx.await
                                            && let Some(p) = p.into_iter().next()
                                        {
                                            let _ = this.update(cx, |v, cx| {
                                                v.settings.screenshot_dir = Some(p);
                                                v.apply_settings(cx);
                                            });
                                        }
                                    })
                                    .detach();
                                },
                                cx,
                            )
                            .into_any_element(),
                        ),
                    )
                    .child(self.row(
                        "Screenshot resolution",
                        Some(match s.screenshot_kind {
                            crate::engine::ScreenshotKind::Displayed => "The picture as prepared for the screen, every filter applied, at the size it is shown at (the screen's with \"Always prepare video at full resolution\")",
                            crate::engine::ScreenshotKind::Source => "Every filter applied, at the video's own size; a picture shown smaller is filtered again from the decoded one (while playing, the next picture). Never enlarged",
                            crate::engine::ScreenshotKind::Unprocessed => "The picture as it is in the file, at its own size, without any filter (while playing, the next picture)",
                        }),
                        self.choice(
                            "screenshot-kind",
                            vec![
                                ("Displayed video resolution".into(), crate::engine::ScreenshotKind::Displayed),
                                ("Source video resolution".into(), crate::engine::ScreenshotKind::Source),
                                ("Unprocessed frame".into(), crate::engine::ScreenshotKind::Unprocessed),
                            ],
                            s.screenshot_kind,
                            |t, v, _| t.settings.screenshot_kind = v,
                            cx,
                        ),
                    ))
                    .when(s.screenshot_kind != crate::engine::ScreenshotKind::Unprocessed, |d| {
                        d.child(self.toggle_row(
                            "screenshot-subs",
                            "Include subtitles in screenshots",
                            Some("The subtitles on screen are drawn into the screenshot, as large as they are shown"),
                            s.screenshot_subtitles,
                            |t, _| t.settings.screenshot_subtitles = !t.settings.screenshot_subtitles,
                            cx,
                        ))
                    })
                    .child(self.section("Image sequences"))
                    .child(self.toggle_row(
                        "imgseq",
                        "Import numbered images as a video",
                        Some("Images added to a playlist whose folder holds a run of them numbered without a gap (render_0001.png, render_0002.png …) are imported as one sequence, saved where NAVP saves sequences; the images stay as they are"),
                        s.image_sequences,
                        |t, _| {
                            t.settings.image_sequences = !t.settings.image_sequences;
                            t.settings.configure_navp_files();
                        },
                        cx,
                    ))
                    .child(self.row(
                        "Frame rate of new sequences",
                        Some("Each sequence can be set apart in its right-click panel in the playlist"),
                        self.choice(
                            "imgseqfps",
                            crate::image_sequence::RATES
                                .iter()
                                .map(|&r| (format!("{} fps", crate::image_sequence::rate_label(r)), r))
                                .collect(),
                            s.image_sequence_fps,
                            |t, v, cx| {
                                t.settings.image_sequence_fps = v;
                                t.apply_settings(cx);
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Images that make a sequence",
                        Some("Fewer numbered images in a row are left as they are"),
                        self.stepper(
                            "imgseqmin",
                            format!("{}", s.image_sequence_min_frames),
                            |t, d, _| {
                                t.settings.image_sequence_min_frames =
                                    (t.settings.image_sequence_min_frames as i32 + d).clamp(2, 1000) as u32;
                                t.settings.configure_navp_files();
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Images kept in memory",
                        Some(&{
                            let (n, bytes) = crate::engine::picture_cache::usage();
                            format!(
                                "Decoded images of the sequence playing, so stepping and looping don't read them again; when it is full, those farthest from the playhead give way. Now: {n} images, {}",
                                format_size(bytes as u64)
                            )
                        }),
                        self.choice(
                            "imgseqmem",
                            [0u32, 256, 512, 1024, 2048, 4096, 8192, 16384]
                                .iter()
                                .map(|&mb| {
                                    let label = match mb {
                                        0 => "None".to_owned(),
                                        mb if mb >= 1024 => format!("{} GB", mb / 1024),
                                        mb => format!("{mb} MB"),
                                    };
                                    (label, mb)
                                })
                                .collect(),
                            s.image_sequence_memory_mb,
                            |t, v, cx| {
                                t.settings.image_sequence_memory_mb = v;
                                t.apply_settings(cx);
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Behind transparent images",
                        Some("What shows through the transparent parts of images (and of videos with an alpha channel); each sequence can have its own in its right-click panel"),
                        self.backdrop_choice(
                            "backdrop",
                            s.backdrop,
                            s.backdrop_color,
                            |t, v, cx| {
                                t.settings.backdrop = v;
                                t.apply_settings(cx);
                                t.backdrop_changed();
                            },
                            cx,
                        ),
                    ))
                    .when(matches!(s.backdrop, crate::engine::Backdrop::Color(_)), |c| {
                        c.child(self.row(
                            "Color",
                            Some("As #rrggbb"),
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .size(px(20.))
                                        .rounded(px(4.))
                                        .border_1()
                                        .border_color(self.theme.border)
                                        .bg(gpui::rgb(s.backdrop_color)),
                                )
                                .child(self.input_box_width("backdrop_color", 110.))
                                .into_any_element(),
                        ))
                    })
                    .child(self.row(
                        "Images in linear light (EXR)",
                        Some("AgX shows renders as Blender does by default, highlights rolling off; Standard encodes them as sRGB, clipping above white"),
                        self.choice(
                            "linearview",
                            vec![
                                ("AgX".into(), crate::engine::LinearView::AgX),
                                ("Standard".into(), crate::engine::LinearView::Standard),
                            ],
                            s.linear_view,
                            |t, v, cx| {
                                t.settings.linear_view = v;
                                t.apply_settings(cx);
                                t.backdrop_changed();
                            },
                            cx,
                        ),
                    ));
            }
            4 => {
                c = c
                    .child(self.section("Decoding"))
                    .child(self.row("Hardware decoding", Some("Uses the GPU's video decoder (VA-API, NVDEC, D3D11, VideoToolbox); falls back to software automatically"), self.choice("hwdec", vec![("Automatic (above 1080p)".into(), HwDecode::Auto), ("Always".into(), HwDecode::Always), ("Off".into(), HwDecode::Off)], s.hwdec, |t, v, cx| {
                        t.settings.hwdec = v;
                        t.apply_settings(cx);
                        t.reload_current(cx);
                    }, cx)))
                    .children(self.hw_choice_rows(cx))
                    .child(self.row("Deinterlacing", Some("Automatic only processes interlaced material (DVDs, TV)"), self.choice("deint", vec![("Automatic".into(), Deinterlace::Auto), ("Always".into(), Deinterlace::On), ("Off".into(), Deinterlace::Off)], s.deinterlace, |t, v, _| t.settings.deinterlace = v, cx)))
                    .child(self.row(
                        "Log footage",
                        Some("Shows log recordings (S-Log3, V-Log, F-Log…) in normal colors. Automatic reads the camera's metadata (Sony). Files, folders, cameras, sequences and playlists can have their own: Video › Color Transform, or Interpret Footage in a playlist item's menu"),
                        {
                            let mut options = crate::engine::color::LogCurve::PAIRS
                                .into_iter()
                                .map(|(curve, gamut)| {
                                    let t = crate::engine::color::ColorTransform::Log { curve, gamut };
                                    (t.label(), t)
                                })
                                .collect::<Vec<_>>();
                            options.insert(0, ("Off".into(), crate::engine::color::ColorTransform::Off));
                            options.insert(0, ("Automatic (camera metadata)".into(), crate::engine::color::ColorTransform::Auto));
                            if !options.iter().any(|(_, t)| *t == s.color_transform) {
                                options.push((s.color_transform.label(), s.color_transform.clone()));
                            }
                            self.choice("color-transform", options, s.color_transform.clone(), |t, v, _| t.settings.color_transform = v, cx)
                        },
                    ))
                    .child(self.row(
                        "Log exposure",
                        Some("Exposure compensation for log footage, in stops (Sony recommends shooting S-Log3 +1.7 EV over: −1.7 brings it back). Levels can set their own: Video › Color Transform"),
                        self.stepper(
                            "log-exposure",
                            format!("{} EV", crate::engine::color::format_stops(s.log_exposure)),
                            |t, d, _| {
                                let thirds = (t.settings.log_exposure * 3.0).round() as i32 + d;
                                t.settings.log_exposure = crate::engine::color::stops(thirds.clamp(-12, 12) as f32 / 3.0);
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Creative look (LUT)",
                        Some("A .cube LUT made for Rec.709 pictures (film looks), applied after the color transform. Chosen in Video › Creative Look (LUT), for everything or for a file, folder, camera, sequence or playlist"),
                        {
                            let mut options = vec![("Off".to_owned(), crate::engine::color::Style::Off)];
                            for look in crate::engine::looks::Look::ALL {
                                options.push((look.name().to_owned(), crate::engine::color::Style::Builtin { look, amount: crate::engine::looks::DEFAULT_AMOUNT }));
                            }
                            if !options.iter().any(|(_, v)| *v == s.creative_style) {
                                options.push((s.creative_style.label(), s.creative_style.clone()));
                            }
                            self.choice("creative-look", options, s.creative_style.clone(), |t, v, _| t.settings.creative_style = v, cx)
                        },
                    ))
                    .child(self.row(
                        "Resolve: log footage through",
                        Some("What NAVP's Resolve script does with log clips of NAVP's timelines: NAVP's LUT on a node, or the clip's Input Color Space in a color managed project (DaVinci YRGB Color Managed; the script offers to switch the project), so the grade works in Resolve's own color space"),
                        self.choice(
                            "resolve-color",
                            vec![
                                ("NAVP's LUT on a node".to_owned(), false),
                                ("Resolve's color management".to_owned(), true),
                            ],
                            s.resolve_color_managed,
                            |t, v, _| t.settings.resolve_color_managed = v,
                            cx,
                        ),
                    ))
                    .when(!s.resolve_color_managed, |d| d.child(self.toggle_row("resolve-last-node", "Resolve: color transform on the last node", Some("NAVP's Resolve script puts the log-to-Rec.709 LUT on the clip's last node, after the grade (keep a free node before it: a node template, see the script). Off: on the first node"), s.resolve_transform_last_node, |t, _| t.settings.resolve_transform_last_node = !t.settings.resolve_transform_last_node, cx)))
                    .child(self.toggle_row("tonemap", "HDR tone mapping", Some("Converts HDR10/HLG to standard range so it doesn't look washed out"), s.tone_map_hdr, |t, _| t.settings.tone_map_hdr = !t.settings.tone_map_hdr, cx))
                    .child(self.section("Scaling"))
                    .child(self.row(
                        "Always prepare video at full resolution",
                        Some("Pictures are prepared for the whole screen and fitted to the window as they are shown, so maximizing, fullscreen or a camera made large (`) is sharp at once. Off, they are prepared for the window and blurred for a moment when it grows. Multicam prepares every camera that way, which takes a faster graphics card"),
                        div()
                            .flex()
                            .flex_col()
                            .items_end()
                            .gap_2()
                            .child(
                                div().flex().items_center().gap_2().child("Individual videos").child(self.toggle(
                                    "tg-full-single",
                                    s.full_resolution_single,
                                    |t, _| t.settings.full_resolution_single = !t.settings.full_resolution_single,
                                    cx,
                                )),
                            )
                            .child(
                                div().flex().items_center().gap_2().child("Multicam").child(self.choice(
                                    "full-multicam",
                                    {
                                        use crate::settings::MulticamFullResolution as M;
                                        vec![
                                            ("Off".into(), M::Off),
                                            ("Adaptive (the camera shown large)".into(), M::Adaptive),
                                            ("On (every camera)".into(), M::On),
                                        ]
                                    },
                                    s.full_resolution_multicam,
                                    |t, v, _| t.settings.full_resolution_multicam = v,
                                    cx,
                                )),
                            )
                            .into_any_element(),
                    ))
                    .child(self.row("Downscaling", Some("For pictures larger than the window"), self.choice("scale", vec![("Nearest neighbor".into(), ScaleQuality::Nearest), ("Linear".into(), ScaleQuality::Linear), ("Good (bicubic)".into(), ScaleQuality::Good), ("Best (Lanczos)".into(), ScaleQuality::Best)], s.scale_quality, |t, v, _| t.settings.scale_quality = v, cx)))
                    .children(self.upscaling_rows(cx));
            }
            5 => {
                let mut devs: Vec<(String, Option<String>)> = vec![("System default".into(), None)];
                devs.extend(self.audio_devices.iter().map(|d| (d.clone(), Some(d.clone()))));
                c = c
                    .child(self.section("Output"))
                    .child(self.row(
                        "Audio device",
                        None,
                        self.choice(
                            "adev",
                            devs,
                            s.audio_device.clone(),
                            |t, v, cx| {
                                t.settings.audio_device = v;
                                t.apply_settings(cx);
                                t.reload_current(cx);
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Channels",
                        Some("Auto sends surround sound to surround devices and downmixes otherwise"),
                        self.choice(
                            "chan",
                            vec![
                                ("Auto".into(), ChannelMode::Auto),
                                ("Stereo".into(), ChannelMode::Stereo),
                                ("Mono".into(), ChannelMode::Mono),
                                ("5.1".into(), ChannelMode::Surround51),
                                ("7.1".into(), ChannelMode::Surround71),
                            ],
                            s.channels,
                            |t, v, cx| {
                                t.settings.channels = v;
                                t.apply_settings(cx);
                                t.reload_current(cx);
                            },
                            cx,
                        ),
                    ))
                    .child(self.section("Tracks"))
                    .child(self.row(
                        "Preferred audio languages",
                        Some("Comma separated, most preferred first"),
                        self.input_box("audio_langs"),
                    ))
                    .child(self.section("Loudness"))
                    .child(div().pb_1().text_size(px(12.)).text_color(self.theme.text_dim).child(
                        "Files are measured once (with their waveform, or when first played) and played at the \
                             loudness of the period of the day (−14 LUFS: streaming services, −23: EBU R128 \
                             broadcast). Each file, folder, playlist… can play as recorded, with its full range or \
                             at a gain of its own instead: Audio › Sound Level…. Only playback: exports and a \
                             sequence's clips play as recorded.",
                    ))
                    .children(self.periods_editor(cx))
                    .child(self.row(
                        "The limiter may press peaks by",
                        Some(
                            "A quiet file with loud peaks (a knock, applause) is raised to the loudness above and \
                             its peaks pressed down by the limiter, at most this much; a file that would need more \
                             plays a little quieter instead. Less keeps more of the sound's dynamics.",
                        ),
                        self.choice(
                            "loudness-most-limiting",
                            vec![
                                ("Nothing (no limiting)".into(), 0i32),
                                ("Up to 3 dB".into(), 3),
                                ("Up to 6 dB (default)".into(), 6),
                                ("Up to 9 dB".into(), 9),
                                ("Up to 12 dB".into(), 12),
                            ],
                            s.loudness_most_limiting().round() as i32,
                            |t, v, cx| {
                                t.settings.loudness_most_limiting = v as f32;
                                t.apply_settings(cx);
                                t.media_settings_changed(cx);
                            },
                            cx,
                        ),
                    ))
                    .child(self.toggle_row(
                        "normalization-strip",
                        "Show normalization above the seek bar",
                        Some("How loud the file plays over time against the target, and where the limiter presses"),
                        s.show_normalization_strip,
                        |t, _| t.settings.show_normalization_strip = !t.settings.show_normalization_strip,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "limiter-meter",
                        "Show leveling beside the level meter",
                        Some(
                            "Two strips: how far the level is raised (up from the middle) or lowered (down) now, \
                             by the ride or the compressor; and the limiter pressing the peaks (from the top down)",
                        ),
                        s.show_limiter_meter,
                        |t, _| t.settings.show_limiter_meter = !t.settings.show_limiter_meter,
                        cx,
                    ))
                    .child(self.section("Processing"))
                    .child(self.toggle_row(
                        "norm",
                        "Even out loud and quiet passages",
                        Some("Within a file, as it plays (a dynamic normalizer)"),
                        s.audio_fx.normalize,
                        |t, _| {
                            t.settings.audio_fx.normalize = !t.settings.audio_fx.normalize;
                            t.player.set_audio_fx(t.settings.audio_fx.clone());
                        },
                        cx,
                    ));
            }
            6 => {
                c = c
                    .child(self.section("Tracks"))
                    .child(self.row("Preferred subtitle languages", Some(&sub_langs_hint), self.input_box("sub_langs")))
                    .child(self.toggle_row(
                        "subdef",
                        "Show subtitles",
                        Some("Remembered for later videos and launches. The subtitle button and menus change it too"),
                        s.show_subtitles,
                        |t, _| t.set_show_subtitles(!t.settings.show_subtitles),
                        cx,
                    ))
                    .child(self.toggle_row(
                        "subauto",
                        "Load matching subtitle files",
                        Some("movie.srt, movie.en.srt, Subs/movie.srt …"),
                        s.auto_load_subs,
                        |t, _| t.settings.auto_load_subs = !t.settings.auto_load_subs,
                        cx,
                    ))
                    .child(self.row(
                        "Text encoding",
                        Some("For old subtitle files that aren't UTF-8"),
                        self.input_box("sub_charset"),
                    ))
                    .child(self.section("Appearance"))
                    .child(self.row(
                        "Style",
                        None,
                        self.choice(
                            "substyle",
                            vec![
                                ("Outlined text".into(), SubStyle::Outline),
                                ("Text on dark box".into(), SubStyle::Box),
                            ],
                            s.sub_style,
                            |t, v, _| t.settings.sub_style = v,
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Font family",
                        Some("Leave empty for the default font; unknown names are not saved"),
                        {
                            let entered =
                                self.inputs.get("sub_font_family").map(|i| i.read(cx).text()).unwrap_or_default();
                            let candidate = entered.trim();
                            let status = if candidate.is_empty() {
                                let source = super::render::default_subtitle_font_source(cx);
                                Some((
                                    match source {
                                        super::render::DefaultFontSource::System => {
                                            format!("Default: {DEFAULT_SUB_FONT_FAMILY}")
                                        }
                                        super::render::DefaultFontSource::Bundled => {
                                            format!("Default: {DEFAULT_SUB_FONT_FAMILY} (using bundled {BUNDLED_SUB_FONT_FAMILY})")
                                        }
                                        super::render::DefaultFontSource::Unavailable => {
                                            format!("Default: {DEFAULT_SUB_FONT_FAMILY} (font unavailable)")
                                        }
                                    },
                                    source != super::render::DefaultFontSource::System,
                                ))
                            } else if super::render::subtitle_available_weights(candidate).is_empty() {
                                let replacement = if super::render::subtitle_available_weights("").is_empty() {
                                    format!("bundled {BUNDLED_SUB_FONT_FAMILY}")
                                } else {
                                    DEFAULT_SUB_FONT_FAMILY.to_owned()
                                };
                                Some((format!("Font not available (using {replacement})"), true))
                            } else {
                                None
                            };
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(self.font_family_picker(cx))
                                .when_some(status, |d, (message, warning)| {
                                    d.child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(if warning { self.theme.danger } else { self.theme.text_dim })
                                            .child(message),
                                    )
                                })
                                .into_any_element()
                        },
                    ))
                    .child(
                        self.row(
                            "Font weight",
                            Some("Only the weights supported by the selected font are offered"),
                            self.choice(
                                "subweight",
                                {
                                    let weights = super::render::subtitle_available_weights(&s.sub_font_family);
                                    // A variable font may expose hundreds of valid numeric
                                    // weights. Offer standard steps and the current
                                    // value so the menu remains manageable.
                                    if weights.len() > 40 {
                                        weights
                                            .into_iter()
                                            .filter(|w| w % 100 == 0 || *w == s.sub_font_weight)
                                            .collect::<Vec<_>>()
                                    } else {
                                        weights
                                    }
                                }
                                .into_iter()
                                .map(|weight| {
                                    let name = match weight {
                                        100 => "Thin",
                                        200 => "Extra Light",
                                        300 => "Light",
                                        400 => "Regular",
                                        500 => "Medium",
                                        600 => "Semibold",
                                        700 => "Bold",
                                        800 => "Extra Bold",
                                        900 => "Black",
                                        _ => "Weight",
                                    };
                                    (format!("{name} ({weight})"), weight)
                                })
                                .collect(),
                                s.sub_font_weight,
                                |this, weight, _| this.settings.sub_font_weight = weight,
                                cx,
                            ),
                        ),
                    )
                    .child(self.row(
                        "Size",
                        None,
                        self.stepper(
                            "subsize",
                            format!("{:.0} %", s.sub_scale * 100.0),
                            |t, d, _| t.settings.sub_scale = (t.settings.sub_scale + d as f32 * 0.1).clamp(0.3, 3.0),
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Subtitle position",
                        Some("Automatic uses the black bar when possible"),
                        self.choice(
                            "subposition",
                            vec![
                                ("Automatic".into(), SubPosition::Automatic),
                                ("Video picture".into(), SubPosition::VideoPicture),
                                ("Player window".into(), SubPosition::PlayerWindow),
                            ],
                            s.sub_position,
                            |t, v, _| t.settings.sub_position = v,
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Distance from bottom",
                        Some("Percentage of video picture height"),
                        self.stepper(
                            "submargin",
                            format!("{:.0} %", s.sub_margin * 100.0),
                            |t, d, _| t.settings.sub_margin = (t.settings.sub_margin + d as f32 * 0.01).clamp(0.0, 0.4),
                            cx,
                        ),
                    ));
            }
            8 => {
                c = c
                    .child(self.section("Network"))
                    .child(self.row(
                        "Read-ahead cache",
                        Some("How much of a stream to buffer"),
                        self.stepper(
                            "cache",
                            format!("{:.0} s", s.network_cache_secs),
                            |t, d, _| {
                                t.settings.network_cache_secs =
                                    (t.settings.network_cache_secs + d as f64 * 5.0).clamp(2.0, 300.0)
                            },
                            cx,
                        ),
                    ))
                    .child(self.section("DVD"))
                    .child(
                        self.row(
                            "Player region",
                            Some("Only needed for region-locked discs"),
                            self.choice(
                                "region",
                                (0..=8)
                                    .map(|r| (if r == 0 { "Automatic".to_string() } else { format!("Region {r}") }, r))
                                    .collect(),
                                s.dvd_region,
                                |t, v, _| t.settings.dvd_region = v,
                                cx,
                            ),
                        ),
                    );
            }
            10 => {
                let rules = s.import_rules();
                c = c
                    .child(self.section("Video thumbnails"))
                    .child(self.option_toggle(
                        "playlist-thumb-auto-video", "Playlist thumbnails",
                        "Create a representative picture for videos added to the playlist. Currently used by inline thumbnail modes.",
                        rules.representative_thumbnail, true, false,
                        |t, _| t.settings.playlist_thumbnail_auto_video = !t.settings.playlist_thumbnail_auto_video, cx,
                    ))
                    .child(self.option_toggle(
                        "filmstrip-auto-video", "Timeline filmstrip",
                        "Sample videos as they are added or probed in the playlist. Requires video thumbnails to be enabled.",
                        rules.filmstrip, true, false,
                        |t, _| t.settings.filmstrip_auto_video = !t.settings.filmstrip_auto_video, cx,
                    ))
                    .child(self.section("Audio waveforms"))
                    .child(self.option_toggle(
                        "waveform-auto-audio", "Audio files", "Analyze audio files added to the playlist.",
                        rules.waveform_audio, true, false,
                        |t, _| t.settings.set_waveform_on_import(false, !t.settings.waveform_auto_audio), cx,
                    ))
                    .child(self.option_toggle(
                        "waveform-auto-video", "Video files", "Analyze the soundtrack of videos added to the playlist.",
                        rules.waveform_video, true, false,
                        |t, _| t.settings.set_waveform_on_import(true, !t.settings.waveform_auto_video), cx,
                    ))
                    .child(self.option_toggle(
                        "audio-sync-import", "Audio synchronization data", "Prepare detailed audio data for synchronizing imported videos and audio recordings.",
                        rules.audio_sync, true, false,
                        |t, _| t.settings.audio_sync_import = !t.settings.audio_sync_import, cx,
                    ))
                    .child(self.section("Bitrate analysis"))
                    .child(self.option_toggle(
                        "bitrate-import-video", "Video bitrate", "Analyze the video stream of imported files.",
                        rules.bitrate_video, true, false,
                        |t, _| t.settings.bitrate_import_video = !t.settings.bitrate_import_video, cx,
                    ))
                    .child(self.option_toggle(
                        "bitrate-import-audio", "Audio bitrate", "Analyze the audio stream of imported files even when waveform generation is off.",
                        rules.bitrate_audio, true, false,
                        |t, _| t.settings.bitrate_import_audio = !t.settings.bitrate_import_audio, cx,
                    ))
                    .child(self.section("Source-resolution barcodes"))
                    .child(div().text_size(px(12.)).text_color(self.theme.text_dim)
                        .child("Selected barcodes are generated on import using source-resolution frames."));
                for (index, mode) in crate::settings::BarcodeImportRules::MODES.into_iter().enumerate() {
                    c = c.child(self.option_toggle(
                        &format!("import-barcode-{index}"),
                        mode.label(),
                        "Generate this barcode from source-resolution frames on import.",
                        rules.barcodes.enabled(mode),
                        true,
                        false,
                        move |t, _| {
                            let enabled = t.settings.barcode_import_rules.enabled(mode);
                            t.settings.barcode_import_rules.set_enabled(mode, !enabled);
                        },
                        cx,
                    ));
                }
            }
            11 => {
                let profiles = s.source_barcode_profiles;
                c = c
                    .child(self.section("Default source barcode quality"))
                    .child(div().text_size(px(12.)).text_color(self.theme.text_dim).child(
                        "Quality changes do not generate barcodes automatically. Existing cache files are kept.",
                    ))
                    .child(self.source_barcode_recipe_rows(None, 0, profiles.default, cx));
                for (index, mode) in crate::settings::BarcodeImportRules::MODES.into_iter().enumerate() {
                    let custom = profiles.override_for(mode).flatten();
                    c = c.child(self.section(mode.label())).child(self.row(
                        "Quality profile",
                        None,
                        self.choice(
                            &format!("barcode-profile-{index}"),
                            vec![("Use default".into(), false), ("Custom".into(), true)],
                            custom.is_some(),
                            move |t, enabled, _| {
                                let profiles = &mut t.settings.source_barcode_profiles;
                                let recipe = if enabled { profiles.recipe_for(mode) } else { None };
                                profiles.set_override(mode, recipe);
                            },
                            cx,
                        ),
                    ));
                    if let Some(recipe) = custom {
                        c = c.child(self.source_barcode_recipe_rows(Some(mode), index + 1, recipe, cx));
                    } else if let Some(recipe) = profiles.recipe_for(mode)
                        && let Some((w, h)) = recipe.dimensions(mode)
                    {
                        c = c.child(
                            div()
                                .text_size(px(12.))
                                .text_color(self.theme.text_dim)
                                .child(format!("{} samples, {w} x {h} px", recipe.sampling.count())),
                        );
                    }
                }
            }
            13 => {
                c = c
                    .child(self.section("Ask for a name for new"))
                    .child(self.toggle_row(
                        "ask-name-marker",
                        "Marker",
                        Some("Ctrl+M (or Alt+M) opens the new marker's settings to name it. With Shift, the other way round: Alt+Shift+M, Ctrl+Shift+M where there is no marker yet, or Shift-click in a menu"),
                        s.ask_names.marker,
                        |t, _| t.settings.ask_names.marker = !t.settings.ask_names.marker,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "ask-name-subclip",
                        "Subclip",
                        Some("Alt+B asks the new subclip's title; otherwise it is the file's name with a number. Alt+Shift+B and Shift-click do the other"),
                        s.ask_names.subclip,
                        |t, _| t.settings.ask_names.subclip = !t.settings.ask_names.subclip,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "ask-name-sequence",
                        "Sequence",
                        Some("Join asks the new sequence's name; otherwise it is \"Joined sequence\" with a number. Shift-click does the other"),
                        s.ask_names.sequence,
                        |t, _| t.settings.ask_names.sequence = !t.settings.ask_names.sequence,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "ask-name-sync",
                        "Multicam (synchronized by audio)",
                        Some("Synchronize by audio asks the new multicam's name; otherwise it is \"Synchronized sequence\" with a number. Shift-click does the other"),
                        s.ask_names.multicam_sync,
                        |t, _| t.settings.ask_names.multicam_sync = !t.settings.ask_names.multicam_sync,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "ask-name-time",
                        "Multicam (by time of day)",
                        Some("Arranging recordings by the times in their file names (surveillance cameras, dashcams) asks the new multicam's name; otherwise it is \"Camera sequence\" with a number. Shift-click does the other"),
                        s.ask_names.multicam_time,
                        |t, _| t.settings.ask_names.multicam_time = !t.settings.ask_names.multicam_time,
                        cx,
                    ));
            }
            12 | 14 => {
                use crate::engine::audio_alignment::ClipColor;
                let colors = |id: &str,
                              current: Option<ClipColor>,
                              set: fn(&mut crate::settings::Settings, Option<ClipColor>),
                              cx: &mut Context<Self>| {
                    let rgb_of = |color: ClipColor| super::sequence_view::clip_color(color.name()).unwrap_or(0x808080);
                    let options = std::iter::once(("Default".to_owned(), None, (0x4a6fa5, 0x4f8a5b)))
                        .chain(ClipColor::ALL.into_iter().map(|color| {
                            let rgb = rgb_of(color);
                            (color.name().to_owned(), Some(color), (rgb, rgb))
                        }))
                        .collect();
                    // The color itself before its name; Default is the
                    // lanes' own: blue for video above, green for sound
                    // below (as the timeline has them).
                    let swatch = |rgb: u32| div().flex_1().w_full().bg(gpui::rgb(rgb));
                    let square = div()
                        .size(px(16.))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .rounded(px(3.))
                        .overflow_hidden()
                        .border_1()
                        .border_color(self.theme.border);
                    let square = match current.and_then(|c| super::sequence_view::clip_color(c.name())) {
                        Some(rgb) => square.child(swatch(rgb)),
                        None => square.child(swatch(0x4a6fa5)).child(swatch(0x4f8a5b)),
                    };
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(square)
                        .child(self.swatch_choice(id, options, current, move |t, v, _| set(&mut t.settings, v), cx))
                        .into_any_element()
                };
                let menu = crate::engine::audio_alignment::scripts_menu_dir().map_or_else(
                    || "Resolve's scripts folder could not be found".to_owned(),
                    |dir| dir.display().to_string(),
                );
                use crate::settings::{GridCorner, SmallGridSize};
                let sizes = || {
                    vec![
                        ("Small".to_owned(), SmallGridSize::Small),
                        ("Medium".to_owned(), SmallGridSize::Medium),
                        ("Large".to_owned(), SmallGridSize::Large),
                    ]
                };
                let corners = || {
                    vec![
                        ("Bottom right".to_owned(), GridCorner::BottomRight),
                        ("Bottom left".to_owned(), GridCorner::BottomLeft),
                        ("Top right".to_owned(), GridCorner::TopRight),
                        ("Top left".to_owned(), GridCorner::TopLeft),
                    ]
                };
                if tab == 14 {
                    c = c
                    .child(self.section("Timeline"))
                    .child(self.row(
                        "Pictures in the timeline",
                        Some("In a sequence's camera lanes (tall enough for them)"),
                        self.choice(
                            "lane-thumbnails",
                            {
                                use crate::settings::LaneThumbnails as L;
                                vec![
                                    ("Don't show".into(), L::Off),
                                    ("At the clip's start and end".into(), L::ClipEnds),
                                    ("At the start and end in view".into(), L::VisibleEnds),
                                    ("All along the clip".into(), L::Along),
                                ]
                            },
                            s.lane_pictures(),
                            |t, v, _| {
                                t.settings.sequence_lane_waveform = t.settings.lane_waveform();
                                t.settings.sequence_lane_thumbnails = v;
                            },
                            cx,
                        ),
                    ))
                    .child(self.toggle_row(
                        "lane-waveform",
                        "Audio waveform in the timeline",
                        Some("Each clip's sound, beneath its pictures (below them when they go all along the clip)"),
                        s.lane_waveform(),
                        |t, _| {
                            t.settings.sequence_lane_waveform = !t.settings.lane_waveform();
                            t.settings.sequence_lane_thumbnails = t.settings.lane_pictures();
                        },
                        cx,
                    ))
                    .child(self.row(
                        "Follow the playhead again",
                        Some("The timeline pages along as the playhead leaves the view. Once you move the view yourself (drag, wheel, zoom, scroll bar), it stays there until then"),
                        self.choice(
                            "sequence-follow",
                            {
                                use crate::settings::TimelineFollow as F;
                                vec![
                                    ("4 s after moving the view".into(), F::Soon),
                                    ("At the next jump".into(), F::AfterJump),
                                    ("Never: only jumps out of view show the playhead".into(), F::OnlyJumps),
                                ]
                            },
                            s.sequence_follow,
                            |t, v, _| t.settings.sequence_follow = v,
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Picture under the pointer",
                        Some("Over the timeline, as the pointer moves along it. Kinetic scrolling: dragging the timeline, and as it glides on after"),
                        self.choice(
                            "hover-picture",
                            {
                                use crate::settings::HoverPicture as S;
                                vec![
                                    ("Show".into(), S::Show),
                                    ("Show, except during kinetic scrolling".into(), S::NotWhileScrolling),
                                    ("Hide".into(), S::Hide),
                                ]
                            },
                            s.sequence_hover_picture,
                            |t, v, _| t.settings.sequence_hover_picture = v,
                            cx,
                        ),
                    ))
                    .child(self.section("Camera grid"))
                    .child(self.toggle_row(
                        "sequence-track-info",
                        "Show extended info: synchronized sequences",
                        Some("Under each camera's name, what its file playing is: video codec, size, frame rate, bit depth and chroma, gamma and color space, bitrate, and its sound's"),
                        s.sequence_track_info,
                        |t, _| t.settings.sequence_track_info = !t.settings.sequence_track_info,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "surveillance-track-info",
                        "Show extended info: surveillance cameras",
                        Some("The same for sequences of surveillance cameras, kept apart from the synchronized ones'"),
                        s.surveillance_track_info,
                        |t, _| t.settings.surveillance_track_info = !t.settings.surveillance_track_info,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "sequence-wait-jump",
                        "Wait for every camera after a jump",
                        Some("Playback starts once every camera shows its picture there; off, slower cameras (4K decoded in software) join as they catch up"),
                        s.sequence_wait_on_jump,
                        |t, _| t.settings.sequence_wait_on_jump = !t.settings.sequence_wait_on_jump,
                        cx,
                    ))
                    .child(self.row(
                        "Small cameras in a window",
                        Some("With one camera shown large (`), how large the others are, and where"),
                        div()
                            .flex()
                            .gap_2()
                            .child(self.choice(
                                "small-grid-size",
                                sizes(),
                                s.sequence_small_grid.size,
                                |t, v, _| t.settings.sequence_small_grid.size = v,
                                cx,
                            ))
                            .child(self.choice(
                                "small-grid-corner",
                                corners(),
                                s.sequence_small_grid.corner,
                                |t, v, _| t.settings.sequence_small_grid.corner = v,
                                cx,
                            ))
                            .into_any_element(),
                    ))
                    .child(self.row(
                        "Small cameras in fullscreen",
                        Some("They stay above the controls while those show"),
                        div()
                            .flex()
                            .gap_2()
                            .child(self.choice(
                                "small-grid-size-fs",
                                sizes(),
                                s.sequence_small_grid_fullscreen.size,
                                |t, v, _| t.settings.sequence_small_grid_fullscreen.size = v,
                                cx,
                            ))
                            .child(self.choice(
                                "small-grid-corner-fs",
                                corners(),
                                s.sequence_small_grid_fullscreen.corner,
                                |t, v, _| t.settings.sequence_small_grid_fullscreen.corner = v,
                                cx,
                            ))
                            .into_any_element(),
                    ))
                    .child(self.section("Surveillance cameras"))
                    .child(self.row(
                        "Look for new recordings",
                        Some("How often a surveillance cameras' folder (a linked folder) is read while its playlist plays or its sequence is open. Automatic: every 5 seconds, every 30 seconds on a network share"),
                        self.choice(
                            "camera-refresh",
                            [("Automatic", 0), ("Every 5 seconds", 5), ("Every 10 seconds", 10),
                                ("Every 30 seconds", 30), ("Every minute", 60), ("Every 5 minutes", 300)]
                                .into_iter().map(|(label, value)| (label.to_owned(), value)).collect(),
                            s.camera_folder_refresh_secs,
                            |t, v, cx| {
                                t.settings.camera_folder_refresh_secs = v;
                                t.settings.save();
                                // The new pace from now on.
                                t.live_watch = Default::default();
                                cx.notify();
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Read the cameras' folder now", None,
                        self.text_button("camera-refresh-now", "Read now", false, |t, _, _, cx| {
                            t.refresh_camera_folder_now(cx);
                        }, cx).into_any_element(),
                    ))
                    .child(self.toggle_row(
                        "surveillance-sequence",
                        "Play recordings as sequences",
                        Some("A surveillance camera's file (Reolink) shows the camera's clock, the time of day and its detections, as a sequence with one camera"),
                        s.surveillance_as_sequence,
                        |t, _| t.settings.surveillance_as_sequence = !t.settings.surveillance_as_sequence,
                        cx,
                    ))
                    .child(self.row(
                        "Stream quality",
                        Some("Reolink records every moment twice: the main stream and a smaller copy, which decodes with far less effort (many cameras at once)"),
                        self.choice(
                            "stream-quality",
                            vec![
                                ("High (HQ)".to_owned(), crate::settings::StreamQuality::High),
                                ("Adaptive: low in the grid (AQ)".to_owned(), crate::settings::StreamQuality::Grid),
                                ("Low (LQ)".to_owned(), crate::settings::StreamQuality::Low),
                            ],
                            s.stream_quality,
                            |t, v, cx| {
                                t.settings.stream_quality = v;
                                t.settings.save();
                                cx.notify();
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Adaptive: low from",
                        Some("With Adaptive quality (AQ), grids this large or larger play every camera's smaller stream; smaller grids and one camera alone play the main stream. With one camera large, the small ones always play the smaller stream"),
                        self.choice(
                            "adaptive-low-cells",
                            vec![
                                ("2 × 1".to_owned(), 2),
                                ("2 × 2".to_owned(), 4),
                                ("3 × 2".to_owned(), 6),
                                ("3 × 3".to_owned(), 9),
                                ("4 × 4".to_owned(), 16),
                            ],
                            s.adaptive_low_cells,
                            |t, v, cx| {
                                t.settings.adaptive_low_cells = v;
                                t.settings.save();
                                cx.notify();
                            },
                            cx,
                        ),
                    ))
                    .child(self.section("Rough cut"))
                    .child(self.row(
                        "Reaction time",
                        Some("A cut recorded live goes this much earlier than the key was pressed"),
                        self.stepper(
                            "program-delay",
                            format!("{:.2} s", s.program_cut_delay),
                            |t, d, _| {
                                t.settings.program_cut_delay = (t.settings.program_cut_delay + d as f64 * 0.05).clamp(0.0, 1.0)
                            },
                            cx,
                        ),
                    ))
;
                } else {
                    c = c
                    .child(self.section("Applause track"))
                    .child(self.row(
                        "Fade in and out",
                        Some("How long each applause fades in and out on the audience track (applied by NAVP's Resolve script)"),
                        self.stepper(
                            "applause-fade",
                            format!("{:.1} s", s.applause_fade),
                            |t, d, _| t.settings.applause_fade = (t.settings.applause_fade + d as f64 * 0.5).clamp(0.0, 10.0),
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Shortest applause",
                        Some("Shorter bursts of noise are left out"),
                        self.stepper(
                            "applause-min",
                            format!("{:.0} s", s.applause_min),
                            |t, d, _| t.settings.applause_min = (t.settings.applause_min + d as f64).clamp(1.0, 30.0),
                            cx,
                        ),
                    ))
                    .child(self.section("Synchronized timelines"))
                    .child(div().text_size(px(12.)).text_color(self.theme.text_dim).child(
                        "Synchronize by audio makes a sequence in the playlist: an OpenTimelineIO (.otio) timeline that refers to \
                         the original files. Export (right-click in the playlist) puts it in a folder, with these files.",
                    ))
                    .child(self.toggle_row(
                        "sync-report",
                        "Synchronization report (.txt)",
                        Some("Tracks, what was placed how, drift, and the clips to check or place by hand"),
                        s.sync_report,
                        |t, _| t.settings.sync_report = !t.settings.sync_report,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "sync-by-look",
                        "Separate tracks per gamma and gamut",
                        Some("A camera's clips in another picture profile (S-Log3, S-Cinetone) on a track of their own; off, each camera on one track in order (Resolve can apply a LUT per clip)"),
                        s.sync_tracks_by_look,
                        |t, _| t.settings.sync_tracks_by_look = !t.settings.sync_tracks_by_look,
                        cx,
                    ))
                    .child(self.toggle_row(
                        "sync-names",
                        "Mark clip names",
                        Some("\"* \" for approximately placed clips, \"x \" for clips without a match. Resolve shows file names instead"),
                        s.sync_mark_names,
                        |t, _| t.settings.sync_mark_names = !t.settings.sync_mark_names,
                        cx,
                    ))
                    .child(self.section("DaVinci Resolve"))
                    .child(div().text_size(px(12.)).text_color(self.theme.text_dim).child(
                        "Resolve's timeline formats carry no clip colors, so NAVP writes them into the .otio file. \
                         One script, run from Workspace › Scripts › Edit › Not Another Video Player, asks which .otio to import (the last export \
                         comes first), brings it in with its media, colors the clips, adds the markers and transforms log footage \
                         (Preferences › Video › Decoding). A second one sets the Input Color Space of clips brought in without NAVP \
                         from their camera's metadata.",
                    ))
                    .child(self.row_with_extra(
                        "Keep NAVP's script in Resolve's Scripts menu",
                        Some(&menu),
                        self.icon_button(
                            "sync-resolve-copy-dir",
                            Icon::Copy,
                            "Copy the scripts folder path",
                            self.theme,
                            |t, _, _, cx| match crate::engine::audio_alignment::scripts_menu_dir() {
                                Some(dir) => {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(dir.display().to_string()));
                                    t.osd("Resolve's scripts folder path copied", cx);
                                }
                                None => t.osd("Resolve's scripts folder could not be found", cx),
                            },
                            cx,
                        )
                        .size(px(24.))
                        .into_any_element(),
                        "sync-resolve-menu",
                        s.sync_resolve_menu,
                        |t, cx| {
                            t.settings.sync_resolve_menu = !t.settings.sync_resolve_menu;
                            if t.settings.sync_resolve_menu {
                                let note = crate::settings::resolve_last_export_note();
                                match crate::engine::audio_alignment::install_resolve_script(Some(&note)) {
                                    Ok(_) => t.osd("NAVP's script is in Resolve's Workspace › Scripts › Edit › Not Another Video Player", cx),
                                    Err(err) => t.osd(format!("Could not install the Resolve script · {err:#}"), cx),
                                }
                            }
                        },
                        cx,
                    ))
                    .child(self.row(
                        "Resolve script (.py)",
                        Some("For Resolve on another computer, or to install it by hand"),
                        self.text_button("sync-resolve-save", "Save…", false, |t, _, _, cx| t.save_resolve_script(cx), cx)
                            .into_any_element(),
                    ))
                    .child(self.row(
                        "Input Color Space script (.py)",
                        Some("A second script in the same menu, for clips brought into Resolve without NAVP: sets the selected clips' Input Color Space from what the camera wrote into each (Sony's S-Log3, S-Log2, HLG), so log clips and others on one card need no guessing"),
                        self.text_button(
                            "sync-resolve-input-color-save",
                            "Save…",
                            false,
                            |t, _, _, cx| t.save_resolve_input_color_script(cx),
                            cx,
                        )
                        .into_any_element(),
                    ))
                    .child(self.row(
                        "Synchronized by audio",
                        None,
                        colors("sync-color-synced", s.sync_color_synced, |s, v| s.sync_color_synced = v, cx),
                    ))
                    .child(self.row(
                        "Approximate (*)",
                        Some("Placed by the camera clock, or only part of an edited clip matched"),
                        colors("sync-color-approximate", s.sync_color_approximate, |s, v| s.sync_color_approximate = v, cx),
                    ))
                    .child(self.row(
                        "Anchor placed by its clock",
                        Some("Placed by its device's clock; other clips were then found by sound from it"),
                        colors("sync-color-clock-anchor", s.sync_color_clock_anchor, |s, v| s.sync_color_clock_anchor = v, cx),
                    ))
                    .child(self.row(
                        "Synchronized to a clock anchor",
                        Some("In step by sound with a clip placed by its clock: on the timeline only as right as that clock"),
                        colors("sync-color-via-clock", s.sync_color_via_clock, |s, v| s.sync_color_via_clock = v, cx),
                    ))
                    .child(self.row(
                        "Not synchronized (x)",
                        None,
                        colors("sync-color-unmatched", s.sync_color_unmatched, |s, v| s.sync_color_unmatched = v, cx),
                    ))
                    .child(self.section("Analysis cache"))
                    .child(self.row(
                        "Keep unused synchronization data for",
                        None,
                        self.choice("sync-files-days", sync_days_choices(), s.sync_cache_days,
                            |t, v, _| t.settings.sync_cache_days = v, cx),
                    ))
                    .child(self.row(
                        "Audio synchronization cache",
                        Some(&self.thumbnails.sync_cache_label()),
                        self.text_button("sync-files-cache-clear", "Clear", false, |t, _, _, cx| {
                            t.thumbnails.clear_sync_cache(&t.settings);
                            cx.notify();
                        }, cx).into_any_element(),
                    ));
                }
            }
            _ => {
                c = c
                    .child(self.section("Performance"))
                    .child(self.row(
                        "Decoder threads",
                        Some("0 = automatic"),
                        self.stepper(
                            "threads",
                            if s.decoder_threads == 0 { "auto".into() } else { s.decoder_threads.to_string() },
                            |t, d, _| {
                                t.settings.decoder_threads = (t.settings.decoder_threads as i32 + d).clamp(0, 64) as u32
                            },
                            cx,
                        ),
                    ))
                    .child(self.section("Data"))
                    .child(
                        self.row(
                            "Data folder",
                            Some(&format!(
                                "Collections, playlists, markers, subclips and sequences: {}. Export puts subclips and sequences anywhere else",
                                crate::data_dir::data_dir().display()
                            )),
                            self.text_button(
                                "opendata",
                                "Open",
                                false,
                                |_, _, _, cx| {
                                    let d = crate::data_dir::data_dir();
                                    let _ = std::fs::create_dir_all(&d);
                                    cx.open_with_system(&d);
                                },
                                cx,
                            )
                            .into_any_element(),
                        ),
                    )
                    .child(
                        self.row(
                            "Configuration folder",
                            Some(&crate::settings::config_dir().display().to_string()),
                            self.text_button(
                                "opencfg",
                                "Open",
                                false,
                                |_, _, _, cx| {
                                    let d = crate::settings::config_dir();
                                    let _ = std::fs::create_dir_all(&d);
                                    cx.open_with_system(&d);
                                },
                                cx,
                            )
                            .into_any_element(),
                        ),
                    )
                    .child(
                        self.row(
                            "Forget resume positions",
                            None,
                            self.text_button(
                                "clrresume",
                                "Clear",
                                false,
                                |this, _, _, cx| {
                                    this.resume.clear();
                                    this.resume.save();
                                    this.osd("Resume positions cleared", cx);
                                },
                                cx,
                            )
                            .into_any_element(),
                        ),
                    )
                    .child(
                        self.row(
                            "Reset all preferences",
                            None,
                            self.text_button(
                                "reset",
                                "Reset",
                                false,
                                |this, _, w, cx| {
                                    let recent = std::mem::take(&mut this.settings.recent);
                                    let old_policy = this.settings.thumbnail_policy_context();
                                    let collection_thumbnail_overrides = this.settings.collection_thumbnail_overrides;
                                    this.settings = crate::settings::Settings {
                                        recent,
                                        collection_thumbnail_overrides,
                                        playlist_thumbnail_overrides: this.settings.playlist_thumbnail_overrides,
                                        ..Default::default()
                                    };
                                    if old_policy != this.settings.thumbnail_policy_context() {
                                        this.thumbnail_policy_changed();
                                    }
                                    this.show_playlist = this.settings.show_playlist;
                                    this.fs_playlist = this.settings.fullscreen_playlist_initially_visible();
                                    this.playlist_autohide_open = false;
                                    this.theme = super::theme::Theme::resolve(this.settings.theme, w);
                                    this.apply_settings(cx);
                                    this.osd("Preferences reset", cx);
                                },
                                cx,
                            )
                            .into_any_element(),
                        ),
                    );
            }
        }
        let height = self.settings.preferences_height.max(360.);
        self.tabbed_modal("Preferences", 820., (height, true), (SETTINGS_TABS, tab, Dialog::Settings), c, cx)
    }

    /// Preferences → Interface → "Control bar": which controls the bottom
    /// bar shows, and in what order (dragged). (From MavPlayer.)
    fn bar_controls_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let enabled = &self.settings.bar_controls;
        let mut col = div().flex().flex_col().child(self.section("Control bar")).child(
            div().pb_1().text_size(px(11.)).text_color(t.text_dim).child(
                "Drag to reorder. Play/Pause is always shown, and a window too narrow for all of them hides some until it is wider.",
            ),
        );
        let dragged = self.bar_drag.upgrade().map(|d| d.read(cx).control);
        for left in [true, false] {
            col = col.child(div().pt_2().text_size(px(12.)).text_color(t.text_dim).child(if left {
                "Left of the title"
            } else {
                "Right of the title"
            }));
            // Shown ones in their order, then the hidden ones.
            let on: Vec<BarControl> = enabled.iter().copied().filter(|c| c.on_left() == left).collect();
            let off = BarControl::ALL.into_iter().filter(|c| c.on_left() == left && !on.contains(c));
            let mut list = div().flex().flex_col();
            for (c, shown) in on.iter().map(|&c| (c, true)).chain(off.map(|c| (c, false))) {
                list = list.child(self.bar_control_row(c, shown, dragged == Some(c), cx));
            }
            let list = list.on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<BarControl>, window, cx| {
                if ev.drag(cx).on_left() != left {
                    return;
                }
                cx.set_active_drag_cursor_style(CursorStyle::ClosedHand, window);
                if let Some(drag) = this.bar_drag.upgrade() {
                    drag.update(cx, |d, _| d.list = ev.bounds);
                    this.drag_bar_control(ev.event.position.y, cx);
                }
            }));
            col = col.child(list);
        }
        col.into_any_element()
    }

    /// One control in the list. A shown one can be dragged to another place.
    fn bar_control_row(&self, c: BarControl, shown: bool, dragged: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let group = SharedString::from(format!("bar-row-{c:?}"));
        let dots = |n: usize| (0..n).map(|_| div().size(px(2.)).rounded(px(1.)));
        let grip = div().flex_none().w(px(7.)).flex().justify_between().when(shown, |d| {
            d.children((0..2).map(|_| {
                div().flex().flex_col().gap(px(3.)).children(dots(3).map(|dot| {
                    dot.bg(if dragged { t.accent } else { t.text_disabled })
                        .when(!dragged, |d| d.group_hover(group.clone(), |s| s.bg(t.text)))
                }))
            }))
        });
        let view = cx.entity().downgrade();
        div()
            .id(group.clone())
            .group(group)
            .relative()
            .flex()
            .items_center()
            .gap_3()
            .py_2()
            .border_b_1()
            .border_color(t.border.opacity(0.5))
            .when(dragged, |d| {
                d.text_color(t.accent).child(
                    div().absolute().top_0().bottom_0().left(px(-8.)).right(px(-8.)).rounded(px(7.)).bg(t.accent_soft),
                )
            })
            .child(grip)
            .child(div().flex_1().min_w_0().text_size(px(13.)).child(c.label()))
            .child(
                // Pressing the switch doesn't pick the row up.
                div()
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.toggle(format!("tg-bar-{c:?}"), shown, move |this, _| this.toggle_bar_control(c), cx)),
            )
            .when(shown, |d| {
                d.cursor(CursorStyle::OpenHand).on_drag(c, move |&control, _, window, cx| {
                    let drag = cx.new(|_| BarDrag { control, list: Bounds::default() });
                    view.update(cx, |this, cx| {
                        this.bar_drag = drag.downgrade();
                        this.scroll_while_dragging(window, cx);
                    })
                    .ok();
                    drag
                })
            })
            .into_any_element()
    }

    /// Puts the dragged control in the row at `y`. The rows change places while
    /// it is dragged, so it doesn't matter where it is let go.
    fn drag_bar_control(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let Some(drag) = self.bar_drag.upgrade() else { return };
        let BarDrag { control, list } = *drag.read(cx);
        if list.size.height <= px(0.) {
            return;
        }
        // The rows, hidden controls included, are all equally high.
        let rows = BarControl::ALL.iter().filter(|c| c.on_left() == control.on_left()).count();
        let row = (y - list.top()) / list.size.height * rows as f32;
        if place_bar_control(&mut self.settings.bar_controls, control, row.max(0.) as usize) {
            self.apply_settings(cx);
        }
    }

    /// Scrolls the page while a control is held near its top or bottom, until
    /// the drag ends.
    fn scroll_while_dragging(&self, window: &Window, cx: &mut Context<Self>) {
        const EDGE: f32 = 36.;
        const FASTEST: f32 = 9.;
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                let dragging = this.update_in(cx, |this, window, cx| {
                    let Some(drag) = this.bar_drag.upgrade() else { return false };
                    let y = window.mouse_position().y;
                    let (view, offset) = (this.options_scroll.bounds(), this.options_scroll.offset());
                    // How far into either edge the pointer is, down is positive.
                    let into =
                        (f32::from(y - view.bottom()) + EDGE).max(0.) - (f32::from(view.top() - y) + EDGE).max(0.);
                    let step = px((into / EDGE).clamp(-1., 1.) * FASTEST);
                    let scrolled = (offset.y - step).clamp(-this.options_scroll.max_offset().height, px(0.));
                    if scrolled != offset.y {
                        this.options_scroll.set_offset(gpui::point(offset.x, scrolled));
                        drag.update(cx, |d, _| d.list.origin.y += scrolled - offset.y);
                        this.drag_bar_control(y, cx);
                        cx.notify();
                    }
                    true
                });
                if !matches!(dragging, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Shows or hides `c` in the bottom bar. A control that comes back goes
    /// to its usual place among the others.
    fn toggle_bar_control(&mut self, c: BarControl) {
        let list = &mut self.settings.bar_controls;
        if let Some(i) = list.iter().position(|&x| x == c) {
            list.remove(i);
        } else {
            let rank = |x: BarControl| BarControl::ALL.iter().position(|&a| a == x).unwrap_or(usize::MAX);
            let at = list.iter().position(|&x| rank(x) > rank(c)).unwrap_or(list.len());
            list.insert(at, c);
        }
    }

    fn effects_dialog(&mut self, tab: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let fx = self.settings.audio_fx.clone();
        let mut c = div().flex_1().min_w_0().px_5().pb_4().flex().flex_col();
        let set_fx = |this: &mut Self, f: &dyn Fn(&mut AudioFx), cx: &mut Context<Self>| {
            f(&mut this.settings.audio_fx);
            this.player.set_audio_fx(this.settings.audio_fx.clone());
            cx.notify();
        };
        let _ = set_fx;
        match tab {
            0 => {
                let current_preset =
                    EQ_PRESETS.iter().position(|(_, g)| *g == fx.eq_db).map(|i| i as i32).unwrap_or(-1);
                let mut presets: Vec<(String, i32)> =
                    EQ_PRESETS.iter().enumerate().map(|(i, (n, _))| (n.to_string(), i as i32)).collect();
                if current_preset < 0 {
                    presets.insert(0, ("Custom".into(), -1));
                }
                let mut bands = div().flex().gap_1().h(px(220.)).mt_3();
                for (i, f) in EQ_BANDS.iter().enumerate() {
                    let g = fx.eq_db[i];
                    let label = if *f >= 1000.0 { format!("{}k", f / 1000.0) } else { format!("{f}") };
                    bands = bands.child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_1()
                            .child(div().text_size(px(10.)).text_color(t.text_dim).child(format!("{g:+.0}")))
                            .child(
                                div().flex_1().w_full().flex().flex_col().items_center().child(
                                    self.slider(
                                        SharedString::from(format!("eq-{i}")),
                                        (g + 12.0) / 24.0,
                                        true,
                                        t,
                                        move |this, v, _, cx| {
                                            this.settings.audio_fx.eq_db[i] = ((v * 24.0 - 12.0) * 2.0).round() / 2.0;
                                            this.settings.audio_fx.eq_enabled = true;
                                            this.player.set_audio_fx(this.settings.audio_fx.clone());
                                            cx.notify();
                                        },
                                        cx,
                                    )
                                    .h_auto()
                                    .flex_1(),
                                ),
                            )
                            .child(div().text_size(px(10.)).text_color(t.text_dim).child(label)),
                    );
                }
                c = c
                    .child(self.toggle_row(
                        "eqon",
                        "Enable equalizer",
                        None,
                        fx.eq_enabled,
                        |this, _| {
                            this.settings.audio_fx.eq_enabled = !this.settings.audio_fx.eq_enabled;
                            this.player.set_audio_fx(this.settings.audio_fx.clone());
                        },
                        cx,
                    ))
                    .child(self.row(
                        "Preset",
                        None,
                        self.choice(
                            "eqpreset",
                            presets,
                            current_preset,
                            |this, v, _| {
                                if v >= 0 {
                                    this.settings.audio_fx.eq_db = EQ_PRESETS[v as usize].1;
                                    this.settings.audio_fx.eq_enabled = true;
                                    this.player.set_audio_fx(this.settings.audio_fx.clone());
                                }
                            },
                            cx,
                        ),
                    ))
                    .child(
                        self.row(
                            &format!("Preamp  {:+.1} dB", fx.preamp_db),
                            None,
                            div()
                                .w(px(220.))
                                .child(self.slider(
                                    "preamp",
                                    (fx.preamp_db + 12.0) / 24.0,
                                    false,
                                    t,
                                    |this, v, _, cx| {
                                        this.settings.audio_fx.preamp_db = ((v * 24.0 - 12.0) * 2.0).round() / 2.0;
                                        this.player.set_audio_fx(this.settings.audio_fx.clone());
                                        cx.notify();
                                    },
                                    cx,
                                ))
                                .into_any_element(),
                        ),
                    )
                    .child(bands);
            }
            1 => {
                c = c
                    .child(self.section("Dynamics"))
                    .child(self.toggle_row(
                        "fxnorm",
                        "Normalize volume",
                        Some("Smooths out loudness differences"),
                        fx.normalize,
                        |this, _| {
                            this.settings.audio_fx.normalize = !this.settings.audio_fx.normalize;
                            this.player.set_audio_fx(this.settings.audio_fx.clone());
                        },
                        cx,
                    ))
                    .child(self.section("Stereo"))
                    .child(self.toggle_row(
                        "fxwide",
                        "Widen stereo",
                        None,
                        fx.stereo_widen,
                        |this, _| {
                            this.settings.audio_fx.stereo_widen = !this.settings.audio_fx.stereo_widen;
                            this.player.set_audio_fx(this.settings.audio_fx.clone());
                        },
                        cx,
                    ))
                    .child(self.toggle_row(
                        "fxswap",
                        "Swap left and right",
                        None,
                        fx.swap_channels,
                        |this, _| {
                            this.settings.audio_fx.swap_channels = !this.settings.audio_fx.swap_channels;
                            this.player.set_audio_fx(this.settings.audio_fx.clone());
                        },
                        cx,
                    ))
                    .child(self.toggle_row(
                        "fxkaraoke",
                        "Karaoke (reduce centred vocals)",
                        None,
                        fx.karaoke,
                        |this, _| {
                            this.settings.audio_fx.karaoke = !this.settings.audio_fx.karaoke;
                            this.player.set_audio_fx(this.settings.audio_fx.clone());
                        },
                        cx,
                    ));
            }
            _ => {
                let ad = self.player.audio_delay();
                let sd = self.sub_delay;
                let sp = self.player.speed();
                c = c
                    .child(self.section("Synchronization"))
                    .child(self.row(
                        "Audio delay",
                        Some("Positive = audio later"),
                        self.stepper(
                            "adelay",
                            format!("{:+.0} ms", ad * 1000.0),
                            |this, d, _| {
                                let v = this.player.audio_delay() + d as f64 * 0.05;
                                this.player.set_audio_delay(v);
                            },
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Subtitle delay",
                        Some("Positive = subtitles later"),
                        self.stepper(
                            "sdelay",
                            format!("{:+.0} ms", sd * 1000.0),
                            |this, d, _| this.sub_delay += d as f64 * 0.05,
                            cx,
                        ),
                    ))
                    .child(self.row(
                        "Playback speed",
                        Some("Pitch is preserved"),
                        self.stepper(
                            "speed",
                            format!("{sp:.2}×"),
                            |this, d, _| {
                                let v = ((this.player.speed() + d as f64 * 0.05) * 100.0).round() / 100.0;
                                this.player.set_speed(v);
                            },
                            cx,
                        ),
                    ));
            }
        }
        self.tabbed_modal("Effects & Filters", 760., (480., false), (EFFECT_TABS, tab, Dialog::Effects), c, cx)
    }

    fn media_info_dialog(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        // In a sequence: the chosen camera's file.
        let st = self.sequence_chosen_player().state();
        let camera = self.sequence_chosen_name();
        let kv = |k: &str, v: String| {
            div()
                .flex()
                .py(px(3.))
                .child(div().w(px(160.)).flex_none().text_size(px(12.)).text_color(t.text_dim).child(k.to_string()))
                .child(div().flex_1().min_w_0().text_size(px(13.)).child(v))
                .into_any_element()
        };
        let mut c = div().p_4().flex().flex_col();
        let Some(m) = st.media.clone() else {
            return self.modal(
                "Media Information",
                640.,
                div().p_4().child("Nothing is playing.").into_any_element(),
                None,
                cx,
            );
        };
        c = c.child(self.section("General"));
        if let Some(camera) = camera {
            c = c.child(kv("Camera", camera));
        }
        if let Some(src) = &st.source {
            c = c.child(kv(
                "Source",
                match src {
                    engine::MediaSource::File(p) => p.display().to_string(),
                    engine::MediaSource::Url(u) => u.clone(),
                    engine::MediaSource::Dvd { path, title: 0, .. } => format!("DVD {path} (with menus)"),
                    engine::MediaSource::Dvd { path, title, .. } => format!("DVD {path}, title {title}"),
                    engine::MediaSource::Cd { device, track } => format!("Audio CD {device}, track {track}"),
                },
            ));
        }
        c = c.child(kv("Container", format!("{} ({})", m.format_long_name, m.format_name)));
        if m.duration > 0.0 {
            c = c.child(kv("Duration", format_time(m.duration)));
        }
        if let Some(sz) = m.file_size {
            c = c.child(kv("Size", format_size(sz)));
        }
        if m.bitrate > 0 {
            c = c.child(kv("Overall bitrate", format!("{:.0} kbit/s", m.bitrate as f64 / 1000.0)));
        }
        if !m.chapters.is_empty() {
            c = c.child(kv("Chapters", m.chapters.len().to_string()));
        }
        for kind in [TrackKind::Video, TrackKind::Audio, TrackKind::Subtitle] {
            let tracks: Vec<_> = m.tracks_of(kind).collect();
            if tracks.is_empty() {
                continue;
            }
            c = c.child(self.section(match kind {
                TrackKind::Video => "Video",
                TrackKind::Audio => "Audio",
                TrackKind::Subtitle => "Subtitles",
            }));
            for (n, tr) in tracks.iter().enumerate() {
                let mut desc = vec![tr.codec.clone()];
                if tr.width > 0 {
                    desc.push(format!("{}×{}", tr.width, tr.height));
                }
                if tr.fps > 0.0 && !tr.is_cover_art {
                    desc.push(format!("{:.3} fps", tr.fps));
                }
                if tr.channels > 0 {
                    desc.push(tr.channel_layout.clone());
                }
                if tr.sample_rate > 0 {
                    desc.push(format!("{} Hz", tr.sample_rate));
                }
                if tr.bitrate > 0 {
                    desc.push(format!("{:.0} kbit/s", tr.bitrate as f64 / 1000.0));
                }
                if let Some(l) = &tr.language {
                    desc.push(engine::language_name(l));
                }
                if tr.is_cover_art {
                    desc.push("cover art".into());
                }
                let label = tr.title.clone().unwrap_or_else(|| format!("Track {}", n + 1));
                c = c.child(kv(&label, desc.join(" · ")));
            }
        }
        if let Some(camera) = &m.camera {
            c = c.child(self.section("Camera metadata"));
            for (label, value) in [
                ("Manufacturer", &camera.manufacturer),
                ("Camera model", &camera.model),
                ("Capture gamma", &camera.capture_gamma),
                ("Capture gamut", &camera.capture_gamut),
                ("Coding equations", &camera.coding_equations),
                ("Capture FPS", &camera.capture_fps),
                ("Recording codec", &camera.codec),
                ("Lens model", &camera.lens_model),
            ] {
                if let Some(value) = value {
                    c = c.child(kv(label, value.clone()));
                }
            }
            let source = if camera.embedded {
                format!("Embedded MP4 XML: {}", camera.source.display())
            } else {
                camera.source.display().to_string()
            };
            c = c.child(kv("Metadata source", source));
        }
        c = c.child(self.section("Playback"));
        if let Some(v) = &st.video {
            c = c.child(kv(
                "Video decoder",
                format!(
                    "{}{}",
                    v.decoder,
                    v.hwdec.as_ref().map(|h| format!(" (hardware: {h})")).unwrap_or_else(|| " (software)".into())
                ),
            ));
            if !v.pix_fmt.is_empty() {
                let mut pf = vec![v.pix_fmt.clone()];
                if !v.color.is_empty() {
                    pf.push(v.color.clone());
                }
                if v.hdr {
                    pf.push("HDR".into());
                }
                c = c.child(kv("Pixel format", pf.join(" · ")));
            }
            c = c.child(kv(
                "Displayed size",
                format!("{}×{} (aspect {:.3})", self.frame_size.0, self.frame_size.1, v.display_aspect),
            ));
        }
        if let Some(a) = &st.audio {
            c = c.child(kv(
                "Audio decoder",
                format!("{} · {} Hz {} {}", a.decoder, a.in_rate, a.in_layout, a.in_format),
            ));
            c = c.child(kv("Audio output", format!("{} · {} Hz · {} ch", a.device, a.out_rate, a.out_channels)));
        }
        c = c
            .child(kv("Frames", format!("{} decoded, {} dropped", st.decoded_frames, st.dropped_frames)))
            .child(kv("Buffered", format!("{:.1} s", st.cache_secs)));
        if !m.metadata.is_empty() {
            c = c.child(self.section("Tags"));
            for (k, v) in m.metadata.iter().take(40) {
                c = c.child(kv(k, v.clone()));
            }
        }
        self.modal("Media Information", 680., c.into_any_element(), None, cx)
    }

    fn disc_dialog(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let drives = disc::optical_drives();
        let selected = self.disc_scan.as_ref().map(|(p, _)| p.clone());
        let mut c = div().p_4().flex().flex_col().gap_2();
        c = c.child(self.section("Source"));
        if drives.is_empty() {
            c = c.child(div().text_size(px(13.)).text_color(t.text_dim).child(
                "No disc drives were found. You can open a DVD folder (VIDEO_TS), a DVD ISO image or an audio CD image (.cue) instead.",
            ));
        }
        for d in drives {
            let p = d.path.clone();
            let sel = selected.as_deref() == Some(d.path.as_str());
            c = c.child(
                div()
                    .id(SharedString::from(format!("drive-{}", d.path)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(36.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if sel { t.accent } else { t.border })
                    .when(sel, |d| d.bg(t.accent_soft))
                    .hover(|s| s.bg(t.hover))
                    .child(icon(Icon::Disc, px(18.), t.text))
                    .child(div().flex_1().text_size(px(13.)).child(d.label.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| this.scan_disc(p.clone(), cx))),
            );
        }
        c = c.child(
            div()
                .flex()
                .gap_2()
                .child(self.text_button(
                    "disc-folder",
                    "Open DVD Folder…",
                    false,
                    |this, _, w, cx| this.pick_disc(true, w, cx),
                    cx,
                ))
                .child(self.text_button(
                    "disc-iso",
                    "Open Disc Image…",
                    false,
                    |this, _, w, cx| this.pick_disc(false, w, cx),
                    cx,
                )),
        );
        let note = |text: String, color| div().text_size(px(13.)).text_color(color).child(text);
        let row = |id: String| {
            div()
                .id(SharedString::from(id))
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .h(px(34.))
                .flex_none()
                .rounded(px(7.))
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
        };
        let mut footer = div().flex().gap_2();
        match self.disc_scan.clone() {
            None => {}
            Some((path, None)) => {
                c = c.child(self.section(&format!("On {path}"))).child(note("Reading disc…".into(), t.text_dim));
            }
            Some((path, Some(disc::DiscContent::Unreadable))) => {
                c = c.child(self.section(&format!("On {path}"))).child(note(
                    "No DVD or audio CD could be read. Is there a disc in the drive? Encrypted DVDs need libdvdcss."
                        .into(),
                    t.danger,
                ));
            }
            Some((path, Some(disc::DiscContent::Dvd(titles)))) => {
                c = c.child(self.section(&format!("DVD titles on {path}")));
                let main = disc::main_title(&titles);
                for tt in titles {
                    let (p, n) = (path.clone(), tt.number);
                    c = c.child(
                        row(format!("title-{n}"))
                            .child(div().w(px(70.)).text_size(px(13.)).child(format!("Title {n}")))
                            .child(div().w(px(70.)).text_size(px(13.)).child(format_time(tt.duration)))
                            .child(
                                div()
                                    .w(px(90.))
                                    .text_size(px(12.))
                                    .text_color(t.text_dim)
                                    .child(format!("{} chapters", tt.chapters)),
                            )
                            .child(div().flex_1().truncate().text_size(px(12.)).text_color(t.text_dim).child({
                                let mut d = tt.audio.join(", ");
                                if !tt.subtitles.is_empty() {
                                    d.push_str(&format!(" · subtitles: {}", tt.subtitles.join(", ")));
                                }
                                d
                            }))
                            .when(main == Some(n), |d| {
                                d.child(
                                    div()
                                        .px_2()
                                        .rounded(px(4.))
                                        .bg(t.accent_soft)
                                        .text_color(t.accent)
                                        .text_size(px(11.))
                                        .child("Main feature"),
                                )
                            })
                            .on_click(cx.listener(move |this, _, w, cx| {
                                if this.reject_pending_history_edit(cx) {
                                    return;
                                }
                                this.close_dialog(w, cx);
                                this.invalidate_untracked_playlist_edit();
                                this.playlist.clear();
                                this.play_dvd_title(p.clone(), n, w, cx);
                            })),
                    );
                }
                let menus = engine::dvd_menus_available();
                if menus {
                    let p = path.clone();
                    footer = footer.child(self.text_button(
                        "disc-menus",
                        "Play from Disc Menu",
                        true,
                        move |this, _, w, cx| this.play_disc_dvd(p.clone(), true, w, cx),
                        cx,
                    ));
                }
                footer = footer.child(self.text_button(
                    "disc-play",
                    "Play Main Feature",
                    !menus,
                    move |this, _, w, cx| this.play_disc_dvd(path.clone(), false, w, cx),
                    cx,
                ));
            }
            Some((path, Some(disc::DiscContent::AudioCd(toc)))) => {
                let mut head = "Audio CD".to_string();
                match (&toc.artist, &toc.album) {
                    (Some(a), Some(t)) => head = format!("{a} – {t}"),
                    (None, Some(t)) => head = t.clone(),
                    _ => {}
                }
                c = c.child(self.section(&head));
                let total: f64 = toc.tracks.iter().map(|t| t.duration()).sum();
                c = c.child(note(format!("{} tracks, {}", toc.tracks.len(), format_time(total)), t.text_dim));
                for (k, tr) in toc.tracks.iter().enumerate() {
                    let (p, toc2) = (path.clone(), toc.clone());
                    let name = tr.title.clone().unwrap_or_else(|| format!("Track {}", tr.number));
                    let artist = tr.artist.clone().filter(|a| Some(a) != toc.artist.as_ref());
                    c = c.child(
                        row(format!("track-{}", tr.number))
                            .child(
                                div()
                                    .w(px(28.))
                                    .text_size(px(12.))
                                    .text_color(t.text_dim)
                                    .child(format!("{}", tr.number)),
                            )
                            .child(div().flex_1().truncate().text_size(px(13.)).child(match artist {
                                Some(a) => format!("{name} – {a}"),
                                None => name,
                            }))
                            .child(div().text_size(px(12.)).text_color(t.text_dim).child(format_time(tr.duration())))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.close_dialog(w, cx);
                                this.play_cd_tracks(p.clone(), &toc2, None, k, false, w, cx);
                            })),
                    );
                }
                footer = footer.child(self.text_button(
                    "disc-cd",
                    "Play CD",
                    true,
                    move |this, _, w, cx| {
                        this.close_dialog(w, cx);
                        this.play_cd_tracks(path.clone(), &toc, None, 0, false, w, cx);
                    },
                    cx,
                ));
            }
            Some((path, Some(disc::DiscContent::MountedCd(files)))) => {
                c = c.child(self.section(&format!("Audio CD ({path})")));
                for f in &files {
                    c = c.child(note(
                        f.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        t.text,
                    ));
                }
                footer = footer.child(self.text_button(
                    "disc-cd",
                    "Play CD",
                    true,
                    move |this, _, w, cx| {
                        if this.reject_pending_history_edit(cx) {
                            return;
                        }
                        this.close_dialog(w, cx);
                        let sources = files.iter().map(|f| engine::MediaSource::File(f.clone())).collect();
                        this.open_in_recent(sources, w, cx);
                    },
                    cx,
                ));
            }
        }
        self.modal("Play Disc", 640., c.into_any_element(), Some(footer.into_any_element()), cx)
    }

    fn pick_disc(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(p))) = rx.await
                && let Some(p) = p.into_iter().next()
            {
                let _ = this.update(cx, |v, cx| {
                    if engine::cdda::is_cue(&p) {
                        v.scan_disc(p.display().to_string(), cx);
                        return;
                    }
                    match disc::dvd_root(&p) {
                        Some(root) => v.scan_disc(root, cx),
                        None => v.osd("That doesn't look like a DVD (no VIDEO_TS found) or an audio CD image", cx),
                    }
                });
            }
        })
        .detach();
    }
}

fn ffmpeg_version() -> String {
    unsafe { crate::engine::av::from_cstr(crate::engine::av::ff::av_version_info()).unwrap_or_else(|| "?".into()) }
}

fn trash_entry_matches(query: &SearchQuery, playlist: &str, title: Option<&str>, source: &str) -> bool {
    query
        .score(&[SearchField::new(playlist), SearchField::new(title.unwrap_or("")), SearchField::literal(source)])
        .is_some()
}

fn trash_visible_selection(
    record: &playlist::collections::trash::TrashRecord,
    query: &SearchQuery,
) -> Option<TrashSelection> {
    use playlist::collections::trash::TrashContent;
    let before = record.playlist();
    let name_matches = query.is_empty() || query.score(&[SearchField::new(&before.name)]).is_some();
    let entry_matches = |entry: &playlist::collections::PlaylistEntry| {
        name_matches
            || trash_entry_matches(query, &before.name, entry.custom_title.as_deref(), &entry.source.display_name())
    };
    match &record.content {
        TrashContent::Playlist { .. } => {
            (name_matches || before.entries.iter().any(entry_matches)).then_some(TrashSelection::Playlist)
        }
        TrashContent::Items { removed, .. } => {
            let removed: std::collections::HashSet<_> = removed.iter().copied().collect();
            let ids: Vec<_> = before
                .entries
                .iter()
                .filter(|entry| removed.contains(&entry.id) && entry_matches(entry))
                .map(|entry| entry.id)
                .collect();
            (!ids.is_empty()).then_some(TrashSelection::Items(ids))
        }
    }
}

/// Keep independent deletion records intact while presenting a single group per playlist.
fn trash_playlist_groups<'a, 'b>(
    visible: &'b [(&'a playlist::collections::trash::TrashRecord, TrashSelection)],
) -> Vec<(playlist::collections::PlaylistId, Vec<(&'a playlist::collections::trash::TrashRecord, &'b TrashSelection)>)>
{
    let mut groups: Vec<(playlist::collections::PlaylistId, Vec<_>)> = Vec::new();
    let mut group_indices = std::collections::HashMap::new();
    for (record, selection) in visible {
        if !matches!(selection, TrashSelection::Items(_)) {
            continue;
        }
        let id = record.playlist().id;
        let index = *group_indices.entry(id).or_insert_with(|| {
            groups.push((id, Vec::new()));
            groups.len() - 1
        });
        groups[index].1.push((*record, selection));
    }
    groups
}

// Trash stores UTC Unix seconds; localize only for display.
fn trash_deleted_at(seconds: u64) -> String {
    if seconds >= 253_402_300_800 {
        return "Unknown date".into();
    }
    local_timestamp(seconds, false).unwrap_or_else(|| utc_timestamp(seconds, false))
}

#[cfg(unix)]
fn local_timestamp(seconds: u64, require_seconds: bool) -> Option<String> {
    #[cfg(target_os = "macos")]
    if require_seconds && let Some(timestamp) = macos_build_timestamp(seconds) {
        return Some(timestamp);
    }

    let timestamp = libc::time_t::try_from(seconds).ok()?;
    // Use a private locale rather than changing the process-wide C locale.
    unsafe {
        let mut local = std::mem::zeroed::<libc::tm>();
        if libc::localtime_r(&timestamp, &mut local).is_null() {
            return None;
        }
        let locale = libc::newlocale(libc::LC_TIME_MASK, c"".as_ptr(), std::ptr::null_mut());
        if locale.is_null() {
            return None;
        }
        let render = |format: &std::ffi::CStr, time: &libc::tm| {
            let mut buffer = [0u8; 256];
            let len = libc::strftime_l(buffer.as_mut_ptr().cast(), buffer.len(), format.as_ptr(), time, locale);
            if len == 0 { None } else { String::from_utf8(buffer[..len].to_vec()).ok() }
        };
        let mut result = render(c"%x %X", &local);
        if require_seconds {
            // Some locales use a short time format for %X. Keep the date
            // localized and use a time pattern with seconds in that case.
            let mut probe = local;
            probe.tm_sec = (probe.tm_sec + 1) % 60;
            if result == render(c"%x %X", &probe) {
                result = render(c"%x %T", &local);
            }
        }
        libc::freelocale(locale);
        result
    }
}

#[cfg(target_os = "macos")]
fn macos_build_timestamp(seconds: u64) -> Option<String> {
    use core_foundation::{base::TCFType, string::CFString};
    use core_foundation_sys::{
        base::CFRelease,
        date::kCFAbsoluteTimeIntervalSince1970,
        date_formatter::{
            CFDateFormatterCreate, CFDateFormatterCreateStringWithAbsoluteTime, kCFDateFormatterMediumStyle,
            kCFDateFormatterShortStyle,
        },
        locale::CFLocaleCopyCurrent,
    };
    use std::ptr::null;

    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return None;
        }
        let formatter = CFDateFormatterCreate(null(), locale, kCFDateFormatterShortStyle, kCFDateFormatterMediumStyle);
        CFRelease(locale.cast());
        if formatter.is_null() {
            return None;
        }
        let date = CFDateFormatterCreateStringWithAbsoluteTime(
            null(),
            formatter,
            seconds as f64 - kCFAbsoluteTimeIntervalSince1970,
        );
        CFRelease(formatter.cast());
        (!date.is_null()).then(|| CFString::wrap_under_create_rule(date).to_string())
    }
}

#[cfg(windows)]
fn local_timestamp(seconds: u64, require_seconds: bool) -> Option<String> {
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FileTimeToSystemTime(file: *const FileTime, system: *mut SystemTime) -> i32;
        fn SystemTimeToTzSpecificLocalTimeEx(
            zone: *const std::ffi::c_void,
            utc: *const SystemTime,
            local: *mut SystemTime,
        ) -> i32;
        fn GetDateFormatEx(
            locale: *const u16,
            flags: u32,
            date: *const SystemTime,
            format: *const u16,
            output: *mut u16,
            size: i32,
            calendar: *const u16,
        ) -> i32;
        fn GetTimeFormatEx(
            locale: *const u16,
            flags: u32,
            time: *const SystemTime,
            format: *const u16,
            output: *mut u16,
            size: i32,
        ) -> i32;
    }
    let ticks = seconds.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
    let file = FileTime { low: ticks as u32, high: (ticks >> 32) as u32 };
    let mut utc = SystemTime::default();
    let mut local = SystemTime::default();
    let mut date = [0u16; 128];
    let mut time = [0u16; 128];
    let null = std::ptr::null::<u16>();
    // Null locale/zone selects the user's regional settings and local time zone.
    unsafe {
        if FileTimeToSystemTime(&file, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) == 0
        {
            return None;
        }
        let d = GetDateFormatEx(null, 1, &local, null, date.as_mut_ptr(), date.len() as i32, null);
        let mut t = GetTimeFormatEx(null, 0, &local, null, time.as_mut_ptr(), time.len() as i32);
        if require_seconds {
            let mut probe = local;
            probe.second = (probe.second + 1) % 60;
            let mut alternate = [0u16; 128];
            let alternate_len = GetTimeFormatEx(null, 0, &probe, null, alternate.as_mut_ptr(), alternate.len() as i32);
            if t == alternate_len && t > 1 && time[..t as usize] == alternate[..t as usize] {
                let format = [b'H', b'H', b':', b'm', b'm', b':', b's', b's', 0].map(u16::from);
                t = GetTimeFormatEx(null, 0, &local, format.as_ptr(), time.as_mut_ptr(), time.len() as i32);
            }
        }
        if d <= 1 || t <= 1 {
            return None;
        }
        Some(format!(
            "{} {}",
            String::from_utf16(&date[..d as usize - 1]).ok()?,
            String::from_utf16(&time[..t as usize - 1]).ok()?
        ))
    }
}

#[cfg(not(any(unix, windows)))]
fn local_timestamp(_seconds: u64, _require_seconds: bool) -> Option<String> {
    None
}

// Keep an explicitly labelled UTC fallback when native formatting fails.
fn utc_timestamp(seconds: u64, require_seconds: bool) -> String {
    // Limit to four-digit Gregorian years, including corrupted/out-of-range timestamps.
    if seconds >= 253_402_300_800 {
        return "Unknown date".into();
    }
    let days = (seconds / 86_400) as i64 + 719_468;
    let era = days / 146_097;
    let doe = days % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    let hour = seconds / 3_600 % 24;
    let minute = seconds / 60 % 60;
    if require_seconds {
        let second = seconds % 60;
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
    } else {
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
    }
}

// ───────────────────────── marker settings ─────────────────────────

impl PlayerView {
    /// Ctrl+Shift+M: name, note, color and range of the marker at `start`.
    fn marker_dialog(&mut self, start: f64, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let Some(marker) = self.edited_marker() else {
            return self.modal("Marker", 420., div().p_4().child("The marker is gone.").into_any_element(), None, cx);
        };
        let range = if marker.duration > 0.0 {
            format!(
                "{} – {} ({})",
                self.marker_time_label(marker.start),
                self.marker_time_label(marker.start + marker.duration),
                format_time(marker.duration)
            )
        } else {
            self.marker_time_label(marker.start)
        };
        let label = |text: &str| div().w(px(60.)).text_size(px(12.)).text_color(t.text_dim).child(text.to_owned());
        let mut colors = div().flex().flex_wrap().gap_1().w(px(300.));
        for (i, name) in crate::markers::COLORS.iter().enumerate() {
            let rgb = super::sequence_view::clip_color(name).unwrap_or(0x3d7fd6);
            let chosen = marker.color == *name;
            colors = colors.child(
                div()
                    .id(("marker-color", i))
                    .size(px(18.))
                    .rounded(px(4.))
                    .bg(gpui::rgb(rgb))
                    .border_2()
                    .border_color(if chosen { t.text } else { gpui::transparent_black() })
                    .cursor_pointer()
                    .tooltip(super::widgets::tooltip((*name).to_owned(), t))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.save_marker_fields(cx);
                        if let Some(Dialog::MarkerEdit(start)) = this.dialog {
                            this.change_marker(start, |m| m.color = (*name).to_owned(), cx);
                        }
                    })),
            );
        }
        let in_out = match self.in_out {
            (Some(a), Some(b)) if b > a => Some((a, b)),
            _ => None,
        };
        let row =
            |name: &str, control: AnyElement| div().flex().items_center().gap_2().child(label(name)).child(control);
        // A sequence synchronized by locations: whose program it marks.
        let locations = self.sequence.as_ref().map(|seq| seq.model.location_names()).unwrap_or_default();
        let whose = (!locations.is_empty()).then(|| {
            let mut chips = div().flex().flex_wrap().items_center().gap_1().w(px(300.));
            for (i, location) in std::iter::once(None).chain(locations.into_iter().map(Some)).enumerate() {
                let chosen = marker.location == location;
                let label = location.clone().unwrap_or_else(|| "Whole sequence".to_owned());
                chips = chips.child(self.text_button(
                    ("marker-location", i),
                    label,
                    chosen,
                    move |this, _, w, cx| {
                        this.save_marker_fields(cx);
                        let Some(Dialog::MarkerEdit(start)) = this.dialog else { return };
                        let to = location.clone();
                        this.change_marker(start, |m| m.location = to.clone(), cx);
                        // Off the location shown: it is no longer here to edit.
                        if this.edited_marker().is_none() {
                            this.close_dialog(w, cx);
                            this.osd(format!("Marker moved to {}", to.as_deref().unwrap_or("the whole sequence")), cx);
                        }
                    },
                    cx,
                ));
            }
            chips.into_any_element()
        });
        let body = div()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(row("Name", self.input_box_width("marker_name", 300.)))
            .child(row("Note", self.input_box_width("marker_note", 300.)))
            .child(row("Color", colors.into_any_element()))
            .when_some(whose, |d, whose| d.child(row("For", whose)))
            .child(row(
                "At",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_size(px(13.)).child(range))
                    .when_some(in_out, |d, (a, b)| {
                        d.child(self.text_button(
                            "marker-in-out",
                            "Use In–Out",
                            false,
                            move |this, _, _, cx| {
                                this.save_marker_fields(cx);
                                this.change_marker(start, |m| (m.start, m.duration) = (a, b - a), cx);
                            },
                            cx,
                        ))
                    })
                    .when(marker.duration > 0.0, |d| {
                        d.child(self.text_button(
                            "marker-point",
                            "Make it a point",
                            false,
                            move |this, _, _, cx| {
                                this.save_marker_fields(cx);
                                this.change_marker(start, |m| m.duration = 0.0, cx);
                            },
                            cx,
                        ))
                    })
                    .into_any_element(),
            ))
            .into_any_element();
        let footer = div()
            .flex()
            .gap_2()
            .child(self.text_button(
                "marker-delete",
                "Remove",
                false,
                move |this, _, w, cx| {
                    this.remove_marker(start, cx);
                    this.close_dialog(w, cx);
                },
                cx,
            ))
            .child(self.text_button(
                "marker-ok",
                "Done",
                true,
                |this, _, w, cx| {
                    this.save_marker_fields(cx);
                    this.close_dialog(w, cx);
                },
                cx,
            ))
            .into_any_element();
        self.modal("Marker", 420., body, Some(footer), cx)
    }

    /// A row of a marker table: fixed columns, the name taking the rest.
    fn table_row(cells: Vec<(f32, AnyElement)>) -> gpui::Div {
        let mut row = div().flex().flex_none().items_center().gap_2().px_2().h(px(26.)).text_size(px(12.));
        for (width, cell) in cells {
            let cell = div().overflow_hidden().whitespace_nowrap().text_ellipsis().child(cell);
            row = row.child(if width > 0. { cell.w(px(width)).flex_none() } else { cell.flex_1().min_w_0() });
        }
        row
    }

    fn color_swatches(
        &self,
        id: &'static str,
        chosen: &str,
        on_pick: fn(&mut Self, &str, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let t = self.theme;
        let mut colors = div().flex().flex_wrap().gap_1();
        for (i, name) in crate::markers::COLORS.iter().enumerate() {
            let rgb = super::sequence_view::clip_color(name).unwrap_or(0x3d7fd6);
            colors = colors.child(
                div()
                    .id((id, i))
                    .size(px(18.))
                    .rounded(px(4.))
                    .bg(gpui::rgb(rgb))
                    .border_2()
                    .border_color(if chosen == *name { t.text } else { gpui::transparent_black() })
                    .cursor_pointer()
                    .tooltip(super::widgets::tooltip((*name).to_owned(), t))
                    .on_click(cx.listener(move |this, _, _, cx| on_pick(this, name, cx))),
            );
        }
        colors
    }

    /// Markers from a schedule: the text pasted, how to read it, and the
    /// markers to be in a table, added only with the button.
    fn schedule_dialog(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let Some(draft) = self.schedule.clone() else {
            return self.modal("Markers from a schedule", 720., div().into_any_element(), None, cx);
        };
        let rows = self.schedule_rows(cx);
        let (_, clock) = self.schedule_fields(cx);
        let label = |text: &str| div().text_size(px(12.)).text_color(t.text_dim).child(text.to_owned());
        let count =
            rows.iter().enumerate().filter(|(i, (_, placed))| !draft.left_out.contains(i) && placed.is_some()).count();
        let mut separators = div().flex().items_center().gap_1();
        for (i, (sep, shown)) in [("", "None"), ("|", "|"), ("-", "–"), ("/", "/"), (":", ":")].into_iter().enumerate()
        {
            separators = separators.child(self.text_button(
                ("schedule-sep", i),
                shown,
                false,
                move |this, _, _, cx| {
                    if let Some(input) = this.inputs.get("schedule_separator").cloned() {
                        input.update(cx, |i, cx| i.set_text(sep, cx));
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        let options = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.text_button(
                        "schedule-paste",
                        "Paste schedule",
                        draft.text.is_empty(),
                        |this, _, _, cx| this.paste_schedule(cx),
                        cx,
                    ))
                    .child(self.text_button(
                        "schedule-file",
                        "From a text file…",
                        false,
                        |this, _, w, cx| this.open_schedule_file(w, cx),
                        cx,
                    ))
                    .child(label("One event a line: 14.00 - 14.10 Name (. or : alike)")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label("Time of day at the timeline's start"))
                    .child(self.input_box_width("schedule_clock", 110.))
                    .child(label(if clock.is_some() {
                        "from the recordings' clock: correct it if the event's clock differs"
                    } else {
                        "type it (hh:mm:ss)"
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label("Note after"))
                    .child(self.input_box_width("schedule_separator", 70.))
                    .child(separators)
                    .child(div().w(px(12.)))
                    .child(label("Seconds"))
                    .child(self.toggle(
                        "schedule-seconds",
                        draft.seconds,
                        |this, cx| {
                            if let Some(d) = this.schedule.as_mut() {
                                d.seconds = !d.seconds;
                            }
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(div().flex().items_center().gap_2().child(label("Color")).child(self.color_swatches(
                "schedule-color",
                &draft.color,
                |this, name, cx| {
                    if let Some(d) = this.schedule.as_mut() {
                        d.color = name.to_owned();
                    }
                    cx.notify();
                },
                cx,
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label("Every other in"))
                    .child(
                        self.text_button(
                            "schedule-zebra-none",
                            "None",
                            draft.zebra.is_none(),
                            |this, _, _, cx| {
                                if let Some(d) = this.schedule.as_mut() {
                                    d.zebra = None;
                                }
                                cx.notify();
                            },
                            cx,
                        )
                        .tooltip(super::widgets::tooltip("Every marker in the one color", t)),
                    )
                    .child(self.color_swatches(
                        "schedule-zebra",
                        draft.zebra.as_deref().unwrap_or(""),
                        |this, name, cx| {
                            if let Some(d) = this.schedule.as_mut() {
                                d.zebra = Some(name.to_owned());
                            }
                            cx.notify();
                        },
                        cx,
                    )),
            );
        // A sequence synchronized by locations: each has its own program.
        let locations = self.sequence.as_ref().map(|seq| seq.model.location_names()).unwrap_or_default();
        let options = if locations.is_empty() {
            options
        } else {
            let mut chips = div().flex().items_center().gap_1();
            for (i, location) in std::iter::once(None).chain(locations.into_iter().map(Some)).enumerate() {
                let chosen = draft.location == location;
                let label = location.clone().unwrap_or_else(|| "Whole sequence".to_owned());
                chips = chips.child(self.text_button(
                    ("schedule-location", i),
                    label,
                    chosen,
                    move |this, _, _, cx| {
                        if let Some(d) = this.schedule.as_mut() {
                            d.location = location.clone();
                        }
                        cx.notify();
                    },
                    cx,
                ));
            }
            options.child(div().flex().items_center().gap_2().child(label("For")).child(chips))
        };
        let seconds = draft.seconds;
        let header = Self::table_row(vec![
            (18., div().into_any_element()),
            (62., label("Starts").into_any_element()),
            (62., label("Ends").into_any_element()),
            (80., label("On timeline").into_any_element()),
            (0., label("Name").into_any_element()),
            (160., label("Note").into_any_element()),
        ])
        .border_b_1()
        .border_color(t.border);
        let mut table = div().flex().flex_col().child(header);
        if rows.is_empty() {
            table =
                table.child(div().p_3().text_size(px(12.)).text_color(t.text_dim).child(if draft.text.is_empty() {
                    "Paste the schedule to see its markers here."
                } else {
                    "No line starts with a time of day."
                }));
        }
        for (i, (event, placed)) in rows.iter().enumerate() {
            let placed = *placed;
            let included = !draft.left_out.contains(&i) && placed.is_some();
            let dim = if included { t.text } else { t.text_dim };
            let check = div()
                .id(("schedule-row", i))
                .size(px(14.))
                .rounded(px(3.))
                .border_1()
                .border_color(t.border)
                .when(included, |d| d.bg(t.accent))
                .when(placed.is_some(), |d| {
                    d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.schedule.as_mut()
                            && !d.left_out.remove(&i)
                        {
                            d.left_out.insert(i);
                        }
                        cx.notify();
                    }))
                });
            let end = event.end.map(|e| super::schedule::format_clock(e, seconds)).unwrap_or_default();
            table = table.child(
                Self::table_row(vec![
                    (18., check.into_any_element()),
                    (62., div().child(super::schedule::format_clock(event.start, seconds)).into_any_element()),
                    (62., div().when(event.end_guessed, |d| d.text_color(t.text_dim)).child(end).into_any_element()),
                    (
                        80.,
                        div()
                            .child(match placed {
                                Some((at, _)) => self.marker_time_label(at),
                                None if clock.is_some() => "not on it".to_owned(),
                                None => "–".to_owned(),
                            })
                            .into_any_element(),
                    ),
                    (0., div().child(event.name.clone()).into_any_element()),
                    (160., div().text_color(t.text_dim).child(event.note.clone()).into_any_element()),
                ])
                .text_color(dim),
            );
        }
        let body = div()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(options)
            .child(div().rounded(px(6.)).border_1().border_color(t.border).child(table))
            .into_any_element();
        let footer = div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.text_button(
                "schedule-cancel",
                "Cancel",
                false,
                |this, _, w, cx| {
                    this.schedule = None;
                    this.close_dialog(w, cx);
                },
                cx,
            ))
            .child(self.text_button(
                "schedule-add",
                match count {
                    0 => "Add markers".to_owned(),
                    1 => "Add 1 marker".to_owned(),
                    n => format!("Add {n} markers"),
                },
                count > 0,
                |this, _, w, cx| this.apply_schedule(w, cx),
                cx,
            ))
            .into_any_element();
        self.modal("Markers from a schedule", 760., body, Some(footer), cx)
    }

    /// The markers of what plays: a click on a row goes there; a range
    /// marker's In–Out sets In and Out to it.
    fn marker_table_dialog(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let Some((markers, at)) = self.markers_here() else {
            return self.modal("Markers", 720., div().p_4().child("Nothing is open.").into_any_element(), None, cx);
        };
        let label = |text: &str| div().text_size(px(12.)).text_color(t.text_dim).child(text.to_owned());
        // A sequence synchronized by locations: whose program each marks.
        let by_location = self.sequence.as_ref().is_some_and(|seq| !seq.model.location_names().is_empty());
        let location_w = 110.;
        // Without locations, no such column.
        let cells = move |mut cells: Vec<(f32, AnyElement)>| {
            if !by_location {
                cells.remove(3);
            }
            cells
        };
        let header = Self::table_row(cells(vec![
            (14., div().into_any_element()),
            (70., label("At").into_any_element()),
            (62., label("Length").into_any_element()),
            (location_w, if by_location { label("For").into_any_element() } else { div().into_any_element() }),
            (0., label("Name").into_any_element()),
            (160., label("Note").into_any_element()),
            (196., div().into_any_element()),
        ]))
        .border_b_1()
        .border_color(t.border);
        let mut table = div().flex().flex_col().child(header);
        if markers.is_empty() {
            table = table.child(
                div().p_3().text_size(px(12.)).text_color(t.text_dim).child("No markers yet (Ctrl+M adds one)."),
            );
        }
        let here = markers.iter().position(|m| at >= m.start - 0.02 && at <= m.start + m.duration.max(0.5));
        for (i, m) in markers.iter().enumerate() {
            let rgb = super::sequence_view::clip_color(&m.color).unwrap_or(0x3d7fd6);
            let (start, duration) = (m.start, m.duration);
            let actions = div()
                .flex()
                .gap_1()
                .when(duration > 0., |d| {
                    d.child(
                        self.text_button(
                            ("marker-row-inout", i),
                            "In–Out",
                            false,
                            move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.in_out = (Some(start), Some(start + duration));
                                let label = format!(
                                    "In {} · Out {}",
                                    this.marker_time_label(start),
                                    this.marker_time_label(start + duration)
                                );
                                this.osd(label, cx);
                                cx.notify();
                            },
                            cx,
                        )
                        .tooltip(super::widgets::tooltip("Set In and Out to this marker", t)),
                    )
                })
                .child(self.text_button(
                    ("marker-row-edit", i),
                    "Edit",
                    false,
                    move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.show_dialog(Dialog::MarkerEdit(start), w, cx);
                    },
                    cx,
                ))
                .child(
                    self.text_button(
                        ("marker-row-delete", i),
                        "Delete",
                        false,
                        move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.markers_delete_armed = false;
                            this.remove_marker(start, cx);
                        },
                        cx,
                    )
                    .tooltip(super::widgets::tooltip("Delete this marker", t)),
                );
            table = table.child(
                Self::table_row(cells(vec![
                    (14., div().size(px(12.)).rounded(px(3.)).bg(gpui::rgb(rgb)).into_any_element()),
                    (70., div().child(self.marker_time_label(start)).into_any_element()),
                    (
                        62.,
                        div()
                            .text_color(t.text_dim)
                            .child(if duration > 0. { format_time(duration) } else { String::new() })
                            .into_any_element(),
                    ),
                    (
                        location_w,
                        div()
                            .text_color(t.text_dim)
                            .when(by_location, |d| {
                                d.child(m.location.clone().unwrap_or_else(|| "Whole sequence".to_owned()))
                            })
                            .into_any_element(),
                    ),
                    (0., div().child(m.name.clone()).into_any_element()),
                    (160., div().text_color(t.text_dim).child(m.note.clone()).into_any_element()),
                    (196., actions.into_any_element()),
                ]))
                .id(("marker-row", i))
                .cursor_pointer()
                .rounded(px(4.))
                .when(here == Some(i), |d| d.bg(t.accent_soft))
                .hover(|s| s.bg(t.hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.shuttle_reset();
                    if this.sequence.is_some() {
                        this.sequence_seek_exact(start, cx);
                    } else {
                        this.player.seek(start, false, true);
                    }
                    cx.notify();
                })),
            );
        }
        let body =
            div().p_4().child(div().rounded(px(6.)).border_1().border_color(t.border).child(table)).into_any_element();
        // Deleting them all asks once more on the button itself: markers
        // have no undo.
        let armed = self.markers_delete_armed;
        let count = markers.len();
        let footer = div()
            .flex()
            .gap_2()
            .when(count > 0, |d| {
                d.child(self.text_button(
                    "markers-delete-all",
                    if armed { format!("Delete all {count}? Click again") } else { "Delete all…".to_owned() },
                    false,
                    move |this, _, _, cx| {
                        if this.markers_delete_armed {
                            this.markers_delete_armed = false;
                            this.remove_all_markers(cx);
                        } else {
                            this.markers_delete_armed = true;
                            cx.notify();
                        }
                    },
                    cx,
                ))
                .child(div().flex_1())
            })
            .child(self.text_button(
                "markers-schedule",
                "Add from a schedule…",
                false,
                |this, _, w, cx| this.open_schedule_markers(w, cx),
                cx,
            ))
            .child(self.text_button("markers-close", "Close", true, |this, _, w, cx| this.close_dialog(w, cx), cx))
            .into_any_element();
        let title = match self.marker_location() {
            Some(location) => format!("Markers of {location} ({})", markers.len()),
            None => format!("Markers ({})", markers.len()),
        };
        self.modal(&title, if by_location { 950. } else { 830. }, body, Some(footer), cx)
    }

    /// The typed name and note into the marker the dialog is for.
    pub(super) fn save_marker_fields(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::MarkerEdit(start)) = self.dialog else { return };
        let Some(marker) = self.edited_marker() else { return };
        let text = |key| self.inputs.get(key).map(|i| i.read(cx).text()).unwrap_or_default();
        let (name, note) = (text("marker_name"), text("marker_note"));
        let name = name.trim().to_owned();
        let note = note.trim().to_owned();
        if (name.is_empty() || name == marker.name) && note == marker.note {
            return;
        }
        self.change_marker(
            start,
            |m| {
                if !name.is_empty() {
                    m.name = name;
                }
                m.note = note;
            },
            cx,
        );
    }
}

/// How long unused audio synchronization data is kept: it is rarely needed
/// again once the files are in sync.
fn sync_days_choices() -> Vec<(String, u32)> {
    [("1 day", 1), ("3 days", 3), ("7 days", 7), ("14 days", 14), ("30 days", 30), ("90 days", 90), ("Forever", 0)]
        .into_iter()
        .map(|(label, value)| (label.into(), value))
        .collect()
}

/// What the mouse wheel over the picture may do (Preferences).
fn wheel_choices() -> Vec<(String, ScrollAction)> {
    vec![
        ("Change volume".into(), ScrollAction::Volume),
        ("Zoom the picture".into(), ScrollAction::Zoom),
        ("Seek".into(), ScrollAction::Seek),
        ("Nothing".into(), ScrollAction::Nothing),
    ]
}

#[cfg(test)]
mod trash_display_tests {
    #[test]
    fn a_dragged_button_moves_among_its_own_side() {
        use crate::settings::BarControl as B;
        // Stop, Previous, Next on the left; Speed, Volume on the right,
        // interleaved as a list may be.
        let mut list = vec![B::Stop, B::Speed, B::Previous, B::Volume, B::Next];
        assert!(super::place_bar_control(&mut list, B::Next, 0));
        assert_eq!(list, [B::Next, B::Speed, B::Stop, B::Volume, B::Previous]);
        // Past the end: the last place.
        assert!(super::place_bar_control(&mut list, B::Speed, 9));
        assert_eq!(list, [B::Next, B::Volume, B::Stop, B::Speed, B::Previous]);
        assert!(!super::place_bar_control(&mut list, B::Speed, 1));
        // Not shown: nothing to move.
        assert!(!super::place_bar_control(&mut list, B::Shuffle, 0));
    }

    use super::{
        SearchQuery, TrashSelection, trash_deleted_at, trash_entry_matches, trash_playlist_groups,
        trash_visible_selection, utc_timestamp,
    };
    use crate::engine::MediaSource;
    use crate::playlist::collections::trash::{TrashContent, TrashRecord};
    use crate::playlist::collections::{CollectionId, PlaylistEntry, PlaylistManifest};

    #[test]
    fn trash_search_matches_playlist_title_and_filename() {
        let matches = |query: &str| {
            trash_entry_matches(&SearchQuery::new(query), "Wildlife films", Some("Život šume"), "C0042.MP4")
        };
        assert!(matches("wildlife žš"));
        assert!(matches("0042 mp4"));
        assert!(matches("ŠUME"));
        assert!(!matches("wildlife missing"));
    }

    #[test]
    fn trash_select_all_matches_only_deleted_items_and_keeps_playlists_atomic() {
        let mut before = PlaylistManifest::new("Wildlife".into());
        before.entries = ["forest.mp4", "river.mp4", "forest-surviving.mp4"]
            .into_iter()
            .map(|name| PlaylistEntry::new(MediaSource::File(std::env::temp_dir().join(name))))
            .collect();
        let forest = before.entries[0].id;
        let river = before.entries[1].id;
        let collection = CollectionId::new();
        let items =
            TrashRecord::new(collection, TrashContent::Items { before: before.clone(), removed: vec![forest, river] })
                .unwrap();
        let whole = TrashRecord::new(collection, TrashContent::Playlist { before, original_index: 0 }).unwrap();
        assert_eq!(
            trash_visible_selection(&items, &SearchQuery::new("forest")),
            Some(TrashSelection::Items(vec![forest]))
        );
        assert_eq!(trash_visible_selection(&items, &SearchQuery::new("surviving")), None);
        assert_eq!(
            trash_visible_selection(&items, &SearchQuery::new("")),
            Some(TrashSelection::Items(vec![forest, river]))
        );
        assert_eq!(trash_visible_selection(&whole, &SearchQuery::new("forest")), Some(TrashSelection::Playlist));
        assert_eq!(trash_visible_selection(&whole, &SearchQuery::new("missing")), None);
    }

    #[test]
    fn trash_groups_by_playlist_identity_not_name_or_deletion() {
        let collection = CollectionId::new();
        let mut before = PlaylistManifest::new("Wildlife".into());
        before.entries = ["forest.mp4", "river.mp4"]
            .into_iter()
            .map(|name| PlaylistEntry::new(MediaSource::File(std::env::temp_dir().join(name))))
            .collect();
        let a = before.entries[0].id;
        let b = before.entries[1].id;
        let first =
            TrashRecord::new(collection, TrashContent::Items { before: before.clone(), removed: vec![a] }).unwrap();
        let second =
            TrashRecord::new(collection, TrashContent::Items { before: before.clone(), removed: vec![b] }).unwrap();
        let mut other = PlaylistManifest::new("Wildlife".into());
        other.entries.push(PlaylistEntry::new(MediaSource::File(std::env::temp_dir().join("other.mp4"))));
        let c = other.entries[0].id;
        let third = TrashRecord::new(collection, TrashContent::Items { before: other, removed: vec![c] }).unwrap();
        let whole = TrashRecord::new(collection, TrashContent::Playlist { before, original_index: 0 }).unwrap();
        let visible = vec![
            (&first, TrashSelection::Items(vec![a])),
            (&third, TrashSelection::Items(vec![c])),
            (&second, TrashSelection::Items(vec![b])),
            (&whole, TrashSelection::Playlist),
        ];
        let groups = trash_playlist_groups(&visible);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, first.playlist().id);
        assert_eq!(groups[0].1.iter().map(|(record, _)| record.id).collect::<Vec<_>>(), vec![first.id, second.id]);
        assert_eq!(groups[1].0, third.playlist().id);
    }

    #[test]
    fn trash_group_toggle_preserves_hidden_selection() {
        use crate::playlist::collections::PlaylistItemId;
        let a = PlaylistItemId::new();
        let b = PlaylistItemId::new();
        let hidden = PlaylistItemId::new();
        let visible = TrashSelection::Items(vec![a, b]);
        let mut selected = TrashSelection::Items(vec![a, hidden]);
        assert_eq!(selected.intersection_count(&visible), 1);
        selected.merge(&visible);
        selected.merge(&visible);
        assert_eq!(selected.count(), 3);
        assert_eq!(selected.intersection_count(&visible), 2);
        assert!(!selected.remove_visible(&visible));
        assert_eq!(selected, TrashSelection::Items(vec![hidden]));
        assert!(selected.remove_visible(&TrashSelection::Items(vec![hidden])));
        assert_eq!(TrashSelection::Playlist.count(), 1);
    }

    #[test]
    fn trash_deletion_timestamp_utc_fallback() {
        assert_eq!(utc_timestamp(0, false), "1970-01-01 00:00 UTC");
        assert_eq!(utc_timestamp(951_782_400, false), "2000-02-29 00:00 UTC");
        assert_eq!(utc_timestamp(1_704_067_199, false), "2023-12-31 23:59 UTC");
        assert_eq!(utc_timestamp(253_402_300_799, false), "9999-12-31 23:59 UTC");
        assert_eq!(trash_deleted_at(u64::MAX), "Unknown date");
    }

    #[test]
    fn trash_deletion_timestamp_display_is_valid() {
        let displayed = trash_deleted_at(1_704_067_199);
        assert!(!displayed.is_empty());
        assert_ne!(displayed, "Unknown date");
        if let Some(local) = super::local_timestamp(1_704_067_199, false) {
            assert_eq!(displayed, local);
        }
    }
}
