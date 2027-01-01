//! Settings for particular media, inherited down a chain: a file takes its
//! own, else its folder's (the nearest folder above it with one), else its
//! camera's in the sequence it plays in, else that sequence's, else the
//! playlist's, else its collection's, else the general (global) setting. At each level a value is either
//! set or inherited. Kept in `media-overrides.json` in the config folder
//! (never next to the user's files, which NAVP doesn't write to).
//!
//! Deinterlacing (camcorders that record progressive pictures as
//! interlaced) and the color transform of log footage; video filters are
//! to follow the same way.

use crate::engine::Deinterlace;
use crate::engine::media_settings::MediaSettings;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What one level sets; `None`: inherited from the level above.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deinterlace: Option<Deinterlace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<crate::engine::color::ColorTransform>,
    /// A creative look after the transform.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<crate::engine::color::Style>,
    /// Exposure compensation for log footage (stops).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure: Option<f32>,
    /// Color and enhancement (Effects & Filters › Picture).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<crate::engine::PictureAdjust>,
    /// How loud it plays (normalized, as recorded, or a gain).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leveling: Option<crate::engine::loudness::Leveling>,
}

impl Overrides {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Fills what this leaves inherited from `above`.
    fn inherit(&mut self, above: &Overrides) {
        self.deinterlace = self.deinterlace.or(above.deinterlace);
        self.exposure = self.exposure.or(above.exposure);
        self.leveling = self.leveling.or(above.leveling);
        if self.color.is_none() {
            self.color = above.color.clone();
        }
        if self.style.is_none() {
            self.style = above.style.clone();
        }
        if self.picture.is_none() {
            self.picture = above.picture.clone();
        }
    }
}

/// A level of the chain, for the menus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Level {
    File(PathBuf),
    Folder(PathBuf),
    /// A camera (track) of a sequence: [`camera_key`].
    Camera(String),
    /// A sequence: its file, or its name.
    Sequence(String),
    /// A playlist: its id.
    Playlist(String),
    /// A collection (of playlists): its id.
    Collection(String),
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    files: BTreeMap<PathBuf, Overrides>,
    folders: BTreeMap<PathBuf, Overrides>,
    cameras: BTreeMap<String, Overrides>,
    sequences: BTreeMap<String, Overrides>,
    playlists: BTreeMap<String, Overrides>,
    collections: BTreeMap<String, Overrides>,
    /// The camera each file plays as in the sequence open now.
    #[serde(skip)]
    in_sequence: HashMap<PathBuf, String>,
    /// The playlist playing now: its id and name.
    #[serde(skip)]
    playlist: Option<(String, String)>,
    /// The collection the playlist playing is in: its id and name.
    #[serde(skip)]
    collection: Option<(String, String)>,
}

pub type Shared = Arc<parking_lot::RwLock<Store>>;

/// A sequence's camera: the sequence (its file, or its name) and the camera's name.
pub fn camera_key(sequence: &str, camera: &str) -> String {
    format!("{sequence}\u{1f}{camera}")
}

fn path() -> PathBuf {
    crate::data_dir::data_dir().join("media-overrides.json")
}

impl Store {
    pub fn load() -> Self {
        crate::settings::read_json(&path()).unwrap_or_default()
    }

    pub fn save(&self) {
        if let Err(e) = crate::settings::write_json(&path(), self) {
            log::warn!("could not save media settings: {e}");
        }
    }

    /// What `level` itself sets.
    pub fn get(&self, level: &Level) -> Overrides {
        match level {
            Level::File(p) => self.files.get(p),
            Level::Folder(p) => self.folders.get(p),
            Level::Camera(k) => self.cameras.get(k),
            Level::Sequence(k) => self.sequences.get(k),
            Level::Playlist(k) => self.playlists.get(k),
            Level::Collection(k) => self.collections.get(k),
        }
        .cloned()
        .unwrap_or_default()
    }

    pub fn set(&mut self, level: &Level, value: Overrides) {
        fn put<K: Ord>(map: &mut BTreeMap<K, Overrides>, key: K, value: Overrides) {
            if value.is_empty() {
                map.remove(&key);
            } else {
                map.insert(key, value);
            }
        }
        match level {
            Level::File(p) => put(&mut self.files, p.clone(), value),
            Level::Folder(p) => put(&mut self.folders, p.clone(), value),
            Level::Camera(k) => put(&mut self.cameras, k.clone(), value),
            Level::Sequence(k) => put(&mut self.sequences, k.clone(), value),
            Level::Playlist(k) => put(&mut self.playlists, k.clone(), value),
            Level::Collection(k) => put(&mut self.collections, k.clone(), value),
        }
        crate::engine::media_settings::changed();
    }

    /// The playlist playing now (`None`: none), its id and name.
    pub fn set_playlist(&mut self, playlist: Option<(String, String)>) {
        self.playlist = playlist;
        crate::engine::media_settings::changed();
    }

    pub fn playlist(&self) -> Option<&(String, String)> {
        self.playlist.as_ref()
    }

    /// The collection of the playlist playing (`None`: none, or a
    /// temporary session), its id and name.
    pub fn set_collection(&mut self, collection: Option<(String, String)>) {
        self.collection = collection;
        crate::engine::media_settings::changed();
    }

    pub fn collection(&self) -> Option<&(String, String)> {
        self.collection.as_ref()
    }

    /// Which camera each file of the sequence open now plays as (empty: none open).
    pub fn set_sequence(&mut self, files: HashMap<PathBuf, String>) {
        self.in_sequence = files;
        crate::engine::media_settings::changed();
    }

    /// The camera `file` plays as in the open sequence.
    pub fn camera_of(&self, file: &Path) -> Option<&str> {
        self.in_sequence.get(file).map(String::as_str)
    }

    /// The sequence `file` plays in now (its key).
    pub fn sequence_of(&self, file: &Path) -> Option<&str> {
        self.camera_of(file).and_then(|k| k.split('\u{1f}').next())
    }

    /// The levels above `level` for `file`, nearest first.
    fn above(&self, file: &Path, level: &Level) -> Vec<Overrides> {
        let mut chain = Vec::new();
        let folders = file.ancestors().skip(1).filter_map(|f| self.folders.get(f));
        // How far down the chain `level` is: what comes after it is above it.
        let rank = match level {
            Level::File(_) => 0,
            Level::Folder(_) => 1,
            Level::Camera(_) => 2,
            Level::Sequence(_) => 3,
            Level::Playlist(_) => 4,
            Level::Collection(_) => 5,
        };
        match level {
            Level::File(_) => chain.extend(folders.cloned()),
            Level::Folder(folder) => {
                chain.extend(folder.ancestors().skip(1).filter_map(|f| self.folders.get(f)).cloned());
            }
            _ => {}
        }
        if rank < 2
            && let Some(camera) = self.in_sequence.get(file).and_then(|k| self.cameras.get(k))
        {
            chain.push(camera.clone());
        }
        if rank < 3
            && let Some(sequence) = self.sequence_of(file).and_then(|k| self.sequences.get(k))
        {
            chain.push(sequence.clone());
        }
        if rank < 4
            && let Some(playlist) = self.playlist.as_ref().and_then(|(id, _)| self.playlists.get(id))
        {
            chain.push(playlist.clone());
        }
        if rank < 5
            && let Some(collection) = self.collection.as_ref().and_then(|(id, _)| self.collections.get(id))
        {
            chain.push(collection.clone());
        }
        chain
    }

    /// What `level` inherits for `file` (from the levels above it; `None`:
    /// the general setting).
    pub fn inherited(&self, file: &Path, level: &Level) -> Overrides {
        let mut out = Overrides::default();
        for o in self.above(file, level) {
            out.inherit(&o);
        }
        out
    }

    /// A copy of `from` (a cut) gets what `from` and its folders set,
    /// at its own file level, leaving out what its own folders give alike.
    pub fn carry_over(&mut self, from: &Path, to: &Path) {
        let mut carry = self.get(&Level::File(from.to_path_buf()));
        for folder in from.ancestors().skip(1).filter_map(|f| self.folders.get(f)) {
            carry.inherit(folder);
        }
        let mut there = Overrides::default();
        for folder in to.ancestors().skip(1).filter_map(|f| self.folders.get(f)) {
            there.inherit(folder);
        }
        if carry.deinterlace == there.deinterlace {
            carry.deinterlace = None;
        }
        if carry.exposure == there.exposure {
            carry.exposure = None;
        }
        if carry.color == there.color {
            carry.color = None;
        }
        if carry.style == there.style {
            carry.style = None;
        }
        let mut own = self.get(&Level::File(to.to_path_buf()));
        own.inherit(&carry);
        self.set(&Level::File(to.to_path_buf()), own);
    }

    /// What is set on `file` itself as a sequence's clip: its own, its
    /// folders' and its camera's settings (not the sequence's or anything
    /// wider, which every clip shares).
    pub fn clip_own(&self, file: &Path) -> Overrides {
        let mut out = self.get(&Level::File(file.to_path_buf()));
        for folder in file.ancestors().skip(1).filter_map(|f| self.folders.get(f)) {
            out.inherit(folder);
        }
        if let Some(camera) = self.in_sequence.get(file).and_then(|k| self.cameras.get(k)) {
            out.inherit(camera);
        }
        out
    }

    /// What applies to `file`, down the whole chain. A clip of the open
    /// sequence plays as recorded unless it, its folders, camera or the
    /// sequence set a level (normalizing is for playing files one after
    /// another; a sequence sets its own, as an export plays them as they are).
    pub fn effective(&self, file: &Path) -> Overrides {
        let mut out = self.get(&Level::File(file.to_path_buf()));
        out.inherit(&self.inherited(file, &Level::File(file.to_path_buf())));
        if self.in_sequence.contains_key(file) {
            let mut near = self.clip_own(file);
            if let Some(sequence) = self.sequence_of(file).and_then(|k| self.sequences.get(k)) {
                near.inherit(sequence);
            }
            out.leveling = Some(near.leveling.unwrap_or(crate::engine::loudness::Leveling::AsRecorded));
        }
        out
    }

    /// Whether `file` plays as a clip of the open sequence.
    pub fn in_open_sequence(&self, file: &Path) -> bool {
        self.in_sequence.contains_key(file)
    }
}

/// Lets the engine find each file's settings in `store`.
pub fn install(store: &Shared) {
    let engine_store = store.clone();
    crate::engine::media_settings::set_resolver(Arc::new(move |path| {
        let o = engine_store.read().effective(path);
        MediaSettings {
            deinterlace: o.deinterlace,
            color: o.color,
            style: o.style,
            exposure: o.exposure,
            picture: o.picture,
            leveling: o.leveling,
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_settings_are_inherited_like_the_rest() {
        let mut s = Store::default();
        let file = PathBuf::from("/v/Concert/00001.MTS");
        let warm = crate::engine::PictureAdjust { saturation: 1.5, ..Default::default() };
        s.set(&Level::Folder("/v/Concert".into()), Overrides { picture: Some(warm.clone()), ..Default::default() });
        assert_eq!(s.effective(&file).picture, Some(warm.clone()));
        let own = crate::engine::PictureAdjust { denoise: true, ..Default::default() };
        s.set(&Level::File(file.clone()), Overrides { picture: Some(own.clone()), ..Default::default() });
        assert_eq!(s.effective(&file).picture, Some(own));
        assert_eq!(s.inherited(&file, &Level::File(file.clone())).picture, Some(warm));
    }

    #[test]
    fn a_clip_own_settings_leave_out_the_wider_levels() {
        let mut s = Store::default();
        let file = PathBuf::from("/cams/2026-07-06/RecM1.mp4");
        let warm = crate::engine::PictureAdjust { temperature: 40.0, ..Default::default() };
        s.set(&Level::Playlist("p".into()), Overrides { picture: Some(warm.clone()), ..Default::default() });
        assert_eq!(s.clip_own(&file).picture, None);
        s.set(&Level::Folder("/cams".into()), Overrides { picture: Some(warm.clone()), ..Default::default() });
        assert_eq!(s.clip_own(&file).picture, Some(warm));
    }

    #[test]
    fn nearest_level_wins_down_the_chain() {
        let mut s = Store::default();
        let file = PathBuf::from("/v/Concert/Side/00001.MTS");
        assert_eq!(s.effective(&file).deinterlace, None);
        s.set_sequence(HashMap::from([(file.clone(), camera_key("seq", "Side"))]));
        s.set(
            &Level::Sequence("seq".into()),
            Overrides {
                deinterlace: Some(Deinterlace::Off),
                color: None,
                style: None,
                exposure: None,
                picture: None,
                leveling: None,
            },
        );
        assert_eq!(s.effective(&file).deinterlace, Some(Deinterlace::Off));
        s.set(
            &Level::Camera(camera_key("seq", "Side")),
            Overrides {
                deinterlace: Some(Deinterlace::On),
                color: None,
                style: None,
                exposure: None,
                picture: None,
                leveling: None,
            },
        );
        assert_eq!(s.effective(&file).deinterlace, Some(Deinterlace::On));
        s.set(
            &Level::Folder("/v/Concert".into()),
            Overrides {
                deinterlace: Some(Deinterlace::Off),
                color: None,
                style: None,
                exposure: None,
                picture: None,
                leveling: None,
            },
        );
        assert_eq!(s.effective(&file).deinterlace, Some(Deinterlace::Off));
        s.set(
            &Level::Folder("/v/Concert/Side".into()),
            Overrides {
                deinterlace: Some(Deinterlace::Auto),
                color: None,
                style: None,
                exposure: None,
                picture: None,
                leveling: None,
            },
        );
        assert_eq!(s.effective(&file).deinterlace, Some(Deinterlace::Auto));
        // What the folder level itself inherits: the folder above, not itself.
        let folder = Level::Folder("/v/Concert/Side".into());
        assert_eq!(s.inherited(&file, &folder).deinterlace, Some(Deinterlace::Off));
        s.set(
            &Level::File(file.clone()),
            Overrides {
                deinterlace: Some(Deinterlace::On),
                color: None,
                style: None,
                exposure: None,
                picture: None,
                leveling: None,
            },
        );
        assert_eq!(s.effective(&file).deinterlace, Some(Deinterlace::On));
        // Back to inherited: removed from the store.
        s.set(&Level::File(file.clone()), Overrides::default());
        assert!(s.files.is_empty());
        // A collection sits above the playlist, under the global setting.
        s.set(&Level::Sequence("seq".into()), Overrides::default());
        s.set(&Level::Camera(camera_key("seq", "Side")), Overrides::default());
        s.set(&Level::Folder("/v/Concert".into()), Overrides::default());
        s.set(&Level::Folder("/v/Concert/Side".into()), Overrides::default());
        s.set_playlist(Some(("p".into(), "P".into())));
        s.set_collection(Some(("c".into(), "C".into())));
        let deint = |d| Overrides { deinterlace: Some(d), ..Default::default() };
        s.set(&Level::Collection("c".into()), deint(Deinterlace::On));
        assert_eq!(s.effective(&file).deinterlace, Some(Deinterlace::On));
        s.set(&Level::Playlist("p".into()), deint(Deinterlace::Off));
        assert_eq!(s.effective(&file).deinterlace, Some(Deinterlace::Off));
        assert_eq!(s.inherited(&file, &Level::Playlist("p".into())).deinterlace, Some(Deinterlace::On));
    }
}
