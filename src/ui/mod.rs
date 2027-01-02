//! The GPUI user interface.

use crate::app_name::APP_DISPLAY_NAME;
use std::fmt::Display;

pub mod actions;
mod activity;
mod applause_track;
mod backdrops;
mod background_priority;
mod background_tasks;
pub mod bar;
mod bar_zoom;
mod barcode;
mod bitrate_generation;
mod bitrate_panel;
mod bitrate_timeline;
mod cache_badges;
mod collection_browse;
mod collection_panel;
mod controls_window;
mod cover_art;
pub mod dialogs;
mod display_idle;
mod export_video;
mod exporting;
mod generate_table;
pub(crate) mod glass;
mod hover_waves;
mod image_sequences;
mod interpret_panel;
pub mod scopes;
pub use scopes::ScopeKind;
mod camera_folders;
mod joining;
pub mod keymap;
mod levels;
mod live_info;
mod live_playlists;
mod looks_window;
mod lossless_cut;
mod loudness_periods;
mod marking;
pub mod media_keys;
pub mod menu;
pub mod menus;
mod music;
mod naming;
mod normalization;
pub mod picture;
mod picture_adjust;
mod picture_luts;
mod picture_zoom;
pub mod player;
mod playlist_bitrate;
mod playlist_groups;
mod playlist_settings;
mod playlist_thumbnails;
mod playlist_window;
mod program;
mod renaming;
pub mod render;
mod schedule;
mod scopes_window;
mod search_all;
mod search_collections;
mod search_combo;
mod sequence_view;
pub mod shell;
mod shuttle;
mod side_card;
mod strip_heights;
mod subclipping;
mod surveillance_frame;
pub mod text_input;
pub mod theme;
mod thumbnails;
pub mod time_readout;
mod timeline_settings;
mod track_channels;
mod trash_previews;
pub mod tray;
mod vu_meter;
mod waveform;
mod web_remote;
pub mod widgets;
mod window_places;

fn about_title() -> String {
    format!("About {APP_DISPLAY_NAME}")
}

/// What plays, named as the playlist names it: the user's title, else
/// "Artist – Title" from its tags, else its title, else its name.
fn playing_title(custom: Option<String>, media: &crate::engine::MediaInfo) -> String {
    let tag = |v: &Option<String>| v.clone().filter(|v| !v.trim().is_empty());
    custom.unwrap_or_else(|| match (tag(&media.title), tag(&media.artist)) {
        (Some(title), Some(artist)) => format!("{artist} – {title}"),
        (Some(title), None) => title,
        _ => media.source_name.clone(),
    })
}

fn media_window_title(title: impl Display) -> String {
    format!("{title} - {APP_DISPLAY_NAME}")
}
