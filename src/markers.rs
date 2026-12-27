//! Markers the user sets on media NAVP may not write to: plain files, and
//! sequences someone else made. Kept in `markers.json` in the config folder,
//! by the media's path. A sequence NAVP made keeps its markers in its own
//! file instead (`crate::sequence::write_markers`).

use crate::sequence::Marker;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    media: BTreeMap<PathBuf, Vec<Marker>>,
}

fn path() -> PathBuf {
    crate::settings::config_dir().join("markers.json")
}

impl Store {
    pub fn load() -> Self {
        crate::settings::read_json(&path()).unwrap_or_default()
    }

    pub fn get(&self, media: &Path) -> &[Marker] {
        self.media.get(media).map_or(&[], Vec::as_slice)
    }

    /// Replaces `media`'s markers and saves.
    pub fn set(&mut self, media: &Path, markers: Vec<Marker>) {
        if markers.is_empty() {
            self.media.remove(media);
        } else {
            self.media.insert(media.to_path_buf(), markers);
        }
        if let Err(e) = crate::settings::write_json(&path(), self) {
            log::warn!("could not save markers: {e}");
        }
    }
}

/// Resolve's marker colours, in its order: what a marker's colour cycles through.
pub const COLORS: &[&str] = &[
    "Blue", "Cyan", "Green", "Yellow", "Red", "Pink", "Purple", "Fuchsia", "Rose", "Lavender", "Sky", "Mint", "Lemon",
    "Sand", "Cocoa", "Cream",
];
