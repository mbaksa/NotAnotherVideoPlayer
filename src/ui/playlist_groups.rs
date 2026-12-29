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

use super::player::PlayerView;
use crate::engine::MediaSource;
use crate::icons::Icon;
use crate::playlist::PlaylistItem;
use crate::settings::PlaylistGroup;
use gpui::{AnyElement, ClickEvent, Context, SharedString, div, prelude::*, px, relative};
use std::collections::HashMap;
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
        let mut groups: Vec<(GroupOf, Vec<usize>)> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        for i in base {
            let group = self.group_of(&self.playlist.items[i], mode);
            match at.get(&group.key) {
                Some(&g) => groups[g].1.push(i),
                None => {
                    at.insert(group.key.clone(), groups.len());
                    groups.push((group, vec![i]));
                }
            }
        }
        groups.sort_by(|a, b| a.0.order.cmp(&b.0.order).then_with(|| a.0.label.cmp(&b.0.label)));
        let mut shown = Vec::new();
        let mut rows = Vec::new();
        for (group, items) in groups {
            let key = fold_key(mode, &group.key);
            let folded = self.settings.playlist_groups_folded.contains(&key);
            let duration =
                items.iter().filter_map(|&i| self.playlist.items[i].duration).filter(|d| d.is_finite()).sum();
            rows.push(PlRow::Header(GroupHeader {
                key,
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
                            .flex_none()
                            .max_w(relative(0.7))
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(header.label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(t.text_dim)
                            .children(header.detail.clone()),
                    )
                    .child(div().flex_none().text_size(px(11.)).text_color(t.text_dim).child(summary)),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                if !ev.is_right_click() {
                    this.toggle_playlist_group_fold(&key, cx);
                }
            }))
            .into_any_element()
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
