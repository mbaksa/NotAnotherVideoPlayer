//! Surveillance cameras' folders keep a rolling cache. Cameras (and the
//! NAS they upload to) delete their oldest recordings to make room, so the
//! cache of a recording that is gone is let go a set time after NAVP first
//! saw it missing. That leaves time for a drive or share that was out of
//! reach for a while: while a folder can't be read, nothing in it counts as
//! missing. Recordings still there follow the general cache rules, or rules
//! of their own (`CameraRule::own`).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// How a surveillance cameras' folder's cache is kept.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CameraRule {
    /// The cameras' folders (linked folders set as surveillance cameras).
    pub roots: Vec<PathBuf>,
    /// Days the cache of a recording that is gone is kept after it was
    /// first seen missing.
    pub deleted_days: u32,
    /// Days unused and MB for recordings still there; none: the general
    /// rules.
    pub own: Option<(u32, u32)>,
    /// The media information cache (only its entries of recordings gone
    /// are removed).
    pub metadata: Option<PathBuf>,
}

/// What a cache entry's source is, as far as the rule goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// Not a cameras' folder's recording.
    Other,
    /// A cameras' folder's recording (there, or gone not long ago, or in a
    /// folder out of reach).
    Kept,
    /// Gone for longer than `deleted_days`: removed.
    Expired,
}

/// The file's source path from the JSON key NAVP's cache entries carry
/// near their start (`"path":"…"`), if it has one.
pub fn source_of(file: &Path) -> Option<PathBuf> {
    let mut head = Vec::with_capacity(4096);
    std::fs::File::open(file).ok()?.take(4096).read_to_end(&mut head).ok()?;
    source_in(&head)
}

fn source_in(head: &[u8]) -> Option<PathBuf> {
    const FIELD: &[u8] = b"\"path\":";
    let at = head.windows(FIELD.len()).position(|w| w == FIELD)? + FIELD.len();
    let mut values = serde_json::Deserializer::from_slice(&head[at..]).into_iter::<serde_json::Value>();
    match values.next()?.ok()? {
        serde_json::Value::String(path) => Some(PathBuf::from(path)),
        #[cfg(unix)]
        serde_json::Value::Array(bytes) => {
            use std::os::unix::ffi::OsStringExt;
            let bytes: Option<Vec<u8>> = bytes.iter().map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok())).collect();
            Some(PathBuf::from(std::ffi::OsString::from_vec(bytes?)))
        }
        _ => None,
    }
}

/// Keeps track of recordings seen missing (in `missing.json` in the cache
/// folder) while one maintenance pass judges the entries.
pub struct Judge<'a> {
    rule: &'a CameraRule,
    file: PathBuf,
    /// Path → when it was first seen missing (seconds since 1970).
    missing: HashMap<PathBuf, u64>,
    reachable: Vec<bool>,
    known: HashMap<PathBuf, Fate>,
    now: u64,
    changed: bool,
}

#[derive(Serialize, Deserialize, Default)]
struct Stored {
    #[serde(default)]
    missing: Vec<(String, u64)>,
}

impl<'a> Judge<'a> {
    pub fn new(rule: &'a CameraRule, cache: &Path) -> Self {
        let file = cache.join("surveillance-missing.json");
        let missing = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Stored>(&bytes).ok())
            .map(|s| s.missing.into_iter().map(|(p, t)| (PathBuf::from(p), t)).collect())
            .unwrap_or_default();
        // A folder that can't be read (a share out of reach, a drive
        // unplugged): nothing in it is judged missing.
        let reachable = rule.roots.iter().map(|root| std::fs::read_dir(root).is_ok()).collect();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Judge { rule, file, missing, reachable, known: HashMap::new(), now, changed: false }
    }

    /// What becomes of the cache of `source`.
    pub fn fate(&mut self, source: Option<&Path>) -> Fate {
        let Some(source) = source else { return Fate::Other };
        if let Some(fate) = self.known.get(source) {
            return *fate;
        }
        let fate = match self.rule.roots.iter().position(|root| source.starts_with(root)) {
            None => Fate::Other,
            Some(_) if source.exists() => {
                self.changed |= self.missing.remove(source).is_some();
                Fate::Kept
            }
            Some(root) if !self.reachable[root] => Fate::Kept,
            Some(_) => {
                let since = *self.missing.entry(source.to_path_buf()).or_insert_with(|| {
                    self.changed = true;
                    self.now
                });
                let grace = u64::from(self.rule.deleted_days) * 86_400;
                if self.now.saturating_sub(since) >= grace { Fate::Expired } else { Fate::Kept }
            }
        };
        self.known.insert(source.to_path_buf(), fate);
        fate
    }

    /// Removes the media information of recordings gone past their time.
    pub fn sweep_metadata(&mut self) {
        let Some(dir) = self.rule.metadata.clone() else { return };
        let Ok(entries) = std::fs::read_dir(dir.join("v1")) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let source = source_of(&path);
            if self.fate(source.as_deref()) == Fate::Expired {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    /// Writes down what was seen missing; recordings let go, and those no
    /// longer in a cameras' folder, are forgotten.
    pub fn finish(mut self) {
        let before = self.missing.len();
        let rule = self.rule;
        let known = &self.known;
        self.missing.retain(|path, _| {
            rule.roots.iter().any(|root| path.starts_with(root)) && known.get(path) != Some(&Fate::Expired)
        });
        if !self.changed && self.missing.len() == before {
            return;
        }
        let stored =
            Stored { missing: self.missing.iter().map(|(p, t)| (p.to_string_lossy().into_owned(), *t)).collect() };
        if let Ok(bytes) = serde_json::to_vec(&stored) {
            let temp = self.file.with_extension("json.tmp");
            if std::fs::write(&temp, bytes).is_ok() {
                let _ = std::fs::rename(&temp, &self.file);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_path_is_read_from_an_entry_s_key() {
        let mut head = b"NAVPWAV1\x20\x00\x00\x00".to_vec();
        head.extend_from_slice(br#"{"revision":3,"path":"/mnt/cams/a \"b\".mp4","size":12}"#);
        assert_eq!(source_in(&head), Some(PathBuf::from("/mnt/cams/a \"b\".mp4")));
        assert_eq!(source_in(br#"{"path":[47,120]}"#), Some(PathBuf::from("/x")));
        assert_eq!(source_in(b"no key here"), None);
    }

    #[test]
    fn a_recording_gone_is_let_go_only_after_its_days() {
        let root = std::env::temp_dir().join(format!("navp-rolling-{}", uuid::Uuid::new_v4()));
        let cams = root.join("cams");
        std::fs::create_dir_all(&cams).unwrap();
        std::fs::write(cams.join("here.mp4"), b"x").unwrap();
        let rule = CameraRule { roots: vec![cams.clone()], deleted_days: 2, ..Default::default() };
        let gone = cams.join("gone.mp4");
        let mut judge = Judge::new(&rule, &root);
        assert_eq!(judge.fate(Some(&cams.join("here.mp4"))), Fate::Kept);
        assert_eq!(judge.fate(Some(&gone)), Fate::Kept);
        assert_eq!(judge.fate(Some(Path::new("/elsewhere/x.mp4"))), Fate::Other);
        judge.finish();
        // Three days later.
        let mut judge = Judge::new(&rule, &root);
        judge.now += 3 * 86_400;
        assert_eq!(judge.fate(Some(&gone)), Fate::Expired);
        judge.finish();
        // A folder out of reach: nothing in it is missing.
        let away = CameraRule { roots: vec![root.join("unplugged")], deleted_days: 0, ..Default::default() };
        let mut judge = Judge::new(&away, &root);
        assert_eq!(judge.fate(Some(&root.join("unplugged/x.mp4"))), Fate::Kept);
        let _ = std::fs::remove_dir_all(&root);
    }
}
