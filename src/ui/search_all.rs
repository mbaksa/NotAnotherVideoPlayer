//! "All playlists" in the playlist's filter: the items of every playlist of
//! the collection that match, grouped by playlist. Linked folders are
//! searched as they were last read (their items are kept with the
//! playlist), without reading the folders again.

use super::collection_browse::RowKey;
use super::player::PlayerView;
use super::thumbnails::Preview;
use super::widgets::{format_time, icon};
use crate::engine::{MediaSource, probe};
use crate::fuzzy::{SearchField, SearchQuery};
use crate::icons::Icon;
use crate::playlist::PlaylistItem;
use crate::playlist::collections::{CollectionId, PlaylistId, PlaylistItemId, SearchReach, ThumbnailSelection};
use crate::playlist::session::{Library as PlaylistLibrary, ReadCollection, ReadPlaylist};
use crate::settings::ItemSearchScope;
use gpui::{
    App, Bounds, Context, InteractiveElement, IntoElement, MouseMoveEvent, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, canvas, div, prelude::FluentBuilder, px,
};
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Rows of the compact results list.
const ROW_HEIGHT: f32 = 26.;
/// Full rows (as the playlist's with thumbnails).
const FULL_ROW_HEIGHT: f32 = 52.;
/// Full rows read at a time, and kept at most.
const BATCH: usize = 8;
const KEPT: usize = 400;
/// Other collections are read again when searched after this long.
const REREAD: Duration = Duration::from_secs(30);
/// Hover ids of results (`Hover::id`) are kept apart from playlist items'.
const HOVER_BASE: u64 = 1 << 62;
/// At most this many items are listed (the rest: refine the search).
const MOST: usize = 2000;

#[derive(Clone)]
pub(super) enum Row {
    /// A playlist's name and how many of its items match.
    Playlist(String, usize),
    /// An item: index into `hits`.
    Hit(usize),
}

#[derive(Clone)]
pub(super) struct Hit {
    pub playlist: PlaylistId,
    pub item: PlaylistItemId,
    pub title: String,
    source: MediaSource,
    custom: Option<String>,
    choice: Option<ThumbnailSelection>,
    /// Another collection's item (`None`: the collection open).
    collection: Option<CollectionId>,
}

/// A full row's item (with what the probe cache knows) and its thumbnail.
struct Full {
    source: MediaSource,
    item: PlaylistItem,
    preview: Option<Preview>,
}

#[derive(Default)]
pub(super) struct AllSearch {
    /// What the results were made for: the query and the collection's
    /// size (items added or removed anywhere make them again).
    pub(super) key: Option<(String, usize, usize, usize)>,
    pub hits: Vec<Hit>,
    pub rows: Vec<Row>,
    /// The hit chosen (index into `hits`).
    pub selected: usize,
    pub scroll: UniformListScrollHandle,
    /// More matched than are listed.
    pub more: bool,
    /// Full rows read (by playlist and item), oldest first.
    full: HashMap<(PlaylistId, PlaylistItemId), Full>,
    order: VecDeque<(PlaylistId, PlaylistItemId)>,
    reading: bool,
    /// The other collections as last read: when, read beside which, what.
    others: Option<(Instant, Option<CollectionId>, Arc<Vec<ReadCollection>>)>,
    reading_others: bool,
    /// Found but not listed: camera-numbered files, items of playlists left
    /// out of wider searches (`SearchReach`).
    left_out: (usize, usize),
    /// The user asked to see them this time.
    pub show_left_out: bool,
}

impl PlayerView {
    /// Whether the playlist's filter lists every playlist's items now.
    pub(super) fn searching_all(&self, cx: &App) -> bool {
        self.playlist_filter_open
            && self.settings.playlist_filter_scope != ItemSearchScope::Playlist
            && !self.playlist_filter_text(cx).trim().is_empty()
    }

    pub(super) fn playlist_filter_text(&self, cx: &App) -> String {
        self.inputs.get("playlist_filter").map(|input| input.read(cx).text()).unwrap_or_default()
    }

    /// F3 with the filter open: the playing playlist, every playlist of
    /// the collection, every collection, and round again.
    pub(super) fn cycle_filter_scope(&mut self, cx: &mut Context<Self>) {
        let next = self.settings.playlist_filter_scope.next();
        self.set_filter_scope(next, cx);
    }

    pub(super) fn set_filter_scope(&mut self, scope: ItemSearchScope, cx: &mut Context<Self>) {
        self.settings.playlist_filter_scope = scope;
        self.settings.save();
        self.all_search.key = None;
        cx.notify();
    }

    /// The other collections as last read (read again in the background
    /// when older than `REREAD`), for searching every collection.
    pub(super) fn other_collections(&mut self, cx: &mut Context<Self>) -> Option<Arc<Vec<ReadCollection>>> {
        let current = self.playlist_library.collection_id();
        let fresh = self.all_search.others.as_ref().is_some_and(|(at, of, _)| *of == current && at.elapsed() < REREAD);
        if !fresh && !self.all_search.reading_others {
            self.all_search.reading_others = true;
            let task = cx.background_executor().spawn(async move { PlaylistLibrary::read_collections(current) });
            cx.spawn(async move |this, cx| {
                let read = task.await;
                let _ = this.update(cx, |v, cx| {
                    v.all_search.reading_others = false;
                    match read {
                        Ok(read) => {
                            v.all_search.others = Some((Instant::now(), current, Arc::new(read)));
                            v.all_search.key = None;
                            cx.notify();
                        }
                        Err(err) => log::warn!("Could not read the other collections: {err}"),
                    }
                });
            })
            .detach();
        }
        self.all_search.others.as_ref().filter(|(_, of, _)| *of == current).map(|(_, _, read)| read.clone())
    }

    /// Makes the results again when the query or the collection changed.
    fn refresh_all_search(&mut self, cx: &mut Context<Self>) {
        let scope = self.settings.playlist_filter_scope;
        let others = if scope == ItemSearchScope::AllCollections { self.other_collections(cx) } else { None };
        let query_text = self.playlist_filter_text(cx);
        let library = &self.playlist_library;
        let ids: Vec<PlaylistId> = library.playlist_summary_headers(false).iter().map(|h| h.id).collect();
        let total: usize =
            ids.iter().map(|&id| library.playlist_browse_snapshot(id).map_or(0, |s| s.sources.len())).sum();
        let others_stamp = others.as_ref().map_or(0, |o| Arc::as_ptr(o) as usize);
        let key = (query_text.clone(), ids.len(), total + self.playlist.items.len(), others_stamp);
        if self.all_search.key.as_ref() == Some(&key) {
            return;
        }
        let query = SearchQuery::new(&query_text);
        let active = library.active_playlist_id();
        let show = self.all_search.show_left_out;
        let skip_cameras = self.settings.wider_search_skips_camera_files && !show;
        // Seldom looked for by name, and many: a camera's numbered files
        // (unless the user titled them).
        let camera = |source: &MediaSource, custom: Option<&String>| {
            skip_cameras
                && custom.is_none()
                && matches!(source, MediaSource::File(path) if crate::playlist::camera_numbered(path))
        };
        let (mut cameras_left, mut playlists_left) = (0, 0);
        let mut hits = Vec::new();
        let mut rows = Vec::new();
        let mut more = false;
        // The playing playlist first, then the others in the collection's order.
        let mut order = ids;
        if let Some(active) = active
            && let Some(at) = order.iter().position(|&id| id == active)
        {
            let id = order.remove(at);
            order.insert(0, id);
        }
        for id in order {
            if hits.len() >= MOST {
                more = true;
                break;
            }
            let found: Vec<Hit> = if Some(id) == active {
                // Its items as they are now (with their read titles).
                self.playlist
                    .items
                    .iter()
                    .filter(|item| {
                        let mut fields = vec![
                            SearchField::new(&item.display_title()),
                            SearchField::new(&item.source.display_name()),
                            SearchField::literal(&item.source.key()),
                        ];
                        if let Some(title) = &item.custom_title {
                            fields.push(SearchField::new(title));
                        }
                        query.score(&fields).is_some()
                    })
                    .map(|item| Hit {
                        playlist: id,
                        item: item.persistent_id,
                        title: item.display_title(),
                        source: item.source.clone(),
                        custom: item.custom_title.clone(),
                        choice: item.thumbnail_selection,
                        collection: None,
                    })
                    .collect()
            } else {
                let Some(snapshot) = library.playlist_browse_snapshot(id) else { continue };
                let left_out = !show && library.search_reach_from(id).0 == SearchReach::LeftOut;
                snapshot
                    .ids
                    .iter()
                    .zip(&snapshot.sources)
                    .enumerate()
                    .filter_map(|(index, (&item, source))| {
                        let custom = snapshot.custom_titles.get(&index);
                        let name = source.display_name();
                        let mut fields = vec![SearchField::new(&name), SearchField::literal(&source.key())];
                        if let Some(title) = custom {
                            fields.push(SearchField::new(title));
                        }
                        query.score(&fields)?;
                        if left_out {
                            playlists_left += 1;
                            return None;
                        }
                        if camera(source, custom) {
                            cameras_left += 1;
                            return None;
                        }
                        Some(Hit {
                            playlist: id,
                            item,
                            title: custom.cloned().unwrap_or(name),
                            source: source.clone(),
                            custom: custom.cloned(),
                            choice: snapshot.thumbnail_selections.get(&index).copied(),
                            collection: None,
                        })
                    })
                    .collect()
            };
            if found.is_empty() {
                continue;
            }
            let name = library.playlist_browse_name(id).unwrap_or_default().to_owned();
            rows.push(Row::Playlist(name, found.len()));
            for hit in found {
                rows.push(Row::Hit(hits.len()));
                hits.push(hit);
            }
        }
        // Then the other collections', named "Collection › Playlist".
        for collection in others.iter().flat_map(|o| o.iter()) {
            // Each playlist's reach: its own, else its nearest parent's.
            let reach = |playlist: &ReadPlaylist| {
                let mut at = Some(playlist);
                for _ in 0..64 {
                    let Some(p) = at else { break };
                    if let Some(reach) = p.search {
                        return reach;
                    }
                    at = p.parent.and_then(|up| collection.playlists.iter().find(|q| q.id == up));
                }
                SearchReach::Everywhere
            };
            for playlist in &collection.playlists {
                if hits.len() >= MOST {
                    more = true;
                    break;
                }
                let left_out = !show && reach(playlist) != SearchReach::Everywhere;
                let found: Vec<Hit> = playlist
                    .entries
                    .iter()
                    .filter_map(|entry| {
                        let name = entry.source.display_name();
                        let mut fields = vec![SearchField::new(&name), SearchField::literal(&entry.source.key())];
                        if let Some(title) = &entry.custom_title {
                            fields.push(SearchField::new(title));
                        }
                        query.score(&fields)?;
                        if left_out {
                            playlists_left += 1;
                            return None;
                        }
                        if camera(&entry.source, entry.custom_title.as_ref()) {
                            cameras_left += 1;
                            return None;
                        }
                        Some(Hit {
                            playlist: playlist.id,
                            item: entry.id,
                            title: entry.custom_title.clone().unwrap_or(name),
                            source: entry.source.clone(),
                            custom: entry.custom_title.clone(),
                            choice: entry.thumbnail_selection,
                            collection: Some(collection.id),
                        })
                    })
                    .collect();
                if found.is_empty() {
                    continue;
                }
                rows.push(Row::Playlist(format!("{} › {}", collection.name, playlist.name), found.len()));
                for hit in found {
                    rows.push(Row::Hit(hits.len()));
                    hits.push(hit);
                }
            }
        }
        let chosen = self.all_search.hits.get(self.all_search.selected).map(|h| (h.playlist, h.item));
        let selected = chosen.and_then(|c| hits.iter().position(|h| (h.playlist, h.item) == c)).unwrap_or(0);
        let old = std::mem::take(&mut self.all_search);
        self.all_search = AllSearch {
            key: Some(key),
            hits,
            rows,
            selected,
            scroll: old.scroll,
            more,
            full: old.full,
            order: old.order,
            reading: old.reading,
            others: old.others,
            reading_others: old.reading_others,
            left_out: (cameras_left, playlists_left),
            show_left_out: show,
        };
    }

    fn all_search_row_height(&self) -> f32 {
        if self.settings.playlist_filter_compact { ROW_HEIGHT } else { FULL_ROW_HEIGHT }
    }

    /// Compact rows (titles alone) or full ones (thumbnail, duration, scrubbing).
    pub(super) fn toggle_all_search_compact(&mut self, cx: &mut Context<Self>) {
        self.settings.playlist_filter_compact = !self.settings.playlist_filter_compact;
        self.settings.save();
        cx.notify();
    }

    /// Reads the full rows of these hits not read yet (probe cache and
    /// cached thumbnails only, never the media), a few at a time.
    fn read_full_rows(&mut self, hits: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.all_search.reading {
            return;
        }
        let wanted: Vec<((PlaylistId, PlaylistItemId), RowKey, Option<String>)> = hits
            .into_iter()
            .filter_map(|i| self.all_search.hits.get(i))
            .filter(|h| self.all_search.full.get(&(h.playlist, h.item)).is_none_or(|f| f.source != h.source))
            .take(BATCH)
            .map(|h| {
                (
                    (h.playlist, h.item),
                    RowKey { id: h.item, source: h.source.clone(), choice: h.choice },
                    h.custom.clone(),
                )
            })
            .collect();
        if wanted.is_empty() {
            return;
        }
        self.all_search.reading = true;
        let settings = self.settings.clone();
        let color = self.theme.accent;
        let task = cx.background_executor().spawn(async move {
            let config = settings.engine_config();
            wanted
                .into_iter()
                .map(|(at, row, custom)| {
                    let metadata = probe::cached_playlist(&row.source, &config);
                    let thumbnail =
                        super::collection_browse::media_cached_thumbnail(&row, metadata.as_ref(), &settings, color);
                    let item = row.item(custom, metadata.as_ref());
                    (at, row.source, item, thumbnail)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let read = task.await;
            let _ = this.update(cx, |v, cx| {
                let search = &mut v.all_search;
                search.reading = false;
                for (at, source, item, thumbnail) in read {
                    if let Some(old) =
                        search.full.insert(at, Full { source, item, preview: thumbnail.map(Preview::from_bgra) })
                    {
                        if let Some(p) = old.preview {
                            v.retired.push_back((p.image.id, super::player::RETIRE_AFTER));
                        }
                    } else {
                        search.order.push_back(at);
                    }
                }
                while search.order.len() > KEPT {
                    if let Some(at) = search.order.pop_front()
                        && let Some(Full { preview: Some(p), .. }) = search.full.remove(&at)
                    {
                        v.retired.push_back((p.image.id, super::player::RETIRE_AFTER));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A full row: thumbnail (scrubbed under the pointer), title and the
    /// line under it, duration.
    fn full_result_row(&mut self, r: usize, i: usize, selected: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let Some(hit) = self.all_search.hits.get(i).cloned() else { return div().into_any_element() };
        let full = self.all_search.full.get(&(hit.playlist, hit.item)).filter(|f| f.source == hit.source);
        let item = full.map(|f| f.item.clone());
        let labels = self.settings.playlist_inline_labels;
        let (title, secondary) = match &item {
            Some(item) => item.labels(labels),
            None => (hit.title.clone(), None),
        };
        let hover_id = HOVER_BASE | i as u64;
        let duration = item.as_ref().and_then(|it| it.duration).unwrap_or(0.);
        let key = item.as_ref().and_then(|it| super::playlist_thumbnails::Key::new(it, &self.settings));
        let hover = self.playlist_previews.hover.as_ref().filter(|h| h.id == hover_id).map(|h| h.fraction);
        // Under the pointer: the moment it points at, from the cached samples.
        let scrubbed = hover.zip(key.as_ref()).and_then(|(fraction, key)| {
            let time = duration * f64::from(fraction);
            self.thumbnails
                .scrub_playlist(&key.path, key.spec(), time)
                .or_else(|| self.playlist_previews.scrub(key, time).cloned())
        });
        let image = scrubbed.or_else(|| full.and_then(|f| f.preview.clone()));
        let time = match hover {
            Some(fraction) if duration > 0. => format_time(duration * f64::from(fraction)),
            _ => item.as_ref().and_then(|it| it.duration).map(format_time).unwrap_or_default(),
        };
        let audio = item.as_ref().is_some_and(|it| it.video_stream.is_none() && it.audio_stream.is_some());
        let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let measured = bounds.clone();
        let thumb = div()
            .id(("all-search-thumb", r))
            .relative()
            .w(px(72.))
            .h(px(44.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(3.))
            .bg(t.surface_alt)
            .child(match image {
                Some(image) => image.element(72., 44.),
                None => {
                    icon(if audio { Icon::Audio } else { Icon::Video }, px(18.), t.text_disabled).into_any_element()
                }
            })
            .child(canvas(move |b, _, _| measured.set(b), |_, _, _, _| {}).absolute().size_full())
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                let b = bounds.get();
                let Some(key) = key.clone().filter(|_| duration > 0. && b.contains(&ev.position)) else { return };
                let fraction =
                    ((f32::from(ev.position.x - b.origin.x)) / f32::from(b.size.width).max(1.)).clamp(0., 1.);
                this.playlist_previews.hover =
                    Some(super::playlist_thumbnails::Hover { id: hover_id, key, duration, fraction, bounds: b });
                this.refresh_playlist_hover(cx);
                cx.notify();
            }))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if !*hovered && this.playlist_previews.hover.as_ref().is_some_and(|h| h.id == hover_id) {
                    this.playlist_previews.hover = None;
                    this.refresh_playlist_hover(cx);
                    cx.notify();
                }
            }));
        let play = self.result_play(r, i, selected, cx);
        div()
            .id(("all-search-row", r))
            .group(SharedString::from(format!("all-search-{r}")))
            .h(px(FULL_ROW_HEIGHT))
            .w_full()
            .pl_1()
            .pr_2()
            .flex()
            .items_center()
            .gap_2()
            .rounded(px(5.))
            .when(selected, |d| d.bg(t.accent_soft))
            .hover(|s| s.bg(t.hover))
            .child(play)
            .child(thumb)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .text_size(px(13.))
                    .child(div().truncate().child(SharedString::from(title)))
                    .when_some(secondary, |d, text| {
                        d.child(div().truncate().text_size(px(11.)).text_color(t.text_dim).child(text))
                    }),
            )
            .child(div().flex_none().text_size(px(11.)).text_color(t.text_dim).child(time))
            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                this.all_search.selected = i;
                if ev.click_count() >= 2 {
                    this.go_to_all_search_hit(window, cx);
                }
                cx.notify();
            }))
            .into_any_element()
    }

    /// Up/Down/PgUp/PgDn/Home/End through the results.
    pub(super) fn all_search_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let count = self.all_search.hits.len();
        if count == 0 {
            return false;
        }
        let page = (f32::from(self.all_search.scroll.0.borrow().base_handle.bounds().size.height)
            / self.all_search_row_height())
        .floor()
        .max(1.) as usize;
        let at = self.all_search.selected.min(count - 1);
        let to = match key {
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(count - 1),
            "pageup" => at.saturating_sub(page),
            "pagedown" => (at + page).min(count - 1),
            _ => return false,
        };
        self.all_search.selected = to;
        if let Some(row) = self.all_search.rows.iter().position(|r| matches!(r, Row::Hit(i) if *i == to)) {
            // A playlist's first item brings its name into view too.
            let shown =
                if row > 0 && matches!(self.all_search.rows[row - 1], Row::Playlist(..)) { row - 1 } else { row };
            self.all_search.scroll.scroll_to_item(shown, gpui::ScrollStrategy::Center);
        }
        cx.notify();
        true
    }

    /// The Play button at a result's left (as a playlist row's): shown
    /// while the row is under the pointer or chosen, a click plays it.
    fn result_play(&self, r: usize, i: usize, selected: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let group = SharedString::from(format!("all-search-{r}"));
        div()
            .size(px(22.))
            .flex_none()
            .when(!selected, |d| d.invisible().group_hover(group, |s| s.visible()))
            .child(
                self.icon_button(
                    ("all-search-play", r),
                    Icon::Play,
                    "Play",
                    t,
                    move |this, ev, window, cx| {
                        if ev.is_right_click() {
                            return;
                        }
                        cx.stop_propagation();
                        this.all_search.selected = i;
                        this.open_all_search_hit(window, cx);
                    },
                    cx,
                )
                .size(px(22.))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation()),
            )
            .into_any_element()
    }

    /// Plays the chosen result, making its playlist the playing one.
    pub(super) fn open_all_search_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.enter_all_search_hit(window, cx) {
            self.playlist_selection.single(self.playlist.items[i].id);
            self.play_index(i, window, cx);
        }
        cx.notify();
    }

    /// Goes to the chosen result in its playlist (double click, Enter):
    /// the playlist opened, the search closed, the item chosen and in
    /// view; nothing starts playing.
    pub(super) fn go_to_all_search_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.enter_all_search_hit(window, cx) else { return };
        let id = self.playlist.items[i].id;
        self.playlist_filter_open = false;
        self.playlist_selection.single(id);
        window.focus(&self.playlist_focus);
        if let Some(place) = self.visible_playlist_indices(cx).iter().position(|&v| v == i) {
            let row = self.playlist_list_row(place, cx);
            self.pl_scroll.scroll_to_item(row, gpui::ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// Enter in the playlist's own filter: the item chosen (or the first
    /// found) in the whole playlist, the filter closed.
    pub(super) fn go_to_filtered_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.visible_playlist_indices(cx);
        let chosen = visible
            .iter()
            .copied()
            .find(|&i| self.playlist_selection.contains(self.playlist.items[i].id))
            .or(visible.first().copied());
        let Some(i) = chosen else { return };
        let id = self.playlist.items[i].id;
        self.playlist_filter_open = false;
        if !self.playlist_selection.contains(id) {
            self.playlist_selection.single(id);
        }
        window.focus(&self.playlist_focus);
        if let Some(place) = self.visible_playlist_indices(cx).iter().position(|&v| v == i) {
            let row = self.playlist_list_row(place, cx);
            self.pl_scroll.scroll_to_item(row, gpui::ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// Opens the chosen result's collection and playlist: the item's index
    /// there (none: a question about unsaved playlists came first, or the
    /// item is gone).
    fn enter_all_search_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        let hit = self.all_search.hits.get(self.all_search.selected).cloned()?;
        if let Some(collection) = hit.collection {
            // Another collection: opened first (it may ask about unsaved
            // playlists, and then nothing more happens).
            self.switch_collection_workspace(collection, window, cx);
            if self.playlist_library.collection_id() != Some(collection) {
                return None;
            }
        }
        if self.playlist_library.active_playlist_id() != Some(hit.playlist) {
            let index = self.playlist_library.playlist_index(hit.playlist)?;
            self.switch_playlist_workspace(index, window, cx);
            self.collection_panel.selected = Some(hit.playlist);
        }
        self.playlist.items.iter().position(|item| item.persistent_id == hit.item)
    }

    /// The results in place of the playlist's items.
    /// What the search found but leaves out, and a way to see it this time
    /// (or to leave it out again).
    fn left_out_note(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let t = self.theme;
        let (cameras, playlists) = self.all_search.left_out;
        let showing = self.all_search.show_left_out;
        if !showing && cameras + playlists == 0 {
            return None;
        }
        let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let text = if showing {
            "Showing camera files and left-out playlists".to_owned()
        } else {
            let mut parts = Vec::new();
            if cameras > 0 {
                parts.push(count(cameras, "camera file", "camera files"));
            }
            if playlists > 0 {
                parts.push(count(playlists, "item in left-out playlists", "items in left-out playlists"));
            }
            format!("Not shown: {}", parts.join(" · "))
        };
        Some(
            div()
                .id("all-search-left-out")
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(t.border)
                .text_size(px(11.))
                .text_color(t.text_dim)
                .child(div().flex_1().min_w_0().child(text))
                .child(
                    div()
                        .flex_none()
                        .text_color(t.accent)
                        .cursor_pointer()
                        .hover(|s| s.text_color(t.text))
                        .child(if showing { "Leave out" } else { "Show" }),
                )
                .tooltip(super::widgets::tooltip(
                    "Camera files: names a camera or recorder numbered (C0001, DSC01234), \
                     left out by Preferences › Playlist. Playlists: each playlist's “In wider search”.",
                    t,
                ))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.all_search.show_left_out = !this.all_search.show_left_out;
                    this.all_search.key = None;
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    pub(super) fn render_all_search(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.refresh_all_search(cx);
        let t = self.theme;
        let rows = self.all_search.rows.clone();
        let count = rows.len();
        let selected = self.all_search.selected;
        let empty = self.all_search.hits.is_empty();
        let more = self.all_search.more;
        let compact = self.settings.playlist_filter_compact;
        let row_height = self.all_search_row_height();
        let list = gpui::uniform_list(
            "all-search-results",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                if !compact {
                    let hits = range
                        .clone()
                        .filter_map(|r| match this.all_search.rows.get(r) {
                            Some(Row::Hit(i)) => Some(*i),
                            _ => None,
                        })
                        .collect();
                    this.read_full_rows(hits, window, cx);
                }
                range
                    .filter_map(|r| {
                        let row = this.all_search.rows.get(r)?.clone();
                        Some(match row {
                            Row::Hit(i) if !compact => this.full_result_row(r, i, i == selected, cx),
                            Row::Playlist(name, n) => div()
                                .id(("all-search-row", r))
                                .h(px(row_height))
                                .w_full()
                                .px_2()
                                .flex()
                                .items_end()
                                .pb_1()
                                .gap_1()
                                .text_size(px(11.))
                                .text_color(t.accent)
                                .child(div().min_w_0().truncate().child(name))
                                .child(div().text_color(t.text_dim).child(format!("· {n}")))
                                .into_any_element(),
                            Row::Hit(i) => {
                                let title = this.all_search.hits.get(i).map(|h| h.title.clone()).unwrap_or_default();
                                let play = this.result_play(r, i, i == selected, cx);
                                div()
                                    .id(("all-search-row", r))
                                    .group(SharedString::from(format!("all-search-{r}")))
                                    .h(px(ROW_HEIGHT))
                                    .w_full()
                                    .pl_1()
                                    .pr_3()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(play)
                                    .rounded(px(4.))
                                    .text_size(px(13.))
                                    .when(i == selected, |d| d.bg(t.accent_soft))
                                    .hover(|s| s.bg(t.hover))
                                    .child(div().min_w_0().truncate().child(SharedString::from(title)))
                                    .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                                        this.all_search.selected = i;
                                        if ev.click_count() >= 2 {
                                            this.go_to_all_search_hit(window, cx);
                                        }
                                        cx.notify();
                                    }))
                                    .into_any_element()
                            }
                        })
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.all_search.scroll.clone())
        .flex_1()
        .min_h_0();
        let bar = self.all_search.scroll.0.borrow().base_handle.clone();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .relative()
            .when(empty, |d| {
                d.child(div().p_3().text_size(px(12.)).text_color(t.text_dim).child("Nothing found in any playlist"))
            })
            .when_some(self.left_out_note(cx), |d, note| d.child(note))
            .when(!empty, |d| {
                d.child(list).child(super::widgets::scrollbar("all-search-scroll", &bar, t)).when(more, |d| {
                    d.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_size(px(11.))
                            .text_color(t.text_dim)
                            .child(format!("The first {MOST} items found; type more to narrow it down")),
                    )
                })
            })
            .into_any_element()
    }
}
