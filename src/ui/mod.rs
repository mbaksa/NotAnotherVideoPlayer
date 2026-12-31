//! The GPUI user interface.

use crate::app_name::APP_DISPLAY_NAME;
use std::fmt::Display;

pub mod actions;
mod activity;
mod applause_track;
mod background_priority;
mod background_tasks;
pub mod bar;
mod barcode;
mod bitrate_generation;
mod bitrate_panel;
mod bitrate_timeline;
mod cache_badges;
mod collection_browse;
mod collection_panel;
mod cover_art;
pub mod dialogs;
mod display_idle;
mod exporting;
pub(crate) mod glass;
mod image_sequences;
mod joining;
pub mod keymap;
mod live_playlists;
mod marking;
pub mod media_keys;
pub mod menu;
pub mod menus;
mod music;
mod naming;
pub mod picture;
pub mod player;
mod playlist_bitrate;
mod playlist_groups;
mod playlist_settings;
mod playlist_thumbnails;
mod playlist_window;
mod program;
mod renaming;
pub mod render;
mod search_all;
mod search_collections;
mod search_combo;
mod sequence_view;
pub mod shell;
mod shuttle;
mod side_card;
mod subclipping;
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

fn about_title() -> String {
    format!("About {APP_DISPLAY_NAME}")
}

fn media_window_title(title: impl Display) -> String {
    format!("{title} - {APP_DISPLAY_NAME}")
}
