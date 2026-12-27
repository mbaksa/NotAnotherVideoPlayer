//! The program's names, in one place.

/// Human-readable name shown in the UI and system integration.
pub const APP_DISPLAY_NAME: &str = "Not Another Video Player";

/// The short name, where the full one doesn't fit.
pub const APP_SHORT_NAME: &str = "NAVP";

/// The application ID: desktop entry, window class, D-Bus names, Flatpak.
pub const APP_ID: &str = "io.github.mbaksa.NotAnotherVideoPlayer";

/// The icon's name in the icon theme (`integration::ensure_icon` installs it).
pub const APP_ICON_NAME: &str = APP_ID;

/// The executable, as typed on the command line.
pub const EXE_NAME: &str = "navp";

/// The folder of NAVP's own data under the system's config and cache
/// folders: the full name, so it is easy to tell what it belongs to.
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
pub const DATA_DIR_NAME: &str = "not-another-video-player";
#[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
pub const DATA_DIR_NAME: &str = "NotAnotherVideoPlayer";

/// NAVP's cache folder (thumbnails, metadata, shader cache…).
pub fn cache_root() -> std::path::PathBuf {
    dirs::cache_dir().map(|p| p.join(DATA_DIR_NAME)).unwrap_or_else(crate::settings::config_dir)
}
