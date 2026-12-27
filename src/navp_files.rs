//! Where NAVP writes the files it makes for media (subclips, sequences): its
//! own store in NAVP's data folder (`crate::data_dir`), mirroring the media's
//! place (`<store>/<drive>/<folders>/subclips`). Never among the user's files:
//! they reach them in NAVP, and take them elsewhere with Export.
//!
//! Earlier versions wrote a `NAVP` folder beside the media, or a library in
//! the user's documents; files there are still read, never written.
//!
//! Data about media (markers, colour transforms, culling…) is not written
//! here at all: see `markers` and `media_overrides`.

use std::path::{Path, PathBuf};

/// The folder earlier versions made beside the media.
pub const FOLDER: &str = "NAVP";

/// Whether `dir` is a folder NAVP made beside media (`NAVP`, holding
/// `subclips` or `sequences`). Folders added to a playlist or linked are
/// read without it: what NAVP made there wasn't asked for. The folder
/// itself, or a file in it, added on purpose still comes in.
pub fn is_navp_folder(dir: &Path) -> bool {
    dir.file_name().is_some_and(|n| n == FOLDER)
        && [Kind::Subclips, Kind::Sequences].iter().any(|k| dir.join(k.folder()).is_dir())
}

/// What NAVP writes for media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Subclips,
    Sequences,
}

impl Kind {
    pub fn folder(self) -> &'static str {
        match self {
            Kind::Subclips => "subclips",
            Kind::Sequences => "sequences",
        }
    }
}

/// The drive a path is on, as the store names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Medium {
    /// Where the drive is mounted (its root).
    pub root: PathBuf,
    /// Its name in the store: the volume's name, or its drive letter.
    pub name: String,
}

/// The store of NAVP's files for media.
pub fn store() -> PathBuf {
    // Tests never write into the user's own data folder.
    #[cfg(test)]
    return std::env::temp_dir().join(format!("navp-test-store-{}", std::process::id()));
    #[cfg(not(test))]
    crate::data_dir::data_dir().join("files")
}

/// Whether `path` is one of NAVP's files in its store.
pub fn in_the_store(path: &Path) -> bool {
    path.starts_with(store())
}

/// The folder for `kind` in the store: the drive's name, then the folders
/// from the drive's root down to `source`.
pub fn in_store(source: &Path, kind: Kind) -> PathBuf {
    mirrored(&store(), source, kind, &medium(source))
}

fn mirrored(base: &Path, source: &Path, kind: Kind, medium: &Medium) -> PathBuf {
    let folder = source.parent().unwrap_or(Path::new("."));
    let mut dir = base.join(safe_name(&medium.name));
    let relative = folder.strip_prefix(&medium.root).unwrap_or(folder);
    for part in relative.components() {
        if let std::path::Component::Normal(part) = part {
            dir.push(safe_name(&part.to_string_lossy()));
        }
    }
    dir.join(kind.folder())
}

/// The folder for `kind` beside `source`, where earlier versions wrote.
pub fn beside(source: &Path, kind: Kind) -> PathBuf {
    source.parent().unwrap_or(Path::new(".")).join(FOLDER).join(kind.folder())
}

/// The folders where `source`'s files of `kind` may be: the store, and where
/// earlier versions put them (beside it, the library in the documents
/// folder, `subclips` beside it).
pub fn all_dirs(source: &Path, kind: Kind) -> Vec<PathBuf> {
    let medium = medium(source);
    let mut dirs = vec![mirrored(&store(), source, kind, &medium), beside(source, kind)];
    if let Some(documents) = dirs::document_dir() {
        dirs.push(mirrored(&documents.join(crate::app_name::APP_SHORT_NAME), source, kind, &medium));
    }
    if kind == Kind::Subclips {
        dirs.push(crate::legacy_migration::old_subclips_dir(source));
    }
    dirs
}

/// The folder in the store to write `source`'s files of `kind` into, made if
/// needed.
pub fn dir_for_writing(source: &Path, kind: Kind) -> anyhow::Result<PathBuf> {
    let dir = in_store(source, kind);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// A new file in `dir` named after `stem`: `stem.otio`, else `stem 2.otio`…
pub fn new_file(dir: &Path, stem: &str) -> PathBuf {
    let stem = safe_name(stem);
    (1..)
        .map(|n| dir.join(if n == 1 { format!("{stem}.otio") } else { format!("{stem} {n}.otio") }))
        .find(|path| !path.exists())
        .expect("a free name")
}

/// A file name that every platform accepts, for a file NAVP makes.
pub fn safe_file_name(name: &str) -> String {
    safe_name(name)
}

/// A file or folder name that every platform accepts.
fn safe_name(name: &str) -> String {
    let cleaned: String =
        name.chars()
            .map(|c| {
                if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
    let trimmed = cleaned.trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() { "_".to_owned() } else { trimmed.to_owned() }
}

/// The drive `path` is on.
pub fn medium(path: &Path) -> Medium {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    platform::medium(&path)
}

#[cfg(target_os = "linux")]
mod platform {
    use super::Medium;
    use std::path::{Path, PathBuf};

    pub fn medium(path: &Path) -> Medium {
        let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        let Some(point) = mount_of(&info, path) else {
            return Medium { root: PathBuf::from("/"), name: "System".into() };
        };
        let name = if point == Path::new("/") {
            "System".to_owned()
        } else {
            point.file_name().map_or_else(|| "System".to_owned(), |n| n.to_string_lossy().into_owned())
        };
        Medium { root: point, name }
    }

    /// The mount point `path` is under: the longest one above it.
    pub(super) fn mount_of(info: &str, path: &Path) -> Option<PathBuf> {
        let unescape = |s: &str| s.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\");
        info.lines()
            .filter_map(|line| {
                let point = PathBuf::from(unescape(line.split(' ').nth(4)?));
                path.starts_with(&point).then_some(point)
            })
            .fold(None, |best: Option<PathBuf>, p| match best {
                Some(b) if b.as_os_str().len() > p.as_os_str().len() => Some(b),
                _ => Some(p),
            })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::Medium;
    use std::path::{Path, PathBuf};

    pub fn medium(path: &Path) -> Medium {
        use std::os::unix::ffi::OsStrExt;
        let system = || Medium { root: PathBuf::from("/"), name: "System".into() };
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return system() };
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: a valid C string and a zeroed statfs for the kernel to fill.
        if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } != 0 {
            return system();
        }
        // SAFETY: the kernel fills f_mntonname with a NUL-terminated string.
        let point = unsafe { std::ffi::CStr::from_ptr(stat.f_mntonname.as_ptr()) };
        let root = PathBuf::from(std::ffi::OsStr::from_bytes(point.to_bytes()));
        // Drives other than the system's own mount under /Volumes.
        match root.file_name() {
            Some(name) if root.starts_with("/Volumes") => Medium { name: name.to_string_lossy().into_owned(), root },
            _ => system(),
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::Medium;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Path, PathBuf, Prefix};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumeInformationW(
            root: *const u16,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            max_component: *mut u32,
            flags: *mut u32,
            fs_name: *mut u16,
            fs_name_len: u32,
        ) -> i32;
    }

    pub fn medium(path: &Path) -> Medium {
        let system = || Medium { root: PathBuf::from("\\"), name: "System".into() };
        let letter = match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(l) | Prefix::VerbatimDisk(l) => l as char,
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    let root = PathBuf::from(format!(r"\\{}\{}\", server.to_string_lossy(), share.to_string_lossy()));
                    let name = format!("{} {}", server.to_string_lossy(), share.to_string_lossy());
                    return Medium { root, name };
                }
                _ => return system(),
            },
            _ => return system(),
        };
        let root = format!("{letter}:\\");
        let root_w: Vec<u16> = std::ffi::OsStr::new(&root).encode_wide().chain([0]).collect();
        let mut label = [0u16; 261];
        // SAFETY: NUL-terminated root, a buffer of the given length.
        let ok = unsafe {
            GetVolumeInformationW(
                root_w.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        } != 0;
        let label = if ok {
            String::from_utf16_lossy(&label[..label.iter().position(|&c| c == 0).unwrap_or(0)])
        } else {
            String::new()
        };
        let name = if label.trim().is_empty() { letter.to_string() } else { label };
        Medium { root: PathBuf::from(root), name }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::Medium;
    use std::path::{Path, PathBuf};

    pub fn medium(_path: &Path) -> Medium {
        Medium { root: PathBuf::from("/"), name: "System".into() }
    }
}

/// The real path of a file the desktop's file dialog handed over through the
/// document portal (`/run/user/1000/doc/<id>/name`); other paths as they are.
pub fn host_path(path: &Path) -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(found) = portal_host_path(path) {
        return found;
    }
    path.to_path_buf()
}

#[cfg(target_os = "linux")]
fn portal_host_path(path: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let root = PathBuf::from(format!("/run/user/{}/doc", unsafe { libc::getuid() }));
    let rest = path.strip_prefix(&root).ok()?;
    let mut parts = rest.components();
    let id = parts.next()?.as_os_str().to_str()?.to_owned();
    let inside: PathBuf = parts.collect();
    let connection = zbus::blocking::Connection::session().ok()?;
    let reply = connection
        .call_method(
            Some("org.freedesktop.portal.Documents"),
            "/org/freedesktop/portal/documents",
            Some("org.freedesktop.portal.Documents"),
            "GetHostPaths",
            &(vec![id.as_str()],),
        )
        .ok()?;
    let paths: std::collections::HashMap<String, Vec<u8>> = reply.body().deserialize().ok()?;
    let mut bytes = paths.get(&id)?.clone();
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    let host = PathBuf::from(std::ffi::OsString::from_vec(bytes));
    // A document is a file; a folder handed over keeps what is inside it.
    Some(
        if inside.as_os_str().is_empty() || host.file_name() == inside.file_name() && inside.components().count() == 1 {
            host
        } else {
            host.join(inside)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_mounts() {
        use platform::mount_of;
        let info = "\
22 1 0:30 / / rw,relatime - btrfs /dev/nvme0n1p3 rw
40 22 179:1 / /run/media/me/CARD\\040A ro,nosuid - exfat /dev/mmcblk0p1 ro
41 22 8:17 / /mnt/data rw - fuseblk /dev/sdb1 rw";
        assert_eq!(mount_of(info, Path::new("/run/media/me/CARD A/DCIM/x.mp4")), Some("/run/media/me/CARD A".into()));
        assert_eq!(mount_of(info, Path::new("/home/me/v.mkv")), Some(PathBuf::from("/")));
        assert_eq!(mount_of(info, Path::new("/mnt/data/x")), Some(PathBuf::from("/mnt/data")));
    }

    #[test]
    fn the_store_mirrors_the_drive_and_folders() {
        let medium = Medium { root: "/run/media/me/CARD".into(), name: "CARD".into() };
        assert_eq!(
            mirrored(
                Path::new("/store"),
                Path::new("/run/media/me/CARD/PRIVATE/M4ROOT/CLIP/C0008.MP4"),
                Kind::Subclips,
                &medium
            ),
            PathBuf::from("/store/CARD/PRIVATE/M4ROOT/CLIP/subclips")
        );
        assert_eq!(beside(Path::new("/v/a.mp4"), Kind::Sequences), PathBuf::from("/v/NAVP/sequences"));
        assert_eq!(safe_name("D:"), "D_");
        assert_eq!(safe_name("..."), "_");
    }
}
