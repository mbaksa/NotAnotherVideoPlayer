//! NAVP's data folder: what NAVP keeps for itself rather than settings
//! (collections and their playlists, sessions, markers, settings for
//! particular media, and the files NAVP makes for media: subclips and
//! sequences, `crate::navp_files`). Never the user's documents: these are
//! NAVP's own files, which the user reaches through NAVP and its Export.
//!
//! - Linux: `$XDG_DATA_HOME` (`~/.local/share/not-another-video-player`)
//! - Windows: `%LOCALAPPDATA%\NotAnotherVideoPlayer` (not Roaming: the data
//!   points at this machine's files, and it can grow)
//! - macOS: `~/Library/Application Support/NotAnotherVideoPlayer`, the same
//!   folder as the settings
//!
//! With `NAVP_CONFIG_DIR` set, everything stays in that one folder.
//!
//! Earlier versions kept all of this in the configuration folder. It moves
//! once, entry by entry, while no other NAVP has the old place open (the
//! workspace lock taken exclusively). If one does (an older NAVP still
//! running, or the tray hand-over from one), this run keeps using the old
//! place, holding the lock shared so nothing moves under it, and the move
//! happens at a later start.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// What moves from the configuration folder, file or folder.
const MOVED: [&str; 7] = [
    "collections",
    "sessions",
    "generation-queues",
    "collections-migration",
    "markers.json",
    "media-overrides.json",
    "subclips.json",
];

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
/// The old place's workspace lock, held for the whole run when this run
/// keeps using it.
static KEPT_LOCK: OnceLock<std::fs::File> = OnceLock::new();

/// NAVP's data folder (decided, and moved into, at the first call).
pub fn data_dir() -> PathBuf {
    DATA_DIR.get_or_init(resolve).clone()
}

fn resolve() -> PathBuf {
    if let Some(d) = std::env::var_os("NAVP_CONFIG_DIR") {
        return PathBuf::from(d);
    }
    let config = crate::settings::config_dir();
    let Some(base) = base() else { return config };
    let data = base.join(crate::app_name::DATA_DIR_NAME);
    // Leftovers that are in the data folder too don't count: nothing to move.
    if data == config || !MOVED.iter().any(|name| config.join(name).exists() && !data.join(name).exists()) {
        return data;
    }
    match move_entries(&config, &data) {
        Ok(()) => data,
        Err(e) => {
            log::warn!("keeping NAVP's data in {} for now: {e}", config.display());
            config
        }
    }
}

#[cfg(windows)]
fn base() -> Option<PathBuf> {
    dirs::data_local_dir()
}

#[cfg(not(windows))]
fn base() -> Option<PathBuf> {
    dirs::data_dir()
}

/// Moves what is in `config` and not yet in `data`. While another NAVP has
/// `config` open, nothing moves and `config` stays the data folder for this
/// run, its lock held shared.
fn move_entries(config: &Path, data: &Path) -> std::io::Result<()> {
    use crate::playlist::collections::maintenance_lock::{exclusive_workspace, workspace_access};
    // Another NAVP starting at the same time may be moving them: give it a
    // moment before settling for the old place.
    let mut lock = exclusive_workspace(config);
    for _ in 0..if cfg!(test) { 1 } else { 30 } {
        if lock.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        lock = exclusive_workspace(config);
    }
    let _lock = match lock {
        Ok(lock) => lock,
        Err(busy) => {
            let shared = workspace_access(config)?;
            let _ = KEPT_LOCK.set(shared);
            return Err(busy);
        }
    };
    std::fs::create_dir_all(data)?;
    for name in MOVED {
        let (from, to) = (config.join(name), data.join(name));
        if !from.exists() {
            continue;
        }
        if to.exists() {
            // Moved already (an earlier run stopped half-way): the copy in
            // the data folder is the one in use.
            log::warn!("{} is left over: {} is in use", from.display(), to.display());
            continue;
        }
        // One that can't move now is tried again at the next start; the
        // rest go on, so collections never stay split between the two.
        match move_one(&from, &to) {
            Ok(()) => log::info!("moved {} to {}", from.display(), to.display()),
            Err(e) => log::warn!("could not move {} to {}: {e}", from.display(), to.display()),
        }
    }
    Ok(())
}

/// Renames `from` to `to`, or copies it whole under a temporary name, puts
/// the copy in place and removes the original (another drive).
fn move_one(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let staging = to.with_file_name(format!(
        ".moving-{}",
        to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    ));
    let _ = remove_any(&staging);
    copy_all(from, &staging)?;
    std::fs::rename(&staging, to)?;
    remove_any(from)
}

fn copy_all(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_all(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

fn remove_any(path: &Path) -> std::io::Result<()> {
    if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_entries_once_and_keeps_what_is_in_use() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-data-dir-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (config, data) = (root.join("config"), root.join("data"));
        std::fs::create_dir_all(config.join("collections/a"))?;
        std::fs::write(config.join("collections/a/collection.json"), b"{}")?;
        std::fs::write(config.join("markers.json"), b"old")?;
        std::fs::write(config.join("settings.json"), b"{}")?;
        std::fs::create_dir_all(&data)?;
        std::fs::write(data.join("markers.json"), b"in use")?;
        move_entries(&config, &data)?;
        assert_eq!(std::fs::read(data.join("collections/a/collection.json"))?, b"{}");
        assert!(!config.join("collections").exists());
        // Already in the data folder: that one wins, the old one stays.
        assert_eq!(std::fs::read(data.join("markers.json"))?, b"in use");
        assert!(config.join("markers.json").exists());
        // Settings stay with the configuration.
        assert!(config.join("settings.json").exists() && !data.join("settings.json").exists());
        // Across drives: copied, then the original removed.
        std::fs::create_dir_all(config.join("sessions/s"))?;
        std::fs::write(config.join("sessions/s/x"), b"x")?;
        copy_all(&config.join("sessions"), &root.join("copy"))?;
        assert_eq!(std::fs::read(root.join("copy/s/x"))?, b"x");
        std::fs::remove_dir_all(&root)
    }

    #[test]
    fn a_running_navp_keeps_the_old_place() -> std::io::Result<()> {
        use crate::playlist::collections::maintenance_lock::workspace_access;
        let root = std::env::temp_dir().join(format!("navp-data-dir-busy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (config, data) = (root.join("config"), root.join("data"));
        std::fs::create_dir_all(config.join("collections"))?;
        let _other = workspace_access(&config)?;
        assert!(move_entries(&config, &data).is_err());
        assert!(config.join("collections").exists() && !data.join("collections").exists());
        std::fs::remove_dir_all(&root)
    }
}
