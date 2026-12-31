//! "All playlists" in the playlist's filter: the items of every playlist of
//! the collection that match, grouped by playlist. Linked folders are
//! searched as they were last read (their items are kept with the
//! playlist), without reading the folders again.

use super::player::PlayerView;
use crate::fuzzy::{SearchField, SearchQuery};
use crate::playlist::collections::{PlaylistId, PlaylistItemId};
use gpui::{
    App, Context, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder, px,
};

/// Rows of the results list.
const ROW_HEIGHT: f32 = 26.;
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
}

#[derive(Default)]
pub(super) struct AllSearch {
    /// What the results were made for: the query and the collection's
    /// size (items added or removed anywhere make them again).
    key: Option<(String, usize, usize)>,
    pub hits: Vec<Hit>,
    pub rows: Vec<Row>,
    /// The hit chosen (index into `hits`).
    pub selected: usize,
    pub scroll: UniformListScrollHandle,
    /// More matched than are listed.
    pub more: bool,
}

impl PlayerView {
    /// Whether the playlist's filter lists every playlist's items now.
    pub(super) fn searching_all(&self, cx: &App) -> bool {
        self.playlist_filter_open
            && self.settings.playlist_filter_all
            && !self.playlist_filter_text(cx).trim().is_empty()
    }

    pub(super) fn playlist_filter_text(&self, cx: &App) -> String {
        self.inputs.get("playlist_filter").map(|input| input.read(cx).text()).unwrap_or_default()
    }

    /// F3 with the filter open: every playlist, or the playing one only.
    pub(super) fn toggle_filter_all(&mut self, cx: &mut Context<Self>) {
        self.settings.playlist_filter_all = !self.settings.playlist_filter_all;
        self.settings.save();
        self.all_search.key = None;
        cx.notify();
    }

    /// Makes the results again when the query or the collection changed.
    fn refresh_all_search(&mut self, cx: &App) {
        let query_text = self.playlist_filter_text(cx);
        let library = &self.playlist_library;
        let ids: Vec<PlaylistId> = library.playlist_summary_headers(false).iter().map(|h| h.id).collect();
        let total: usize =
            ids.iter().map(|&id| library.playlist_browse_snapshot(id).map_or(0, |s| s.sources.len())).sum();
        let key = (query_text.clone(), ids.len(), total + self.playlist.items.len());
        if self.all_search.key.as_ref() == Some(&key) {
            return;
        }
        let query = SearchQuery::new(&query_text);
        let active = library.active_playlist_id();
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
                    .map(|item| Hit { playlist: id, item: item.persistent_id, title: item.display_title() })
                    .collect()
            } else {
                let Some(snapshot) = library.playlist_browse_snapshot(id) else { continue };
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
                        Some(Hit { playlist: id, item, title: custom.cloned().unwrap_or(name) })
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
        let chosen = self.all_search.hits.get(self.all_search.selected).map(|h| (h.playlist, h.item));
        let selected = chosen.and_then(|c| hits.iter().position(|h| (h.playlist, h.item) == c)).unwrap_or(0);
        self.all_search = AllSearch {
            key: Some(key),
            hits,
            rows,
            selected,
            scroll: std::mem::take(&mut self.all_search.scroll),
            more,
        };
    }

    /// Up/Down/PgUp/PgDn/Home/End through the results.
    pub(super) fn all_search_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let count = self.all_search.hits.len();
        if count == 0 {
            return false;
        }
        let page = (f32::from(self.all_search.scroll.0.borrow().base_handle.bounds().size.height) / ROW_HEIGHT)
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

    /// Plays the chosen result, making its playlist the playing one.
    pub(super) fn open_all_search_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.all_search.hits.get(self.all_search.selected).cloned() else { return };
        if self.playlist_library.active_playlist_id() != Some(hit.playlist) {
            let Some(index) = self.playlist_library.playlist_index(hit.playlist) else { return };
            self.switch_playlist_workspace(index, window, cx);
            self.collection_panel.selected = Some(hit.playlist);
        }
        if let Some(i) = self.playlist.items.iter().position(|item| item.persistent_id == hit.item) {
            self.playlist_selection.single(self.playlist.items[i].id);
            self.play_index(i, window, cx);
        }
        cx.notify();
    }

    /// The results in place of the playlist's items.
    pub(super) fn render_all_search(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.refresh_all_search(cx);
        let t = self.theme;
        let rows = self.all_search.rows.clone();
        let count = rows.len();
        let selected = self.all_search.selected;
        let empty = self.all_search.hits.is_empty();
        let more = self.all_search.more;
        let list = gpui::uniform_list(
            "all-search-results",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|r| {
                        let row = this.all_search.rows.get(r)?.clone();
                        Some(match row {
                            Row::Playlist(name, n) => div()
                                .id(("all-search-row", r))
                                .h(px(ROW_HEIGHT))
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
                                div()
                                    .id(("all-search-row", r))
                                    .h(px(ROW_HEIGHT))
                                    .w_full()
                                    .px_3()
                                    .flex()
                                    .items_center()
                                    .rounded(px(4.))
                                    .text_size(px(13.))
                                    .when(i == selected, |d| d.bg(t.accent_soft))
                                    .hover(|s| s.bg(t.hover))
                                    .child(div().min_w_0().truncate().child(SharedString::from(title)))
                                    .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                                        this.all_search.selected = i;
                                        if ev.click_count() >= 2 {
                                            this.open_all_search_hit(window, cx);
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
