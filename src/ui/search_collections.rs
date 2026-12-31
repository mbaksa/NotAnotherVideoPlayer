//! The playlists' filter (collection panel) in every collection: the
//! playlists whose names match, grouped by collection, this one first.
//! Other collections are read from disk only (`Library::read_collections`,
//! shared with the items' search); choosing one opens its collection.

use super::player::PlayerView;
use crate::fuzzy::{SearchField, SearchQuery};
use crate::playlist::collections::{CollectionId, PlaylistId};
use gpui::{
    App, Context, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder, px,
};

const ROW_HEIGHT: f32 = 28.;

#[derive(Clone)]
pub(super) enum Row {
    /// A collection's name and how many of its playlists match.
    Collection(String, usize),
    /// A playlist: index into `hits`.
    Hit(usize),
}

#[derive(Clone)]
pub(super) struct Hit {
    /// `None`: the collection open.
    pub collection: Option<CollectionId>,
    pub playlist: PlaylistId,
    pub name: String,
    pub items: usize,
}

#[derive(Default)]
pub(super) struct CollectionsSearch {
    key: Option<(String, usize, usize)>,
    pub hits: Vec<Hit>,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub scroll: UniformListScrollHandle,
}

impl PlayerView {
    /// The playlists' filter looks in every collection now.
    pub(super) fn searching_all_collections(&self, cx: &App) -> bool {
        self.collection_panel.filter_open
            && self.settings.collection_filter_all
            && self.inputs.get("collection_filter").is_some_and(|i| !i.read(cx).text().trim().is_empty())
    }

    /// Shift+F3 with the filter open: this collection or all of them.
    pub(super) fn set_collection_filter_all(&mut self, all: bool, cx: &mut Context<Self>) {
        self.settings.collection_filter_all = all;
        self.settings.save();
        self.collections_search.key = None;
        cx.notify();
    }

    fn refresh_collections_search(&mut self, cx: &mut Context<Self>) {
        let text = self.inputs.get("collection_filter").map(|i| i.read(cx).text()).unwrap_or_default();
        let others = self.other_collections(cx);
        let stamp = others.as_ref().map_or(0, |o| std::sync::Arc::as_ptr(o) as usize);
        let key = (text.clone(), self.collection_panel.headers.len(), stamp);
        if self.collections_search.key.as_ref() == Some(&key) {
            return;
        }
        let query = SearchQuery::new(&text);
        let mut rows = Vec::new();
        let mut hits = Vec::new();
        let add = |name: String, found: Vec<Hit>, rows: &mut Vec<Row>, hits: &mut Vec<Hit>| {
            if found.is_empty() {
                return;
            }
            rows.push(Row::Collection(name, found.len()));
            for hit in found {
                rows.push(Row::Hit(hits.len()));
                hits.push(hit);
            }
        };
        let here: Vec<Hit> = super::collection_panel::visible_indices(&self.collection_panel.headers, &text)
            .into_iter()
            .map(|i| &self.collection_panel.headers[i])
            .map(|h| Hit { collection: None, playlist: h.id, name: h.name.clone(), items: h.item_count })
            .collect();
        add(self.playlist_library.collection_label().to_owned(), here, &mut rows, &mut hits);
        for collection in others.iter().flat_map(|o| o.iter()) {
            let found = collection
                .playlists
                .iter()
                .filter(|p| query.score(&[SearchField::new(&p.name)]).is_some())
                .map(|p| Hit {
                    collection: Some(collection.id),
                    playlist: p.id,
                    name: p.name.clone(),
                    items: p.entries.len(),
                })
                .collect();
            add(collection.name.clone(), found, &mut rows, &mut hits);
        }
        let chosen = self.collections_search.hits.get(self.collections_search.selected).map(|h| h.playlist);
        let selected = chosen.and_then(|c| hits.iter().position(|h| h.playlist == c)).unwrap_or(0);
        let scroll = std::mem::take(&mut self.collections_search.scroll);
        self.collections_search = CollectionsSearch { key: Some(key), hits, rows, selected, scroll };
    }

    /// Up/Down/PgUp/PgDn through the playlists found.
    pub(super) fn collections_search_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let count = self.collections_search.hits.len();
        if count == 0 {
            return false;
        }
        let page = (f32::from(self.collections_search.scroll.0.borrow().base_handle.bounds().size.height) / ROW_HEIGHT)
            .floor()
            .max(1.) as usize;
        let at = self.collections_search.selected.min(count - 1);
        let to = match key {
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(count - 1),
            "pageup" => at.saturating_sub(page),
            "pagedown" => (at + page).min(count - 1),
            _ => return false,
        };
        self.collections_search.selected = to;
        if let Some(row) = self.collections_search.rows.iter().position(|r| matches!(r, Row::Hit(i) if *i == to)) {
            let shown = if row > 0 && matches!(self.collections_search.rows[row - 1], Row::Collection(..)) {
                row - 1
            } else {
                row
            };
            self.collections_search.scroll.scroll_to_item(shown, gpui::ScrollStrategy::Center);
        }
        cx.notify();
        true
    }

    /// Activates the chosen playlist, opening its collection first.
    pub(super) fn open_collections_search_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.collections_search.hits.get(self.collections_search.selected).cloned() else { return };
        if let Some(collection) = hit.collection {
            self.switch_collection_workspace(collection, window, cx);
            if self.playlist_library.collection_id() != Some(collection) {
                return;
            }
        }
        self.activate_collection_playlist(hit.playlist, window, cx);
    }

    /// The playlists found, in place of the collection's tree.
    pub(super) fn render_collections_search(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.refresh_collections_search(cx);
        let t = self.theme;
        let count = self.collections_search.rows.len();
        let selected = self.collections_search.selected;
        let empty = self.collections_search.hits.is_empty();
        let list = gpui::uniform_list(
            "collections-search-results",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|r| {
                        let row = this.collections_search.rows.get(r)?.clone();
                        Some(match row {
                            Row::Collection(name, n) => div()
                                .id(("collections-search-row", r))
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
                                let hit = this.collections_search.hits.get(i).cloned()?;
                                div()
                                    .id(("collections-search-row", r))
                                    .h(px(ROW_HEIGHT))
                                    .w_full()
                                    .px_3()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .rounded(px(4.))
                                    .text_size(px(13.))
                                    .when(i == selected, |d| d.bg(t.accent_soft))
                                    .hover(|s| s.bg(t.hover))
                                    .child(div().flex_1().min_w_0().truncate().child(SharedString::from(hit.name)))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(11.))
                                            .text_color(t.text_dim)
                                            .child(format!("{}", hit.items)),
                                    )
                                    .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                                        this.collections_search.selected = i;
                                        if ev.click_count() >= 2 {
                                            this.open_collections_search_hit(window, cx);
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
        .track_scroll(self.collections_search.scroll.clone())
        .flex_1()
        .min_h_0();
        let bar = self.collections_search.scroll.0.borrow().base_handle.clone();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .relative()
            .when(empty, |d| {
                d.child(
                    div().p_3().text_size(px(12.)).text_color(t.text_dim).child("No playlist found in any collection"),
                )
            })
            .when(!empty, |d| d.child(list).child(super::widgets::scrollbar("collections-search-scroll", &bar, t)))
            .into_any_element()
    }

    /// Beside the playlists' filter: where it looks (one switch, joined by
    /// a line beneath).
    pub(super) fn collection_filter_scope_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let all = self.settings.collection_filter_all;
        let hint = |tip: &str| super::keymap::hint(tip, &super::actions::CollectionFilter);
        self.scope_group(vec![
            self.sequence_icon_chip(
                "coll-filter-this",
                crate::icons::Icon::ScopeCollection,
                !all,
                &hint("This collection: search its playlists"),
                cx,
                |v, cx| v.set_collection_filter_all(false, cx),
            ),
            self.sequence_icon_chip(
                "coll-filter-all",
                crate::icons::Icon::ScopeCollections,
                all,
                &hint("All collections: search the playlists of every collection"),
                cx,
                |v, cx| v.set_collection_filter_all(true, cx),
            ),
        ])
        .into_any_element()
    }

    /// Switches that are one choice, joined by a line beneath (as a
    /// sequence's locations).
    pub(super) fn scope_group(&self, chips: Vec<gpui::AnyElement>) -> gpui::Div {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .pb(px(1.))
            .border_b_2()
            .border_color(self.theme.accent_soft)
            .children(chips)
    }
}
