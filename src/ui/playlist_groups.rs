//! The playlist's groups (Sort items' neighbour, "Group items"): by the
//! track synchronizing would put an item on (its camera, with its gamma and
//! gamut, or a sound recorder's folder), by folder, by recording date or by
//! media type. Each group has a header row that folds it; sorting applies
//! within each group. What groups are worked out from is NAVP's probe cache
//! (nothing is opened), remembered per item.
//!
//! The list draws headers and items as rows of one height
//! (`playlist_rows`); everything else (keys, selection, scrolling to an
//! item) goes by the items shown (`visible_playlist_indices`), and
//! `playlist_list_row` turns an item's place into its row.

use super::dialogs::Dialog;
use super::menu::MenuItem;
use super::player::PlayerView;
use super::render::PlaylistDrag;
use crate::engine::MediaSource;
use crate::icons::Icon;
use crate::playlist::PlaylistItem;
use crate::playlist::collections::{PlaylistItemId, SyncGroups};
use crate::settings::PlaylistGroup;
use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, MouseDownEvent, SharedString, Window, div, prelude::*, px, relative,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// A row of the grouped playlist.
#[derive(Clone, Debug)]
pub(super) enum PlRow {
    Header(GroupHeader),
    /// The item at this place in the items shown.
    Item(usize),
}

#[derive(Clone, Debug)]
pub(super) struct GroupHeader {
    /// What folding remembers it by (`fold_key`).
    pub key: String,
    /// The group's own key (a sync track's, for moving items to it).
    pub group: String,
    /// Sync tracks, which the user may change.
    pub editable: bool,
    pub label: String,
    /// A second, dimmer part (a folder's path).
    pub detail: Option<String>,
    pub count: usize,
    pub duration: f64,
    pub folded: bool,
}

/// An item's group: its key, the name shown, and what groups are ordered by.
#[derive(Clone, Debug)]
pub(super) struct GroupOf {
    key: String,
    label: String,
    detail: Option<String>,
    order: String,
}

impl GroupOf {
    fn new(key: impl Into<String>, label: impl Into<String>, order: impl Into<String>) -> Self {
        GroupOf { key: key.into(), label: label.into(), detail: None, order: order.into() }
    }
}

/// Remembered groups: (grouping, item's source key) → group. Only what was
/// known for sure is remembered (a file not probed yet is asked again).
pub(super) type GroupMemo = std::cell::RefCell<HashMap<(PlaylistGroup, String), GroupOf>>;

impl PlayerView {
    /// `base` (the items shown, in their order) grouped: the items shown
    /// (folded groups' left out) and the rows to draw.
    pub(super) fn playlist_grouped(&self, base: Vec<usize>) -> (Vec<usize>, Vec<PlRow>) {
        let mode = self.settings.playlist_group;
        if mode == PlaylistGroup::None {
            let rows = (0..base.len()).map(PlRow::Item).collect();
            return (base, rows);
        }
        // Pinned items (a cameras' folder's sequence) stand above every
        // group, in none.
        let (pinned, base): (Vec<usize>, Vec<usize>) = base.into_iter().partition(|&i| self.pinned_first(i));
        let mut groups: Vec<(GroupOf, Vec<usize>)> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        let of = self.groups_of(&base, mode);
        for (i, group) in base.into_iter().zip(of) {
            match at.get(&group.key) {
                Some(&g) => groups[g].1.push(i),
                None => {
                    at.insert(group.key.clone(), groups.len());
                    groups.push((group, vec![i]));
                }
            }
        }
        // One group (a folder's videos, most often) is no grouping: no header.
        if groups.len() <= 1 {
            let shown: Vec<usize> = pinned.into_iter().chain(groups.into_iter().flat_map(|(_, items)| items)).collect();
            let rows = (0..shown.len()).map(PlRow::Item).collect();
            return (shown, rows);
        }
        groups.sort_by(|a, b| a.0.order.cmp(&b.0.order).then_with(|| a.0.label.cmp(&b.0.label)));
        let mut rows: Vec<PlRow> = (0..pinned.len()).map(PlRow::Item).collect();
        let mut shown = pinned;
        for (group, items) in groups {
            let key = fold_key(mode, &group.key);
            let folded = self.settings.playlist_groups_folded.contains(&key);
            let duration =
                items.iter().filter_map(|&i| self.playlist.items[i].duration).filter(|d| d.is_finite()).sum();
            rows.push(PlRow::Header(GroupHeader {
                key,
                group: group.key.clone(),
                editable: mode == PlaylistGroup::SyncTracks,
                label: group.label,
                detail: group.detail,
                count: items.len(),
                duration,
                folded,
            }));
            if !folded {
                for i in items {
                    rows.push(PlRow::Item(shown.len()));
                    shown.push(i);
                }
            }
        }
        (shown, rows)
    }

    /// The rows the playlist draws (headers and items).
    pub(super) fn playlist_rows(&self, cx: &gpui::App) -> Vec<PlRow> {
        self.playlist_grouped(self.ungrouped_playlist_indices(cx)).1
    }

    /// The row of the item at `place` in the items shown.
    pub(super) fn playlist_list_row(&self, place: usize, cx: &gpui::App) -> usize {
        if self.settings.playlist_group == PlaylistGroup::None {
            return place;
        }
        self.playlist_rows(cx).iter().position(|row| matches!(row, PlRow::Item(p) if *p == place)).unwrap_or(place)
    }

    pub(super) fn set_playlist_group(&mut self, mode: PlaylistGroup, cx: &mut Context<Self>) {
        if self.settings.playlist_group != mode {
            self.settings.playlist_group = mode;
            self.playlist_view_order_changed(cx);
        }
    }

    pub(super) fn toggle_playlist_group_fold(&mut self, key: &str, cx: &mut Context<Self>) {
        let folded = &mut self.settings.playlist_groups_folded;
        match folded.iter().position(|k| k == key) {
            Some(i) => {
                folded.remove(i);
            }
            None => folded.push(key.to_owned()),
        }
        self.settings.save();
        cx.notify();
    }

    /// A group's header row: fold arrow, name, and how many items of what length.
    pub(super) fn playlist_group_header(&self, header: &GroupHeader, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let key = header.key.clone();
        let summary = if header.duration > 0.0 {
            format!("{} · {}", header.count, super::widgets::format_time(header.duration))
        } else {
            header.count.to_string()
        };
        div()
            .id(SharedString::from(format!("pl-group-{}", header.key)))
            .h(px(self.playlist_row_height()))
            .w_full()
            .flex()
            .items_end()
            .child(
                div()
                    .w_full()
                    .h(px(26.))
                    .px_2()
                    .gap_1()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(t.chrome_border)
                    .cursor_pointer()
                    .hover(|s| s.bg(t.hover))
                    .child(super::widgets::icon(
                        if header.folded { Icon::ChevronRight } else { Icon::DropDown },
                        px(12.),
                        t.text_dim,
                    ))
                    .child(
                        div()
                            .min_w_0()
                            // Alone (no folder path beside it) it may take the row.
                            .when(header.detail.is_some(), |d| d.flex_none().max_w(relative(0.7)))
                            .when(header.detail.is_none(), |d| d.flex_1())
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.accent)
                            .child(header.label.to_uppercase()),
                    )
                    .when_some(header.detail.clone(), |d, detail| {
                        d.child(
                            div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(t.text_dim).child(detail),
                        )
                    })
                    .child(div().flex_none().text_size(px(11.)).text_color(t.text_dim).child(summary)),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                if !ev.is_right_click() {
                    this.toggle_playlist_group_fold(&key, cx);
                }
            }))
            .on_mouse_down(MouseButton::Right, {
                let group = header.editable.then(|| header.group.clone());
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let mut items = match &group {
                        Some(group) => {
                            let mut items = this.sync_group_menu(group, cx);
                            items.push(MenuItem::Separator);
                            items
                        }
                        None => Vec::new(),
                    };
                    items.extend(fold_all_items());
                    this.open_menu(items, ev.position, None, cx);
                    cx.stop_propagation();
                })
            })
            .when(header.editable, |d| {
                let dropped = header.group.clone();
                d.drag_over::<PlaylistDrag>(move |s, _, _, _| s.bg(t.accent_soft)).on_drop(cx.listener(
                    move |this, drag: &PlaylistDrag, _, cx| {
                        this.playlist_dragging = false;
                        this.pl_drop = None;
                        this.move_to_sync_group(&drag.ids, &dropped, cx);
                        cx.stop_propagation();
                    },
                ))
            })
            .into_any_element()
    }

    /// A sync group header's right-click menu.
    fn sync_group_menu(&self, key: &str, cx: &gpui::App) -> Vec<MenuItem> {
        let rename = key.to_owned();
        let dissolve = key.to_owned();
        let user = key.starts_with(USER);
        let changed = user || self.sync_groups().names.contains_key(key) || {
            let chosen = self.sync_groups();
            self.sync_group_items(key)
                .iter()
                .filter_map(|id| self.playlist.items.iter().find(|item| item.id == *id))
                .any(|item| chosen.items.contains_key(&item.persistent_id))
        };
        let others: Vec<MenuItem> = self
            .sync_group_choices(cx)
            .into_iter()
            .filter(|(other, _)| other != key)
            .map(|(into, name)| {
                let from = key.to_owned();
                MenuItem::action(name, move |this, _, cx| this.merge_sync_groups(&from, &into, cx))
            })
            .collect();
        let mut menu = vec![
            MenuItem::action("Rename group…", move |this, w, cx| {
                this.ask_sync_group_name(SyncGroupEdit::Rename(rename.clone()), w, cx)
            }),
            MenuItem::submenu("Merge into", others.clone()).enabled(!others.is_empty()),
            MenuItem::Separator,
            MenuItem::action(if user { "Remove group" } else { "Back to automatic grouping" }, move |this, _, cx| {
                this.dissolve_sync_group(&dissolve, cx)
            })
            .enabled(changed),
        ];
        let select = key.to_owned();
        menu.insert(
            0,
            MenuItem::action("Select its items", move |this, _, cx| {
                let ids = this.sync_group_items(&select);
                this.playlist_selection.clear();
                for id in ids {
                    if let Some(index) = this.playlist.items.iter().position(|item| item.id == id) {
                        this.playlist_selection.click(&this.playlist.items, index, true, false);
                    }
                }
                cx.notify();
            }),
        );
        menu
    }

    /// The playlist item menu's way to sync groups (while grouped by them).
    pub(super) fn sync_group_item_menu(&self, ids: &[u64], cx: &gpui::App) -> Option<MenuItem> {
        if self.settings.playlist_group != PlaylistGroup::SyncTracks {
            return None;
        }
        let mut items: Vec<MenuItem> = self
            .sync_group_choices(cx)
            .into_iter()
            .map(|(key, name)| {
                let ids = ids.to_vec();
                MenuItem::action(name, move |this, _, cx| this.move_to_sync_group(&ids, &key, cx))
            })
            .collect();
        items.push(MenuItem::Separator);
        let new = ids.to_vec();
        items.push(MenuItem::action("New group…", move |this, w, cx| {
            this.ask_sync_group_name(SyncGroupEdit::New(new.clone()), w, cx)
        }));
        let reset = ids.to_vec();
        let chosen = self.sync_groups();
        let moved = self
            .playlist
            .items
            .iter()
            .any(|item| ids.contains(&item.id) && chosen.items.contains_key(&item.persistent_id));
        items.push(
            MenuItem::action("Back to its camera's group", move |this, _, cx| this.reset_sync_group_of(&reset, cx))
                .enabled(moved),
        );
        Some(MenuItem::submenu("Move to sync group", items))
    }

    /// The groups of the items at `indices`: as worked out, and for sync
    /// tracks as the user changed them.
    fn groups_of(&self, indices: &[usize], mode: PlaylistGroup) -> Vec<GroupOf> {
        let mut groups: Vec<_> = indices.iter().map(|&i| self.group_of(&self.playlist.items[i], mode)).collect();
        if mode != PlaylistGroup::SyncTracks {
            return groups;
        }
        // Several cameras of one model: numbered in their names.
        let paths: Vec<std::path::PathBuf> = indices
            .iter()
            .map(|&i| match &self.playlist.items[i].source {
                crate::engine::MediaSource::File(path) => path.clone(),
                _ => Default::default(),
            })
            .collect();
        crate::engine::audio_alignment::tell_cameras_apart(
            groups.iter_mut().zip(&paths).map(|(g, path)| (g.key.as_str(), path.as_path(), &mut g.label)),
        );
        let chosen = self.sync_groups();
        if chosen.is_empty() {
            return groups;
        }
        // A camera's own name, for items moved to its group.
        let mut names: HashMap<String, String> =
            groups.iter().map(|group| (group.key.clone(), group.label.clone())).collect();
        names.extend(chosen.names.iter().map(|(key, name)| (key.clone(), name.clone())));
        for (&i, group) in indices.iter().zip(groups.iter_mut()) {
            if let Some(key) = chosen.items.get(&self.playlist.items[i].persistent_id) {
                group.key = key.clone();
                group.detail = None;
            }
            if let Some(name) = chosen.names.get(&group.key).or_else(|| names.get(&group.key)) {
                group.label = name.clone();
            }
            if group.key.starts_with(USER) || chosen.names.contains_key(&group.key) {
                // Cameras first, then sound recorders, as on the timeline.
                let sound = group.key.starts_with("audio:");
                group.order = format!("{}{}", u8::from(sound), group.label.to_lowercase());
            }
        }
        groups
    }

    /// The sync groups the user chose for the playlist playing (a temporary
    /// session keeps them until it ends).
    pub(super) fn sync_groups(&self) -> SyncGroups {
        match self.play_modes_owner() {
            Some(id) => self.playlist_library.playlist_place(id).map(|p| p.sync_groups.clone()).unwrap_or_default(),
            None => self.temporary_sync_groups.clone(),
        }
    }

    fn change_sync_groups(&mut self, change: impl FnOnce(&mut SyncGroups), cx: &mut Context<Self>) {
        let present: HashSet<PlaylistItemId> = self.playlist.items.iter().map(|item| item.persistent_id).collect();
        let tidy = move |groups: &mut SyncGroups| {
            change(groups);
            // Items no longer in the playlist, and names of groups now empty.
            groups.items.retain(|id, _| present.contains(id));
            groups.locations.retain(|id, _| present.contains(id));
            groups.clock.retain(|id| present.contains(id));
            if groups.clock_start.is_some_and(|(id, _)| !present.contains(&id)) {
                groups.clock_start = None;
            }
            let used: HashSet<String> = groups.items.values().cloned().collect();
            groups.names.retain(|key, _| !key.starts_with(USER) || used.contains(key));
        };
        match self.play_modes_owner() {
            Some(id) => {
                if let Err(err) = self.playlist_library.set_playlist_place(id, |p| tidy(&mut p.sync_groups)) {
                    log::warn!("could not keep the sync groups with the playlist: {err}");
                    self.osd("Could not save the sync groups", cx);
                }
            }
            None => tidy(&mut self.temporary_sync_groups),
        }
        cx.notify();
    }

    /// Puts items `ids` in sync group `key` (back to automatic where that is
    /// their camera's own).
    pub(super) fn move_to_sync_group(&mut self, ids: &[u64], key: &str, cx: &mut Context<Self>) {
        let moves: Vec<(PlaylistItemId, bool)> = self
            .playlist
            .items
            .iter()
            .filter(|item| ids.contains(&item.id))
            .map(|item| (item.persistent_id, self.group_of(item, PlaylistGroup::SyncTracks).key == key))
            .collect();
        let key = key.to_owned();
        self.change_sync_groups(
            move |groups| {
                for (id, own) in moves {
                    if own {
                        groups.items.remove(&id);
                    } else {
                        groups.items.insert(id, key.clone());
                    }
                }
            },
            cx,
        );
    }

    /// Items `ids` back in their camera's group.
    pub(super) fn reset_sync_group_of(&mut self, ids: &[u64], cx: &mut Context<Self>) {
        let pids: Vec<_> =
            self.playlist.items.iter().filter(|item| ids.contains(&item.id)).map(|item| item.persistent_id).collect();
        self.change_sync_groups(move |groups| pids.iter().for_each(|id| drop(groups.items.remove(id))), cx);
    }

    /// The items in sync group `key` now.
    pub(super) fn sync_group_items(&self, key: &str) -> Vec<u64> {
        let all: Vec<usize> = (0..self.playlist.items.len()).collect();
        let groups = self.groups_of(&all, PlaylistGroup::SyncTracks);
        all.into_iter()
            .zip(groups)
            .filter(|(_, group)| group.key == key)
            .map(|(i, _)| self.playlist.items[i].id)
            .collect()
    }

    /// The sync groups shown, as (key, name), for moving items to one.
    pub(super) fn sync_group_choices(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.playlist_rows(cx)
            .into_iter()
            .filter_map(|row| match row {
                PlRow::Header(header) if header.editable => Some((header.group, header.label)),
                _ => None,
            })
            .collect()
    }

    pub(super) fn merge_sync_groups(&mut self, from: &str, into: &str, cx: &mut Context<Self>) {
        let ids = self.sync_group_items(from);
        self.move_to_sync_group(&ids, into, cx);
        let from = from.to_owned();
        self.change_sync_groups(move |groups| drop(groups.names.remove(&from)), cx);
    }

    /// Every item of sync group `key` back with its camera, and its name gone.
    pub(super) fn dissolve_sync_group(&mut self, key: &str, cx: &mut Context<Self>) {
        let ids = self.sync_group_items(key);
        self.reset_sync_group_of(&ids, cx);
        let key = key.to_owned();
        self.change_sync_groups(move |groups| drop(groups.names.remove(&key)), cx);
    }

    pub(super) fn ask_sync_group_name(&mut self, edit: SyncGroupEdit, window: &mut Window, cx: &mut Context<Self>) {
        // Its camera becomes the time-of-day camera unless another one is.
        if let SyncGroupEdit::ClockStart(id) = &edit {
            let pid = self.playlist.items.iter().find(|item| item.id == *id).map(|item| item.persistent_id);
            let clock = self.sync_groups().clock;
            self.clock_sets_camera = clock.is_empty() || pid.is_some_and(|pid| clock.contains(&pid));
        }
        self.sync_group_edit = Some(edit);
        self.show_dialog(Dialog::SyncGroupName, window, cx);
    }

    /// When item `id` started by its camera's clock (wall-clock seconds), if
    /// the probe cache knows.
    pub(super) fn camera_clock_start(&self, id: u64) -> Option<i64> {
        let item = self.playlist.items.iter().find(|item| item.id == id)?;
        let MediaSource::File(path) = &item.source else { return None };
        let info = crate::engine::probe::cached_info(path)?;
        crate::engine::audio_alignment::clock_start(path, &info)
    }

    /// The real start time set for item `id`, if one is.
    pub(super) fn real_start_of(&self, id: u64) -> Option<i64> {
        let pid = self.playlist.items.iter().find(|item| item.id == id)?.persistent_id;
        self.sync_groups().clock_start.filter(|(at, _)| *at == pid).map(|(_, at)| at)
    }

    /// The name the dialog starts with.
    pub(super) fn sync_group_edit_name(&self, cx: &gpui::App) -> String {
        match &self.sync_group_edit {
            // The real start set, else what the camera's clock says: a wrong
            // clock shows at once, and a time is changed rather than typed.
            Some(SyncGroupEdit::ClockStart(id)) => self
                .real_start_of(*id)
                .or_else(|| self.camera_clock_start(*id))
                .map(crate::sequence::format_wall_clock)
                .unwrap_or_default(),
            Some(SyncGroupEdit::Rename(key)) => self
                .sync_group_choices(cx)
                .into_iter()
                .find(|(k, _)| k == key)
                .map(|(_, name)| name)
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// The dialog's name typed: a new group of the items, or a group renamed
    /// (empty: its camera's name again).
    pub(super) fn sync_group_named(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let name = name.trim().to_owned();
        match self.sync_group_edit.take() {
            Some(SyncGroupEdit::New(ids)) => {
                if name.is_empty() {
                    return self.osd("Type a name", cx);
                }
                let key = format!("{USER}{}", uuid::Uuid::new_v4());
                let items: Vec<PlaylistItemId> = self
                    .playlist
                    .items
                    .iter()
                    .filter(|item| ids.contains(&item.id))
                    .map(|item| item.persistent_id)
                    .collect();
                self.change_sync_groups(
                    move |groups| {
                        for id in items {
                            groups.items.insert(id, key.clone());
                        }
                        groups.names.insert(key, name);
                    },
                    cx,
                );
            }
            Some(SyncGroupEdit::ClockStart(id)) => {
                let Some(item) = self.playlist.items.iter().find(|item| item.id == id) else { return };
                let pid = item.persistent_id;
                // The camera's own time left as it was: no correction.
                let own = self.camera_clock_start(id);
                let at = if name.is_empty() {
                    None
                } else {
                    match crate::sequence::parse_wall_clock(&name).filter(|at| Some(*at) != own) {
                        None if crate::sequence::parse_wall_clock(&name).is_some() => None,
                        Some(at) => Some(at),
                        None => {
                            self.sync_group_edit = Some(SyncGroupEdit::ClockStart(id));
                            return self.osd("Type a date and time, like 2026-02-05 11:06:59", cx);
                        }
                    }
                };
                let camera = self.clock_sets_camera;
                self.change_sync_groups(
                    move |groups| {
                        if at.is_some() || groups.clock_start.is_some_and(|(of, _)| of == pid) {
                            groups.clock_start = at.map(|at| (pid, at));
                        }
                        if camera {
                            groups.clock.insert(pid);
                        } else {
                            groups.clock.remove(&pid);
                        }
                    },
                    cx,
                );
            }
            Some(SyncGroupEdit::Location(ids)) => {
                if name.is_empty() {
                    return self.osd("Type a name", cx);
                }
                self.set_location(&ids, Some(name), cx);
            }
            Some(SyncGroupEdit::Rename(key)) => self.change_sync_groups(
                move |groups| {
                    if name.is_empty() && !key.starts_with(USER) {
                        groups.names.remove(&key);
                    } else if !name.is_empty() {
                        groups.names.insert(key, name);
                    }
                },
                cx,
            ),
            None => {}
        }
        self.close_dialog(window, cx);
    }

    /// The locations named in this playlist, sorted.
    fn location_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.sync_groups().locations.into_values().flatten().collect();
        names.sort();
        names.dedup();
        names
    }

    /// Items `ids` recorded at `location` too, or (all of them there
    /// already) no longer; none: at no location in particular.
    pub(super) fn set_location(&mut self, ids: &[u64], location: Option<String>, cx: &mut Context<Self>) {
        let pids: Vec<PlaylistItemId> =
            self.playlist.items.iter().filter(|item| ids.contains(&item.id)).map(|item| item.persistent_id).collect();
        self.change_sync_groups(
            move |groups| {
                let Some(location) = location else {
                    return pids.iter().for_each(|id| drop(groups.locations.remove(id)));
                };
                let all = pids.iter().all(|id| groups.locations.get(id).is_some_and(|l| l.contains(&location)));
                for id in pids {
                    let places = groups.locations.entry(id).or_default();
                    if all {
                        places.retain(|l| *l != location);
                    } else if !places.contains(&location) {
                        places.push(location.clone());
                    }
                }
                groups.locations.retain(|_, places| !places.is_empty());
            },
            cx,
        );
    }

    /// The playlist item menu's "Recorded at": the location of the items
    /// `ids`, and whether their camera keeps the time of day.
    pub(super) fn location_item_menu(&self, ids: &[u64]) -> Option<MenuItem> {
        let items: Vec<&PlaylistItem> = self
            .playlist
            .items
            .iter()
            .filter(|item| ids.contains(&item.id) && matches!(item.source, MediaSource::File(_)))
            .collect();
        if items.is_empty() {
            return None;
        }
        let chosen = self.sync_groups();
        let all_at = |name: &str| {
            items
                .iter()
                .all(|item| chosen.locations.get(&item.persistent_id).is_some_and(|l| l.iter().any(|l| l == name)))
        };
        let mut menu: Vec<MenuItem> = self
            .location_names()
            .into_iter()
            .map(|name| {
                let ids = ids.to_vec();
                let on = all_at(&name);
                MenuItem::action(name.clone(), move |this, _, cx| this.set_location(&ids, Some(name.clone()), cx))
                    .checked(on)
            })
            .collect();
        let new = ids.to_vec();
        menu.push(MenuItem::action("New location…", move |this, w, cx| {
            this.ask_sync_group_name(SyncGroupEdit::Location(new.clone()), w, cx)
        }));
        let none = ids.to_vec();
        let any = items.iter().any(|item| chosen.locations.contains_key(&item.persistent_id));
        menu.push(MenuItem::action("No location", move |this, _, cx| this.set_location(&none, None, cx)).enabled(any));
        menu.push(MenuItem::Separator);
        let clock = items.iter().all(|item| chosen.clock.contains(&item.persistent_id));
        let pids: Vec<PlaylistItemId> = items.iter().map(|item| item.persistent_id).collect();
        menu.push(
            MenuItem::action("Time-of-day camera", move |this, _, cx| {
                let pids = pids.clone();
                this.change_sync_groups(
                    move |groups| {
                        for id in pids {
                            if clock {
                                groups.clock.remove(&id);
                            } else {
                                groups.clock.insert(id);
                            }
                        }
                    },
                    cx,
                )
            })
            .checked(clock),
        );
        if let [item] = items[..] {
            let id = item.id;
            let set = chosen.clock_start.is_some_and(|(pid, _)| pid == item.persistent_id);
            menu.push(
                MenuItem::action("Its real start time…", move |this, w, cx| {
                    this.ask_sync_group_name(SyncGroupEdit::ClockStart(id), w, cx)
                })
                .checked(set),
            );
        }
        menu.push(MenuItem::Separator);
        let marked = !chosen.locations.is_empty() || !chosen.clock.is_empty() || chosen.clock_start.is_some();
        menu.push(
            MenuItem::action("Clear all locations in the playlist", |this, _, cx| {
                this.change_sync_groups(
                    |groups| {
                        groups.locations.clear();
                        groups.clock.clear();
                        groups.clock_start = None;
                    },
                    cx,
                )
            })
            .enabled(marked),
        );
        Some(MenuItem::submenu("Recorded at", menu))
    }

    /// Where the items `ids` were recorded and which are the time-of-day
    /// camera's (`ExportOptions::locations`, `clock`).
    pub(super) fn chosen_clock_start(&self) -> Option<(std::path::PathBuf, i64)> {
        let (pid, at) = self.sync_groups().clock_start?;
        let item = self.playlist.items.iter().find(|item| item.persistent_id == pid)?;
        match &item.source {
            MediaSource::File(path) => Some((path.clone(), at)),
            _ => None,
        }
    }

    pub(super) fn chosen_locations(
        &self,
        ids: &[u64],
    ) -> (HashMap<std::path::PathBuf, Vec<String>>, HashSet<std::path::PathBuf>) {
        let chosen = self.sync_groups();
        let mut locations = HashMap::new();
        let mut clock = HashSet::new();
        for item in self.playlist.items.iter().filter(|item| ids.contains(&item.id)) {
            let MediaSource::File(path) = &item.source else { continue };
            if let Some(location) = chosen.locations.get(&item.persistent_id) {
                locations.insert(path.clone(), location.clone());
            }
            if chosen.clock.contains(&item.persistent_id) {
                clock.insert(path.clone());
            }
        }
        (locations, clock)
    }

    /// The tracks synchronizing the items `ids` puts them on where the user
    /// chose (`ExportOptions::tracks`).
    pub(super) fn chosen_sync_tracks(&self, ids: &[u64]) -> HashMap<std::path::PathBuf, (String, String)> {
        let chosen = self.sync_groups();
        if chosen.is_empty() {
            return HashMap::new();
        }
        let indices: Vec<usize> = (0..self.playlist.items.len()).collect();
        let groups = self.groups_of(&indices, PlaylistGroup::SyncTracks);
        self.playlist
            .items
            .iter()
            .zip(groups)
            .filter(|(item, group)| {
                ids.contains(&item.id)
                    && (chosen.items.contains_key(&item.persistent_id) || chosen.names.contains_key(&group.key))
            })
            .filter_map(|(item, group)| match &item.source {
                MediaSource::File(path) => Some((path.clone(), (group.key, group.label))),
                _ => None,
            })
            .collect()
    }

    /// Folds every group shown, or unfolds every group of this grouping.
    pub(super) fn fold_all_playlist_groups(&mut self, fold: bool, cx: &mut Context<Self>) {
        let mode = self.settings.playlist_group;
        if mode == PlaylistGroup::None {
            return;
        }
        let prefix = fold_key(mode, "");
        let shown: Vec<String> = self
            .playlist_rows(cx)
            .into_iter()
            .filter_map(|row| match row {
                PlRow::Header(header) => Some(header.key),
                _ => None,
            })
            .collect();
        let folded = &mut self.settings.playlist_groups_folded;
        folded.retain(|key| !key.starts_with(&prefix));
        if fold {
            folded.extend(shown);
        }
        self.settings.save();
        cx.notify();
    }

    fn group_of(&self, item: &PlaylistItem, mode: PlaylistGroup) -> GroupOf {
        let memo_key = (mode, item.source.key());
        if let Some(found) = self.playlist_group_memo.borrow().get(&memo_key) {
            return found.clone();
        }
        let (group, sure) = group_of(item, mode);
        if sure {
            self.playlist_group_memo.borrow_mut().insert(memo_key, group.clone());
        }
        group
    }
}

/// The start of the keys of groups the user made.
const USER: &str = "user:";

/// What the sync group name dialog is for.
#[derive(Clone, Debug)]
pub(super) enum SyncGroupEdit {
    /// A new group of these items.
    New(Vec<u64>),
    /// A new location for these items.
    Location(Vec<u64>),
    /// The real time of day this item started at.
    ClockStart(u64),
    Rename(String),
}

/// Expand all and Collapse all, for menus.
pub(super) fn fold_all_items() -> [MenuItem; 2] {
    use super::actions::{PlaylistCollapseAllGroups, PlaylistExpandAllGroups};
    [
        MenuItem::action("Expand all groups", |this, _, cx| this.fold_all_playlist_groups(false, cx))
            .shortcut_of(&PlaylistExpandAllGroups),
        MenuItem::action("Collapse all groups", |this, _, cx| this.fold_all_playlist_groups(true, cx))
            .shortcut_of(&PlaylistCollapseAllGroups),
    ]
}

/// What folding remembers a group by.
fn fold_key(mode: PlaylistGroup, key: &str) -> String {
    format!("{mode:?}:{key}")
}

/// `item`'s group, and whether it is known for sure (not waiting for a probe).
fn group_of(item: &PlaylistItem, mode: PlaylistGroup) -> (GroupOf, bool) {
    let not_read = || (GroupOf::new("unread", "Not read yet", "9"), false);
    match mode {
        PlaylistGroup::None => (GroupOf::new("", "", ""), true),
        PlaylistGroup::Folder => match &item.source {
            MediaSource::File(path) => {
                let parent = path.parent().unwrap_or(Path::new(""));
                let name = parent
                    .file_name()
                    .map_or_else(|| parent.display().to_string(), |n| n.to_string_lossy().into_owned());
                let mut group = GroupOf::new(parent.display().to_string(), name, format!("0{}", parent.display()));
                group.detail = parent.parent().map(|p| p.display().to_string());
                (group, true)
            }
            _ => (GroupOf::new("other", "Streams and discs", "1"), true),
        },
        PlaylistGroup::MediaType => {
            let (key, label, order) = match &item.source {
                MediaSource::File(path) if crate::image_sequence::is_image_sequence_file(path) => {
                    ("images", "Image sequences", "4")
                }
                MediaSource::File(path) if crate::subclips::read_cached(path).is_some() => {
                    ("subclips", "Subclips", "5")
                }
                MediaSource::File(path) if crate::sequence::is_sequence_path(path) => {
                    ("sequences", "Sequences and multicams", "3")
                }
                MediaSource::File(_) if !item.probed => return not_read(),
                MediaSource::File(_) if item.video_stream.is_some() => ("video", "Video", "0"),
                MediaSource::File(_) if item.audio_stream.is_some() => ("audio", "Audio", "1"),
                MediaSource::File(_) => ("other", "Other files", "8"),
                MediaSource::Dvd { .. } | MediaSource::Cd { .. } => ("discs", "Discs", "6"),
                _ => ("streams", "Streams", "7"),
            };
            (GroupOf::new(key, label, order), true)
        }
        PlaylistGroup::RecordingDate => {
            let MediaSource::File(path) = &item.source else {
                return (GroupOf::new("none", "No date", "9"), true);
            };
            let info = crate::engine::probe::cached_info(path);
            let recorded = info.as_ref().and_then(crate::engine::audio_alignment::recorded_at);
            let when = recorded.or_else(|| {
                let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
                Some(modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
            });
            match when {
                Some(seconds) => {
                    let date = local_date(seconds);
                    (GroupOf::new(date.clone(), date.clone(), format!("0{date}")), info.is_some())
                }
                None => (GroupOf::new("none", "No date", "9"), info.is_some()),
            }
        }
        PlaylistGroup::SyncTracks => {
            let MediaSource::File(path) = &item.source else {
                return (GroupOf::new("none", "Not recordings (streams, discs)", "8"), true);
            };
            if crate::sequence::is_sequence_path(path) || crate::image_sequence::is_image_sequence_file(path) {
                return (GroupOf::new("none", "Not recordings (sequences)", "8"), true);
            }
            let Some(info) = crate::engine::probe::cached_info(path) else { return not_read() };
            let (key, label) = crate::engine::audio_alignment::sync_track(path, &info);
            // Cameras first, then sound recorders, as on the timeline.
            let order = if key.starts_with("audio:") { "1" } else { "0" };
            (GroupOf::new(key, label.clone(), format!("{order}{}", label.to_lowercase())), true)
        }
    }
}

/// `2026-07-05` in local time.
fn local_date(seconds: i64) -> String {
    #[cfg(unix)]
    {
        let time = seconds as libc::time_t;
        let mut local = unsafe { std::mem::zeroed::<libc::tm>() };
        if !unsafe { libc::localtime_r(&time, &mut local) }.is_null() {
            return format!("{:04}-{:02}-{:02}", local.tm_year + 1900, local.tm_mon + 1, local.tm_mday);
        }
    }
    // Elsewhere (and should that fail): the UTC date.
    let days = seconds.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn utc_dates() {
        // Far from midnight, so any time zone gives the same day.
        assert_eq!(super::local_date(1_783_252_800), "2026-07-05");
    }
}
