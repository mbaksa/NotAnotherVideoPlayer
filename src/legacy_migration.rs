//! Carries a MavPlayer user's data over to NAVP. **Transitional: remove this
//! module once the existing users have moved over** (its call in `main`, the
//! `magic_is`/`strip_magic` calls in the cache readers, `old_subclips_dir`'s
//! use in `navp_files::all_dirs`, and this file).
//!
//! At startup, once:
//! - The configuration folder is **copied** (playlists, collections, settings,
//!   markers, LUTs…). The old one stays as it was: timelines NAVP exported
//!   refer to the LUTs in it, and MavPlayer itself may still be in use. Paths
//!   in the copied JSON files that point into the old folders are pointed at
//!   the new ones.
//! - The cache folder's entries (thumbnails, waveforms, metadata) are
//!   **moved** into NAVP's, unless it has them already, as they can be
//!   gigabytes; anything left behind is only a cache.
//!
//! Cache files keep their old 8-byte headers until they are written again, so
//! the readers accept MavPlayer's headers too ([`magic_is`]).
//!
//! Nothing happens when `NAVP_CONFIG_DIR` is set, when NAVP's folders exist
//! already, or when there is nothing of MavPlayer's to take.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// MavPlayer's folder name under the system's config and cache folders.
const OLD_DIR_NAME: &str = "mavplayer";

/// MavPlayer's cache headers and NAVP's for the same formats.
const MAGICS: [(&[u8; 8], &[u8; 8]); 9] = [
    (b"MAVBAR01", b"NAVPBAR1"),
    (b"MAVBAS01", b"NAVPBAS1"),
    (b"MAVBRS01", b"NAVPBRS1"),
    (b"MAVBRT01", b"NAVPBRT1"),
    (b"MAVKEY01", b"NAVPKEY1"),
    (b"MAVPLJ02", b"NAVPPLJ2"),
    (b"MAVSYNC1", b"NAVPSYN1"),
    (b"MAVTHM03", b"NAVPTHM3"),
    (b"MAVWAV01", b"NAVPWAV1"),
];

/// Does `found` (a file's first bytes) name the format `current` names,
/// under NAVP's header or MavPlayer's?
pub fn magic_is(found: &[u8], current: &[u8; 8]) -> bool {
    found == current || MAGICS.iter().any(|(old, new)| *new == current && found == *old)
}

/// `bytes` without its header, NAVP's or MavPlayer's.
pub fn strip_magic<'a>(bytes: &'a [u8], current: &[u8; 8]) -> Option<&'a [u8]> {
    let (head, rest) = bytes.split_at_checked(current.len())?;
    magic_is(head, current).then_some(rest)
}

/// The `subclips` folder beside `source` where earlier versions wrote
/// subclips (NAVP now writes them into `NAVP/subclips`); still read.
pub fn old_subclips_dir(source: &Path) -> PathBuf {
    source.parent().unwrap_or(Path::new(".")).join("subclips")
}

/// Takes MavPlayer's data over, if there is some and NAVP has none yet.
pub fn run() {
    if std::env::var_os("NAVP_CONFIG_DIR").is_some() {
        return;
    }
    let config = dirs::config_dir().map(|base| (base.join(OLD_DIR_NAME), crate::settings::config_dir()));
    let cache = dirs::cache_dir().map(|base| (base.join(OLD_DIR_NAME), crate::settings::cache_root()));
    let mut replace = Vec::new();
    if let Some((old, new)) = &cache {
        // The cache first, so the copied configuration may name its new place.
        match move_cache(old, new) {
            Ok(true) => replace.push((old.clone(), new.clone())),
            Ok(false) => {}
            Err(e) => eprintln!("navp: could not move MavPlayer's cache from {}: {e}", old.display()),
        }
    }
    if let Some((old, new)) = &config {
        replace.push((old.clone(), new.clone()));
        if let Err(e) = copy_config(old, new, &replace) {
            eprintln!("navp: could not copy MavPlayer's settings from {}: {e}", old.display());
        }
    }
}

/// Moves each entry of the old cache that the new one doesn't have yet (a
/// new cache folder may exist already, holding only shaders, say). Renames,
/// never copies: if the two are on different disks the old cache simply
/// stays, and NAVP builds a new one.
fn move_cache(old: &Path, new: &Path) -> io::Result<bool> {
    if !is_real_dir(old) {
        return Ok(false);
    }
    fs::create_dir_all(new)?;
    let mut moved = false;
    for entry in fs::read_dir(old)? {
        let entry = entry?;
        let target = new.join(entry.file_name());
        if fs::symlink_metadata(&target).is_ok() {
            continue;
        }
        match fs::rename(entry.path(), &target) {
            Ok(()) => moved = true,
            // Taken meanwhile by another NAVP starting at the same time.
            Err(_) if fs::symlink_metadata(&target).is_ok() => {}
            Err(e) => return Err(e),
        }
    }
    // Only if nothing is left: never remove anything that wasn't moved.
    let _ = fs::remove_dir(old);
    Ok(moved)
}

fn copy_config(old: &Path, new: &Path, replace: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    if !is_real_dir(old) || new.exists() {
        return Ok(());
    }
    let parent = new.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    // Copy into a scratch folder and rename it into place at the end, so a
    // second NAVP starting meanwhile, or a crash, never leaves half a copy.
    let staging = parent.join(format!(".{}-migrating-{}", crate::app_name::DATA_DIR_NAME, std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    let result = copy_tree(old, &staging, replace).and_then(|()| fs::rename(&staging, new));
    if result.is_err() || staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    match result {
        Err(_) if new.exists() => Ok(()),
        other => other,
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Copies folders and regular files (links are left out), pointing paths in
/// JSON files at the new folders.
fn copy_tree(from: &Path, to: &Path, replace: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target, replace)?;
        } else if kind.is_file() {
            if entry.path().extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
                let data = fs::read(entry.path())?;
                fs::write(&target, repoint(data, replace))?;
            } else {
                fs::copy(entry.path(), &target)?;
            }
        }
    }
    Ok(())
}

/// `data` with every old folder path, as written in JSON, replaced by the new.
fn repoint(data: Vec<u8>, replace: &[(PathBuf, PathBuf)]) -> Vec<u8> {
    let Ok(mut text) = String::from_utf8(data.clone()) else { return data };
    for (old, new) in replace {
        let (Some(old), Some(new)) = (json_str(old), json_str(new)) else { continue };
        text = replace_dir(&text, &old, &new);
    }
    text.into_bytes()
}

/// A path as it appears inside a JSON string, without the quotes.
fn json_str(path: &Path) -> Option<String> {
    let quoted = serde_json::to_string(path.to_str()?).ok()?;
    Some(quoted[1..quoted.len() - 1].to_owned())
}

/// Replaces `old` only where it is a whole folder: followed by a separator or
/// the end of the string, so `…/mavplayer-x` is left alone.
fn replace_dir(text: &str, old: &str, new: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(old) {
        let after = &rest[at + old.len()..];
        out.push_str(&rest[..at]);
        if after.starts_with('/') || after.starts_with("\\\\") || after.starts_with('"') {
            out.push_str(new);
        } else {
            out.push_str(old);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_magics_are_accepted() {
        assert!(magic_is(b"NAVPTHM3", b"NAVPTHM3"));
        assert!(magic_is(b"MAVTHM03", b"NAVPTHM3"));
        assert!(!magic_is(b"MAVWAV01", b"NAVPTHM3"));
        assert!(!magic_is(b"MAVTHM02", b"NAVPTHM3"));
        assert_eq!(strip_magic(b"MAVBAS01{}", b"NAVPBAS1"), Some(&b"{}"[..]));
        assert_eq!(strip_magic(b"NAVPBAS1{}", b"NAVPBAS1"), Some(&b"{}"[..]));
        assert_eq!(strip_magic(b"XXXXXXXX{}", b"NAVPBAS1"), None);
    }

    #[test]
    fn every_current_magic_has_its_legacy_one() {
        use crate::engine::{packet_analysis::cache as pa, thumbnails, waveform};
        for magic in [
            thumbnails::cache::MAGIC,
            crate::playlist::collections::thumbnail_cache::MAGIC,
            waveform::MAGIC,
            waveform::SYNC_MAGIC,
            thumbnails::barcode_cache::MAGIC,
            thumbnails::barcode_cache::SOURCE_MAGIC,
            pa::MAGIC,
            pa::KEYFRAME_MAGIC,
        ] {
            assert!(MAGICS.iter().any(|(_, new)| *new == magic), "{}", String::from_utf8_lossy(magic));
        }
    }

    #[test]
    fn cache_entries_move_into_an_existing_cache() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-legacy-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let old = root.join("mavplayer");
        let new = root.join("navp");
        fs::create_dir_all(old.join("thumbnails/v3"))?;
        fs::write(old.join("thumbnails/v3/a.bin"), "old")?;
        fs::create_dir_all(old.join("libplacebo"))?;
        fs::write(old.join("libplacebo/s"), "old shader")?;
        fs::create_dir_all(new.join("libplacebo"))?;
        fs::write(new.join("libplacebo/s"), "new shader")?;
        assert!(move_cache(&old, &new)?);
        assert_eq!(fs::read_to_string(new.join("thumbnails/v3/a.bin"))?, "old");
        assert_eq!(fs::read_to_string(new.join("libplacebo/s"))?, "new shader");
        // What NAVP had already stays behind in the old folder, untouched.
        assert_eq!(fs::read_to_string(old.join("libplacebo/s"))?, "old shader");
        assert!(!move_cache(&old, &new)?);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn config_is_copied_and_repointed() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-legacy-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let old = root.join("mavplayer");
        let new = root.join("not-another-video-player");
        let old_cache = root.join("cache/mavplayer");
        let new_cache = root.join("cache/not-another-video-player");
        fs::create_dir_all(old.join("luts"))?;
        fs::write(old.join("luts/a.cube"), "LUT")?;
        let json = format!(
            "{{\"lut\":{},\"cache\":{},\"other\":{}}}",
            serde_json::to_string(&old.join("luts/a.cube"))?,
            serde_json::to_string(&old_cache)?,
            serde_json::to_string(&format!("{}-x/y", old.display()))?
        );
        fs::write(old.join("media-overrides.json"), json)?;
        copy_config(&old, &new, &[(old_cache.clone(), new_cache.clone()), (old.clone(), new.clone())])?;
        assert_eq!(fs::read_to_string(new.join("luts/a.cube"))?, "LUT");
        let copied = fs::read_to_string(new.join("media-overrides.json"))?;
        let value: serde_json::Value = serde_json::from_str(&copied)?;
        assert_eq!(value["lut"], new.join("luts/a.cube").display().to_string());
        assert_eq!(value["cache"], new_cache.display().to_string());
        assert_eq!(value["other"], format!("{}-x/y", old.display()));
        // The old folder is untouched, and a second run changes nothing.
        assert!(old.join("media-overrides.json").exists());
        fs::write(new.join("settings.json"), "{}")?;
        copy_config(&old, &new, &[])?;
        assert_eq!(fs::read_to_string(new.join("settings.json"))?, "{}");
        fs::remove_dir_all(&root)?;
        Ok(())
    }
}
