//! The (RE)GENERATE table of the item panel and the playlist panel (right
//! click on a playlist, here or in the collection panel): each kind of data NAVP makes for
//! media, with No / Missing / Yes (make it only where it is missing, or
//! again), and Start. Visualizations open into their own rows (bitrates,
//! source barcodes); their row's choice applies to all of them.
//!
//! The choices start from the import rules that apply to the playlist
//! (a kind imported is Missing, the rest No) each time the panel opens.

use super::player::{PlayerView, VisualizationSelection};
use super::widgets::{icon, tooltip};
use crate::engine::MediaSource;
use crate::icons::Icon;
use crate::settings::BarcodeImportRules;
use gpui::{AnyElement, Context, Div, MouseButton, SharedString, div, prelude::*, px};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Gen {
    #[default]
    No,
    Missing,
    Yes,
}

impl Gen {
    const ALL: [Gen; 3] = [Gen::No, Gen::Missing, Gen::Yes];

    fn from_rule(on: bool) -> Self {
        if on { Gen::Missing } else { Gen::No }
    }
}

/// What a table is for: the items of an item panel (by the item it was
/// opened on) or a whole playlist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GenerateFor {
    Item(u64),
    Playlist(crate::playlist::collections::PlaylistId),
}

/// What the table will do, for the panel of `item`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct GeneratePlan {
    pub(super) item: GenerateFor,
    thumbnail: Gen,
    filmstrip: Gen,
    waveform: Gen,
    sync: Gen,
    bitrate_video: Gen,
    bitrate_audio: Gen,
    barcodes: [Gen; 12],
    /// The visualizations' own rows shown.
    open: bool,
}

/// A row of the table: what it sets.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Thumbnail,
    Filmstrip,
    Waveform,
    Sync,
    Visualizations,
    BitrateVideo,
    BitrateAudio,
    Barcode(usize),
}

impl GeneratePlan {
    fn get(&self, row: Row) -> Option<Gen> {
        Some(match row {
            Row::Thumbnail => self.thumbnail,
            Row::Filmstrip => self.filmstrip,
            Row::Waveform => self.waveform,
            Row::Sync => self.sync,
            Row::BitrateVideo => self.bitrate_video,
            Row::BitrateAudio => self.bitrate_audio,
            Row::Barcode(i) => self.barcodes[i],
            Row::Visualizations => return None,
        })
    }

    fn set(&mut self, row: Row, value: Gen, what: What) {
        match row {
            Row::Thumbnail => self.thumbnail = value,
            Row::Filmstrip => self.filmstrip = value,
            Row::Waveform => self.waveform = value,
            Row::Sync => self.sync = value,
            Row::BitrateVideo => self.bitrate_video = value,
            Row::BitrateAudio => self.bitrate_audio = value,
            Row::Barcode(i) => self.barcodes[i] = value,
            Row::Visualizations => {
                for row in visualization_rows().into_iter().filter(|&row| available(row, what)) {
                    self.set(row, value, what);
                }
            }
        }
    }

    fn any(&self, what: What) -> bool {
        ROWS.into_iter()
            .chain(visualization_rows())
            .filter(|&row| available(row, what))
            .any(|row| self.get(row).is_some_and(|g| g != Gen::No))
    }
}

/// What the chosen items have, so only what applies is offered.
#[derive(Clone, Copy)]
struct What {
    video: bool,
    audio: bool,
    filmstrip: bool,
    waveform: bool,
}

impl What {
    const NONE: What = What { video: false, audio: false, filmstrip: false, waveform: false };
}

/// The first level's rows (those the media can't have are left out).
const ROWS: [Row; 4] = [Row::Thumbnail, Row::Filmstrip, Row::Waveform, Row::Sync];

fn visualization_rows() -> Vec<Row> {
    let mut rows = vec![Row::BitrateVideo, Row::BitrateAudio];
    rows.extend((0..BarcodeImportRules::MODES.len()).map(Row::Barcode));
    rows
}

/// Whether the chosen items can have it.
fn available(row: Row, what: What) -> bool {
    match row {
        Row::Thumbnail | Row::BitrateVideo | Row::Barcode(_) => what.video,
        Row::Filmstrip => what.filmstrip,
        Row::Waveform => what.waveform,
        Row::Sync | Row::BitrateAudio => what.audio,
        Row::Visualizations => what.video || what.audio,
    }
}

/// Whether the chosen items' media can have it at all: rows of sound are
/// left out for pictures alone, rows of pictures for sound alone. What a
/// setting turns off is shown dimmed instead (`available`).
fn applies(row: Row, what: What) -> bool {
    match row {
        Row::Thumbnail | Row::Filmstrip | Row::BitrateVideo | Row::Barcode(_) => what.video,
        Row::Waveform | Row::Sync | Row::BitrateAudio => what.audio,
        Row::Visualizations => what.video || what.audio,
    }
}

/// Why a row is dimmed.
fn unavailable_why(row: Row) -> &'static str {
    match row {
        Row::Filmstrip => "Timeline thumbnails are off in Preferences.",
        _ => "Audio waveforms are off in Preferences.",
    }
}

fn row_icon(row: Row) -> Option<Icon> {
    match row {
        Row::Thumbnail => Some(Icon::PlaylistThumbnail),
        Row::Filmstrip => Some(Icon::Filmstrip),
        Row::Waveform => Some(Icon::Waveform),
        Row::Sync => Some(Icon::AudioSync),
        Row::Visualizations => Some(Icon::Barcode),
        _ => None,
    }
}

fn row_label(row: Row) -> SharedString {
    match row {
        Row::Thumbnail => "Playlist thumbnail".into(),
        Row::Filmstrip => "Filmstrip thumbnails".into(),
        Row::Waveform => "Waveforms".into(),
        Row::Sync => "Audio sync data".into(),
        Row::Visualizations => "Visualizations".into(),
        Row::BitrateVideo => "Video bitrate".into(),
        Row::BitrateAudio => "Audio bitrate".into(),
        Row::Barcode(i) => super::timeline_settings::label(BarcodeImportRules::MODES[i]).into(),
    }
}

const CELL_W: f32 = 46.;

impl PlayerView {
    /// The items the item panel of `item` acts on: the selection when it
    /// holds the item, else the item alone.
    fn generate_ids(&self, item: u64) -> Vec<u64> {
        if self.playlist_selection.contains(item) {
            self.playlist_selection.ids(&self.playlist.items)
        } else {
            vec![item]
        }
    }

    fn generate_what_for(&self, target: GenerateFor) -> What {
        match target {
            GenerateFor::Item(item) => self.generate_what(&self.generate_ids(item)),
            GenerateFor::Playlist(id) if self.playlist_library.active_playlist_id() == Some(id) => {
                let all: Vec<u64> = self.playlist.items.iter().map(|it| it.id).collect();
                let own = self.generate_what(&all);
                // The playlists in it may hold what its own items don't.
                if self.generation_scope(id).len() > 1 { self.files_of_playlists(id, own) } else { own }
            }
            GenerateFor::Playlist(id) => self.files_of_playlists(id, What::NONE),
        }
    }

    /// A playlist not playing: its files aren't probed here, so any file may
    /// have pictures and sound.
    fn files_of_playlists(&self, id: crate::playlist::collections::PlaylistId, own: What) -> What {
        let files = self.generation_scope(id).into_iter().any(|id| {
            self.playlist_library
                .playlist_browse_snapshot(id)
                .is_some_and(|snapshot| snapshot.sources.iter().any(|source| matches!(source, MediaSource::File(_))))
        });
        let video = own.video || files;
        let audio = own.audio || files;
        What {
            video,
            audio,
            filmstrip: video && self.settings.timeline_thumbnails,
            waveform: audio && self.settings.timeline_waveform,
        }
    }

    fn generate_what(&self, ids: &[u64]) -> What {
        let files = || {
            self.playlist.items.iter().filter(|it| ids.contains(&it.id) && matches!(it.source, MediaSource::File(_)))
        };
        let unknown = |it: &&crate::playlist::PlaylistItem| !it.probed || it.duration.is_none();
        let video = files().any(|it| it.video_stream.is_some() || unknown(&it));
        let audio = files().any(|it| it.audio_stream.is_some() || unknown(&it));
        What {
            video,
            audio,
            filmstrip: video && self.settings.timeline_thumbnails,
            waveform: audio && self.settings.timeline_waveform,
        }
    }

    /// The table's choices for a newly opened panel, from the import rules
    /// that apply to the playlist (the item's, or the one right-clicked).
    pub(super) fn reset_generate_plan(&mut self, item: GenerateFor) {
        let parent = match self.playlist_library.collection_import_overrides() {
            Ok(overrides) => overrides.resolve(self.settings.import_rules()),
            Err(_) => self.settings.import_rules(),
        };
        let playlist = match item {
            GenerateFor::Item(_) => self.playlist_library.active_playlist_id(),
            GenerateFor::Playlist(id) => Some(id),
        };
        let rules = playlist
            .and_then(|id| self.playlist_library.playlist_browse_snapshot(id))
            .map_or(parent, |snapshot| snapshot.import_rules.resolve(parent));
        let mut barcodes = [Gen::No; 12];
        for (i, mode) in BarcodeImportRules::MODES.into_iter().enumerate() {
            barcodes[i] = Gen::from_rule(rules.barcodes.enabled(mode));
        }
        let old_open = self.generate_plan.as_ref().is_some_and(|p| p.open);
        self.generate_plan = Some(GeneratePlan {
            item,
            thumbnail: Gen::from_rule(rules.representative_thumbnail),
            filmstrip: Gen::from_rule(rules.filmstrip),
            waveform: Gen::from_rule(rules.waveform_audio || rules.waveform_video),
            sync: Gen::from_rule(rules.audio_sync),
            bitrate_video: Gen::from_rule(rules.bitrate_video),
            bitrate_audio: Gen::from_rule(rules.bitrate_audio),
            barcodes,
            open: old_open,
        });
    }

    /// The (RE)GENERATE section of a panel.
    pub(super) fn generate_table(&self, item: GenerateFor, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let what = self.generate_what_for(item);
        let Some(plan) = self.generate_plan.clone().filter(|p| p.item == item) else {
            return div().into_any_element();
        };
        let can_start = plan.any(what);
        let start = div()
            .id("generate-start")
            .flex_none()
            .h(px(24.))
            .px_3()
            .flex()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .text_size(px(12.))
            .when(can_start, |d| {
                d.border_color(t.accent).bg(t.accent_soft).text_color(t.text).cursor_pointer().hover(|s| s.bg(t.hover))
            })
            .when(!can_start, |d| d.border_color(t.border).bg(t.surface_alt).text_color(t.text_disabled))
            .child("Start")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(can_start, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| {
                    this.start_generate(item, what, cx);
                    this.close_menu(cx);
                    this.note_activity(cx);
                    cx.notify();
                }))
            });
        // One row: the heading, Start beside it, and the columns' names over
        // their radio buttons (the same cell width as the rows').
        let heading = div()
            .flex()
            .items_center()
            .gap_2()
            .mb_1()
            .child(div().flex_none().text_size(px(11.)).text_color(t.text_dim).child("(RE)GENERATE"))
            .child(start)
            .child(div().flex_1())
            .child(div().flex_none().flex().children(Gen::ALL.into_iter().map(|g| {
                let (name, tip) = match g {
                    Gen::No => ("No", "Leave it as it is"),
                    Gen::Missing => ("Missing", "Make it only where it is missing"),
                    Gen::Yes => ("Yes", "Make it again, also where it exists"),
                };
                div()
                    .id(SharedString::from(format!("generate-col-{g:?}")))
                    .flex_none()
                    .w(px(CELL_W))
                    .flex()
                    .justify_center()
                    .text_size(px(10.))
                    .text_color(t.text_dim)
                    .child(name)
                    .tooltip(tooltip(tip, t))
            })));
        let mut table = div().flex().flex_col().child(heading);
        for row in ROWS.into_iter().filter(|&row| applies(row, what)) {
            table = table.child(self.generate_row(row, &plan, what, 0, cx));
        }
        if applies(Row::Visualizations, what) {
            table = table.child(self.generate_row(Row::Visualizations, &plan, what, 0, cx));
            if plan.open {
                for row in visualization_rows().into_iter().filter(|&row| applies(row, what)) {
                    table = table.child(self.generate_row(row, &plan, what, 1, cx));
                }
            }
        }
        // A playlist with playlists in it: whether they are done too.
        if let GenerateFor::Playlist(id) = item
            && let Some(super::menu::MenuItem::Action { label, checked, run, .. }) = self.sub_playlists_toggle(id)
        {
            let on = checked == Some(true);
            table = table.child(
                div()
                    .id("generate-sub-playlists")
                    .mt_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl(px(4.))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .child(
                        div()
                            .size(px(14.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(3.))
                            .border_1()
                            .border_color(if on { t.accent } else { t.text_dim })
                            .when(on, |d| d.bg(t.accent).child(icon(Icon::Check, px(11.), gpui::white()))),
                    )
                    .child(label)
                    .tooltip(tooltip("Generate for the playlists in this one too.", t))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, w, cx| run(this, w, cx))),
            );
        }
        table.into_any_element()
    }

    fn generate_row(&self, row: Row, plan: &GeneratePlan, what: What, depth: usize, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        // The visualizations' row: which choices its rows have.
        let marks: Vec<(Gen, bool)> = match plan.get(row) {
            Some(g) => Gen::ALL.into_iter().map(|c| (c, c == g)).collect(),
            None => {
                let values: Vec<Gen> = visualization_rows()
                    .into_iter()
                    .filter(|&r| available(r, what))
                    .filter_map(|r| plan.get(r))
                    .collect();
                Gen::ALL.into_iter().map(|c| (c, values.contains(&c))).collect()
            }
        };
        let all_one = marks.iter().filter(|(_, on)| *on).count() == 1;
        let label = row_label(row);
        let mut head = div().flex_1().min_w_0().flex().items_center().gap_1().pl(px(4. + depth as f32 * 16.));
        let on = available(row, what);
        let color = if on { t.text } else { t.text_disabled };
        if depth == 0 {
            // The fold arrow's column, so every first-level icon lines up.
            head = head.child(div().flex_none().w(px(10.)).when(row == Row::Visualizations, |d| {
                d.child(icon(if plan.open { Icon::DropDown } else { Icon::ChevronRight }, px(10.), t.text_dim))
            }));
        }
        if let Some(ic) = row_icon(row) {
            head = head.child(icon(ic, px(14.), color));
        }
        head = head.child(div().min_w_0().truncate().child(label));
        let id_base = match row {
            Row::Barcode(i) => format!("generate-row-barcode-{i}"),
            _ => format!("generate-row-{}", row_label(row)),
        };
        let mut line = div()
            .flex()
            .items_center()
            .h(px(if depth > 0 { 20. } else { 22. }))
            .text_size(px(if depth > 0 { 11. } else { 12. }))
            .text_color(color)
            .rounded(px(4.))
            .when(on, |d| d.hover(|s| s.bg(t.hover)));
        if row == Row::Visualizations {
            let item = plan.item;
            line = line.child(
                div()
                    .id(SharedString::from(format!("{id_base}-open")))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .cursor_pointer()
                    .child(head)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(plan) = this.generate_plan.as_mut().filter(|p| p.item == item) {
                            plan.open = !plan.open;
                        }
                        cx.notify();
                    })),
            );
        } else if on {
            line = line.child(head);
        } else {
            let why = unavailable_why(row);
            line = line.child(
                div()
                    .id(SharedString::from(format!("{id_base}-why")))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .child(head)
                    .tooltip(tooltip(why, t)),
            );
        }
        if !on {
            // Nothing to choose: the columns stay empty.
            return line.child(div().flex_none().w(px(CELL_W * 3.)));
        }
        for (g, on) in marks {
            let item = plan.item;
            let mixed = on && !all_one;
            line = line.child(
                div()
                    .id(SharedString::from(format!("{id_base}-{g:?}")))
                    .flex_none()
                    .w(px(CELL_W))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .size(px(12.))
                            .rounded_full()
                            .border_1()
                            .border_color(if on && !mixed { t.accent } else { t.text_dim })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(on, |d| {
                                d.child(div().size(px(6.)).rounded_full().bg(if mixed { t.text_dim } else { t.accent }))
                            }),
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(plan) = this.generate_plan.as_mut().filter(|p| p.item == item) {
                            plan.set(row, g, what);
                        }
                        cx.notify();
                    })),
            );
        }
        line
    }

    /// Runs what the table says.
    fn start_generate(&mut self, target: GenerateFor, what: What, cx: &mut Context<Self>) {
        let Some(plan) = self.generate_plan.clone() else { return };
        let runs = |g: Gen| g != Gen::No;
        let missing = |g: Gen| g == Gen::Missing;
        let has = |row: Row| available(row, what);
        let collection = self.playlist_library.collection_id();
        let ids = match target {
            GenerateFor::Item(item) => Some(self.generate_ids(item)),
            GenerateFor::Playlist(_) => None,
        };
        // (waveform, single) as the playlist-wide command takes them.
        let assets = |this: &mut Self, waveform: bool, single: bool, missing_only: bool, cx: &mut Context<Self>| match (
            &ids, target,
        ) {
            (Some(ids), _) if waveform => this.generate_playlist_waveforms(Some(ids), missing_only, cx),
            (Some(ids), _) if single => this.generate_playlist_representatives_as(Some(ids), missing_only, cx),
            (Some(ids), _) => this.generate_playlist_items(Some(ids), missing_only, cx),
            (None, GenerateFor::Playlist(id)) => {
                this.generate_inactive_playlist_assets(collection, id, waveform, single, missing_only, cx)
            }
            (None, GenerateFor::Item(_)) => {}
        };
        if has(Row::Thumbnail) && runs(plan.thumbnail) {
            assets(self, false, true, missing(plan.thumbnail), cx);
        }
        if has(Row::Filmstrip) && runs(plan.filmstrip) {
            assets(self, false, false, missing(plan.filmstrip), cx);
        }
        if has(Row::Waveform) && runs(plan.waveform) {
            assets(self, true, false, missing(plan.waveform), cx);
        }
        if has(Row::Sync) && runs(plan.sync) {
            match (&ids, target) {
                (Some(ids), _) => self.generate_playlist_audio_sync_as(ids, missing(plan.sync), cx),
                (None, GenerateFor::Playlist(id)) => {
                    self.generate_inactive_audio_sync(collection, id, missing(plan.sync), cx)
                }
                (None, GenerateFor::Item(_)) => {}
            }
        }
        // The visualizations: those only missing, then those made again.
        for force in [false, true] {
            let wanted =
                |row: Row| available(row, what) && plan.get(row) == Some(if force { Gen::Yes } else { Gen::Missing });
            let mut selection = VisualizationSelection {
                bitrate_video: wanted(Row::BitrateVideo),
                bitrate_audio: wanted(Row::BitrateAudio),
                ..Default::default()
            };
            for (i, mode) in BarcodeImportRules::MODES.into_iter().enumerate() {
                selection.barcodes.set_enabled(mode, wanted(Row::Barcode(i)));
            }
            if !selection.any() {
                continue;
            }
            match (&ids, target) {
                (Some(ids), _) => self.generate_playlist_visualizations(ids, selection, force, cx),
                (None, GenerateFor::Playlist(id)) => {
                    self.generate_inactive_visualizations(collection, id, selection, force, cx)
                }
                (None, GenerateFor::Item(_)) => {}
            }
        }
    }
}
