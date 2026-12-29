//! Paths in the keys of NAVP's caches, for `#[serde(with = "key_path")]`.
//!
//! Serde refuses paths that aren't UTF-8 (older Latin-1 names on Linux), so
//! such files got no thumbnails, waveform or cached probe. A UTF-8 path is
//! written as a string, as before (the keys, and so the caches, stay as
//! they were); any other as its bytes.

use serde::{Deserialize, Deserializer, Serializer};
use std::path::{Path, PathBuf};

pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    match path.to_str() {
        Some(path) => serializer.serialize_str(path),
        None => serializer.collect_seq(path.as_os_str().as_encoded_bytes()),
    }
}

pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        Text(String),
        Bytes(Vec<u8>),
    }
    Ok(match Written::deserialize(deserializer)? {
        Written::Text(path) => PathBuf::from(path),
        Written::Bytes(bytes) => from_bytes(bytes),
    })
}

#[cfg(unix)]
fn from_bytes(bytes: Vec<u8>) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

/// Elsewhere a path read back this way only has to differ from others.
#[cfg(not(unix))]
fn from_bytes(bytes: Vec<u8>) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};
    use std::path::PathBuf;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Key {
        #[serde(with = "super")]
        path: PathBuf,
    }

    #[test]
    fn utf8_paths_are_written_as_before() {
        #[derive(Serialize)]
        struct Plain {
            path: PathBuf,
        }
        let path = PathBuf::from("/a/ü.mp3");
        assert_eq!(
            serde_json::to_string(&Key { path: path.clone() }).unwrap(),
            serde_json::to_string(&Plain { path }).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn other_paths_round_trip_and_stay_apart() {
        use std::os::unix::ffi::OsStrExt;
        let latin1 = |name: &[u8]| Key { path: PathBuf::from(std::ffi::OsStr::from_bytes(name)) };
        let (a, b) =
            (serde_json::to_vec(&latin1(b"\xe4.mp3")).unwrap(), serde_json::to_vec(&latin1(b"\xe5.mp3")).unwrap());
        assert_ne!(a, b);
        assert_eq!(serde_json::from_slice::<Key>(&a).unwrap(), latin1(b"\xe4.mp3"));
        let text = Key { path: PathBuf::from("/a/b.mp3") };
        assert_eq!(serde_json::from_slice::<Key>(&serde_json::to_vec(&text).unwrap()).unwrap(), text);
    }
}
