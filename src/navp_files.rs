//! Where NAVP writes the files it makes for media (subclips, sequences): a
//! `NAVP` folder beside the media (`NAVP/subclips`, `NAVP/sequences`), or the
//! NAVP library, a folder of NAVP's own that mirrors the media's place
//! (`<library>/<drive>/<folders>/subclips`).
//!
//! The library is used for media on portable drives (memory cards, USB
//! sticks and disks, Thunderbolt and FireWire disks): a card is formatted,
//! a stick goes elsewhere, and the user may not want NAVP writing on them.
//! Also for read-only places, and whenever writing beside the media fails.
//! Detection can be wrong (an NVMe SSD tunnelled over USB4 or Thunderbolt
//! may look internal), so a folder, a drive or a playlist can be set to one
//! or the other (`media_overrides`, inherited like the other media settings).
//!
//! Data about media (markers, colour transforms, culling…) is not written
//! here at all: it lives in NAVP's config folder.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The folder NAVP's files go into beside the media.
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

/// Where NAVP's files for some media go, as set for them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Storage {
    /// Beside the media, unless the drive is found to be portable or
    /// read-only.
    #[default]
    Auto,
    /// Treated as portable or read-only: the NAVP library.
    Library,
    /// Treated as a fixed, writable drive: beside the media.
    Beside,
}

impl Storage {
    pub fn label(self) -> &'static str {
        match self {
            Storage::Auto => "Automatic",
            Storage::Library => "Portable or read-only: NAVP library",
            Storage::Beside => "Fixed drive: beside the media",
        }
    }
}

/// Where the files actually went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Beside,
    Library,
}

/// What NAVP found out about the drive a path is on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Medium {
    /// Why it counts as portable (`None`: it doesn't).
    pub portable: Option<&'static str>,
    pub read_only: bool,
    /// Where the drive is mounted (its root).
    pub root: PathBuf,
    /// Its name in the library: the volume's name, or its drive letter.
    pub name: String,
}

impl Medium {
    /// A short description, for menus.
    pub fn describe(&self) -> String {
        match (self.portable, self.read_only) {
            (Some(why), true) => format!("{} · portable ({why}), read-only", self.name),
            (Some(why), false) => format!("{} · portable ({why})", self.name),
            (None, true) => format!("{} · read-only", self.name),
            (None, false) => format!("{} · fixed drive", self.name),
        }
    }
}

type Resolver = Arc<dyn Fn(&Path) -> Option<Storage> + Send + Sync>;

struct Config {
    library: Option<PathBuf>,
    default: Storage,
    resolver: Option<Resolver>,
}

static CONFIG: parking_lot::RwLock<Config> =
    parking_lot::RwLock::new(Config { library: None, default: Storage::Auto, resolver: None });

/// The library folder and the general choice (Preferences).
pub fn configure(library: PathBuf, default: Storage) {
    let mut config = CONFIG.write();
    config.library = Some(library);
    config.default = default;
}

/// What is set for a path, down the chain of media settings.
pub fn set_resolver(resolver: Resolver) {
    CONFIG.write().resolver = Some(resolver);
}

/// The library's default place: `NAVP` in the user's documents.
pub fn default_library() -> PathBuf {
    dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(crate::app_name::APP_SHORT_NAME)
}

/// Whether `path` is in the NAVP library.
pub fn in_the_library(path: &Path) -> bool {
    path.starts_with(library())
}

fn library() -> PathBuf {
    CONFIG.read().library.clone().unwrap_or_else(default_library)
}

/// What applies to `source`: its own setting, else the general one.
pub fn storage_for(source: &Path) -> Storage {
    let (resolver, default) = {
        let config = CONFIG.read();
        (config.resolver.clone(), config.default)
    };
    resolver.and_then(|r| r(source)).unwrap_or(default)
}

/// Where files for `source` go, before anything is written.
pub fn placement(source: &Path, medium: &Medium) -> Placement {
    placement_of(storage_for(source), medium)
}

fn placement_of(storage: Storage, medium: &Medium) -> Placement {
    match storage {
        Storage::Library => Placement::Library,
        Storage::Beside => Placement::Beside,
        Storage::Auto if medium.portable.is_some() || medium.read_only => Placement::Library,
        Storage::Auto => Placement::Beside,
    }
}

/// The folder for `kind` beside `source`.
pub fn beside(source: &Path, kind: Kind) -> PathBuf {
    source.parent().unwrap_or(Path::new(".")).join(FOLDER).join(kind.folder())
}

/// The folder for `kind` in the library: the drive's name, then the folders
/// from the drive's root down to `source`.
pub fn in_library(source: &Path, kind: Kind, medium: &Medium) -> PathBuf {
    in_library_at(&library(), source, kind, medium)
}

fn in_library_at(library: &Path, source: &Path, kind: Kind, medium: &Medium) -> PathBuf {
    let folder = source.parent().unwrap_or(Path::new("."));
    let mut dir = library.join(safe_name(&medium.name));
    let relative = folder.strip_prefix(&medium.root).unwrap_or(folder);
    for part in relative.components() {
        if let std::path::Component::Normal(part) = part {
            dir.push(safe_name(&part.to_string_lossy()));
        }
    }
    dir.join(kind.folder())
}

/// The folders where `source`'s files of `kind` may be: beside it, in the
/// library, and where earlier versions put them (`subclips` beside it).
pub fn all_dirs(source: &Path, kind: Kind) -> Vec<PathBuf> {
    let medium = medium(source);
    let mut dirs = vec![beside(source, kind), in_library(source, kind, &medium)];
    if kind == Kind::Subclips {
        dirs.push(crate::legacy_migration::old_subclips_dir(source));
    }
    dirs
}

/// The folder to write `source`'s files of `kind` into, made if needed: the
/// library when that is chosen or found, or when writing beside `source`
/// fails.
pub fn dir_for_writing(source: &Path, kind: Kind) -> anyhow::Result<(PathBuf, Placement)> {
    dir_for_writing_with(source, kind, storage_for(source), &library(), &medium(source))
}

fn dir_for_writing_with(
    source: &Path,
    kind: Kind,
    storage: Storage,
    library: &Path,
    medium: &Medium,
) -> anyhow::Result<(PathBuf, Placement)> {
    if placement_of(storage, medium) == Placement::Beside {
        let dir = beside(source, kind);
        match writable(&dir) {
            Ok(()) => return Ok((dir, Placement::Beside)),
            Err(e) => log::info!("cannot write in {}: {e}; using the NAVP library", dir.display()),
        }
    }
    let dir = in_library_at(library, source, kind, medium);
    writable(&dir)?;
    Ok((dir, Placement::Library))
}

/// Makes `dir` and checks a file can be made in it (a folder may exist and
/// still refuse files: a read-only share).
fn writable(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let probe = dir.join(format!(".navp-write-test-{}", std::process::id()));
    std::fs::OpenOptions::new().write(true).create_new(true).open(&probe)?;
    std::fs::remove_file(&probe)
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
        let Some(mount) = mount_of(&info, path) else {
            return Medium { root: PathBuf::from("/"), name: "System".into(), ..Default::default() };
        };
        let portable = if mount.point.starts_with("/run/media") || mount.point.starts_with("/media") {
            Some("mounted as removable")
        } else {
            device_name(&mount.source).and_then(|dev| bus_of(&dev))
        };
        let name = if mount.point == Path::new("/") {
            "System".to_owned()
        } else {
            mount.point.file_name().map_or_else(|| "System".to_owned(), |n| n.to_string_lossy().into_owned())
        };
        Medium { portable, read_only: mount.read_only, root: mount.point, name }
    }

    #[derive(Debug, PartialEq)]
    pub(super) struct Mount {
        pub point: PathBuf,
        pub source: String,
        pub read_only: bool,
    }

    /// The mount `path` is on: the longest mount point above it (of mounts
    /// on one point, the last, which is on top).
    pub(super) fn mount_of(info: &str, path: &Path) -> Option<Mount> {
        let unescape = |s: &str| s.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\");
        info.lines()
            .filter_map(|line| {
                let (left, right) = line.split_once(" - ")?;
                let mut fields = left.split(' ');
                let point = PathBuf::from(unescape(fields.nth(4)?));
                let read_only = fields.next()?.split(',').any(|o| o == "ro");
                let source = unescape(right.split(' ').nth(1)?);
                path.starts_with(&point).then_some(Mount { point, source, read_only })
            })
            .fold(None, |best: Option<Mount>, m| match best {
                Some(b) if b.point.as_os_str().len() > m.point.as_os_str().len() => Some(b),
                _ => Some(m),
            })
    }

    /// The kernel's name of a mount's block device (`sdb1`, `nvme0n1p2`, `dm-0`).
    fn device_name(source: &str) -> Option<String> {
        if !source.starts_with("/dev/") {
            return None;
        }
        let real = std::fs::canonicalize(source).ok()?;
        Some(real.file_name()?.to_string_lossy().into_owned())
    }

    /// Why a block device counts as portable: the bus it hangs on, or the
    /// kernel calling it removable. Encrypted and other mapped devices are
    /// judged by the devices under them.
    fn bus_of(device: &str) -> Option<&'static str> {
        let sys = std::fs::canonicalize(Path::new("/sys/class/block").join(device)).ok()?;
        let slaves: Vec<_> = std::fs::read_dir(sys.join("slaves")).into_iter().flatten().flatten().collect();
        if !slaves.is_empty() {
            return slaves.iter().find_map(|s| bus_of(&s.file_name().to_string_lossy()));
        }
        bus_in_path(&sys.to_string_lossy()).or_else(|| {
            // A partition's disk is its parent in sysfs.
            [sys.join("removable"), sys.parent()?.join("removable")]
                .iter()
                .any(|f| std::fs::read_to_string(f).is_ok_and(|v| v.trim() == "1"))
                .then_some("removable")
        })
    }

    pub(super) fn bus_in_path(sys: &str) -> Option<&'static str> {
        [
            ("/usb", "USB"),
            ("/mmc", "memory card"),
            ("/memstick", "memory card"),
            ("/thunderbolt", "Thunderbolt"),
            ("/firewire", "FireWire"),
        ]
        .into_iter()
        .find(|(part, _)| sys.contains(part))
        .map(|(_, why)| why)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::Medium;
    use std::path::{Path, PathBuf};

    pub fn medium(path: &Path) -> Medium {
        use std::os::unix::ffi::OsStrExt;
        let system = || Medium { root: PathBuf::from("/"), name: "System".into(), ..Default::default() };
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return system() };
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: a valid C string and a zeroed statfs for the kernel to fill.
        if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } != 0 {
            return system();
        }
        // SAFETY: the kernel fills f_mntonname with a NUL-terminated string.
        let point = unsafe { std::ffi::CStr::from_ptr(stat.f_mntonname.as_ptr()) };
        let root = PathBuf::from(std::ffi::OsStr::from_bytes(point.to_bytes()));
        let read_only = stat.f_flags & libc::MNT_RDONLY as u32 != 0;
        // Drives other than the system's own mount under /Volumes.
        let portable = root.starts_with("/Volumes").then_some("external volume");
        let name = if portable.is_some() {
            root.file_name().map_or_else(|| "System".to_owned(), |n| n.to_string_lossy().into_owned())
        } else {
            "System".to_owned()
        };
        Medium { portable, read_only, root: if portable.is_some() { root } else { PathBuf::from("/") }, name }
    }
}

#[cfg(windows)]
mod platform {
    use super::Medium;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Path, PathBuf, Prefix};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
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
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *const std::ffi::c_void,
            disposition: u32,
            flags: u32,
            template: isize,
        ) -> isize;
        fn DeviceIoControl(
            device: isize,
            code: u32,
            input: *const std::ffi::c_void,
            input_len: u32,
            output: *mut std::ffi::c_void,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut std::ffi::c_void,
        ) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
    }

    pub fn medium(path: &Path) -> Medium {
        let mut parts = path.components();
        let (root, letter) = match parts.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(l) | Prefix::VerbatimDisk(l) => {
                    (PathBuf::from(format!("{}:\\", l as char)), Some(l as char))
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    let root = PathBuf::from(format!(r"\\{}\{}\", server.to_string_lossy(), share.to_string_lossy()));
                    let name = format!("{} {}", server.to_string_lossy(), share.to_string_lossy());
                    return Medium { root, name, ..Default::default() };
                }
                _ => return Medium { root: PathBuf::from("\\"), name: "System".into(), ..Default::default() },
            },
            _ => return Medium { root: PathBuf::from("\\"), name: "System".into(), ..Default::default() },
        };
        let letter = letter.unwrap_or('C');
        let root_w = wide(&format!("{letter}:\\"));
        let mut label = [0u16; 261];
        let mut flags = 0u32;
        // SAFETY: NUL-terminated root, buffers of the given lengths.
        let ok = unsafe {
            GetVolumeInformationW(
                root_w.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                std::ptr::null_mut(),
                0,
            )
        } != 0;
        const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
        let read_only = ok && flags & FILE_READ_ONLY_VOLUME != 0;
        let label = String::from_utf16_lossy(&label[..label.iter().position(|&c| c == 0).unwrap_or(0)]);
        const DRIVE_REMOVABLE: u32 = 2;
        // SAFETY: a NUL-terminated wide string.
        let portable = if unsafe { GetDriveTypeW(root_w.as_ptr()) } == DRIVE_REMOVABLE {
            Some("removable")
        } else {
            bus_of(letter)
        };
        let name = if label.trim().is_empty() { letter.to_string() } else { label };
        Medium { portable, read_only, root, name }
    }

    /// The bus the drive's disk hangs on (USB disks call themselves fixed).
    fn bus_of(letter: char) -> Option<&'static str> {
        const OPEN_EXISTING: u32 = 3;
        const SHARE_READ_WRITE: u32 = 3;
        const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
        let device = wide(&format!(r"\\.\{letter}:"));
        // SAFETY: NUL-terminated name; no access asked, only queries.
        let handle =
            unsafe { CreateFileW(device.as_ptr(), 0, SHARE_READ_WRITE, std::ptr::null(), OPEN_EXISTING, 0, 0) };
        if handle == -1 {
            return None;
        }
        // STORAGE_PROPERTY_QUERY: StorageDeviceProperty, PropertyStandardQuery.
        let query = [0u8; 12];
        let mut out = [0u8; 1024];
        let mut returned = 0u32;
        // SAFETY: buffers of the given lengths; the handle is ours and closed below.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                query.as_ptr().cast(),
                query.len() as u32,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        } != 0;
        // SAFETY: a handle CreateFileW gave.
        unsafe { CloseHandle(handle) };
        if !ok || returned < 32 {
            return None;
        }
        // STORAGE_DEVICE_DESCRIPTOR: RemovableMedia at 10, BusType at 28.
        let removable = out[10] != 0;
        let bus = u32::from_le_bytes([out[28], out[29], out[30], out[31]]);
        match bus {
            7 => Some("USB"),
            4 => Some("FireWire"),
            12 | 13 => Some("memory card"),
            _ if removable => Some("removable"),
            _ => None,
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::Medium;
    use std::path::{Path, PathBuf};

    pub fn medium(_path: &Path) -> Medium {
        Medium { root: PathBuf::from("/"), name: "System".into(), ..Default::default() }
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
    fn linux_mounts_and_buses() {
        use platform::{Mount, bus_in_path, mount_of};
        let info = "\
22 1 0:30 / / rw,relatime - btrfs /dev/nvme0n1p3 rw
40 22 179:1 / /run/media/me/CARD\\040A ro,nosuid - exfat /dev/mmcblk0p1 ro
41 22 8:17 / /mnt/data rw - fuseblk /dev/sdb1 rw";
        assert_eq!(
            mount_of(info, Path::new("/run/media/me/CARD A/DCIM/x.mp4")),
            Some(Mount { point: "/run/media/me/CARD A".into(), source: "/dev/mmcblk0p1".into(), read_only: true })
        );
        assert_eq!(mount_of(info, Path::new("/home/me/v.mkv")).map(|m| m.point), Some(PathBuf::from("/")));
        assert_eq!(mount_of(info, Path::new("/mnt/data/x")).map(|m| m.read_only), Some(false));
        assert_eq!(
            bus_in_path(
                "/sys/devices/pci0000:00/0000:00:14.0/usb2/2-1/2-1:1.0/host6/target6:0:0/6:0:0:0/block/sdb/sdb1"
            ),
            Some("USB")
        );
        assert_eq!(bus_in_path("/sys/devices/pci0000:00/0000:00:1d.0/0000:3c:00.0/nvme/nvme0/nvme0n1/nvme0n1p3"), None);
        assert_eq!(
            bus_in_path("/sys/devices/platform/mmc_host/mmc0/mmc0:0001/block/mmcblk0/mmcblk0p1"),
            Some("memory card")
        );
    }

    #[test]
    fn library_mirrors_the_drive_and_folders() {
        let medium =
            Medium { portable: Some("USB"), read_only: false, root: "/run/media/me/CARD".into(), name: "CARD".into() };
        assert_eq!(
            in_library_at(
                Path::new("/lib"),
                Path::new("/run/media/me/CARD/PRIVATE/M4ROOT/CLIP/C0008.MP4"),
                Kind::Subclips,
                &medium
            ),
            PathBuf::from("/lib/CARD/PRIVATE/M4ROOT/CLIP/subclips")
        );
        assert_eq!(beside(Path::new("/v/a.mp4"), Kind::Sequences), PathBuf::from("/v/NAVP/sequences"));
        assert_eq!(safe_name("D:"), "D_");
        assert_eq!(safe_name("..."), "_");
        // Automatic: the library for portable or read-only drives only.
        assert_eq!(placement_of(Storage::Auto, &medium), Placement::Library);
        let fixed = Medium { portable: None, ..medium.clone() };
        assert_eq!(placement_of(Storage::Auto, &fixed), Placement::Beside);
        let read_only = Medium { read_only: true, ..fixed.clone() };
        assert_eq!(placement_of(Storage::Auto, &read_only), Placement::Library);
        // What is set wins over what is found, either way.
        assert_eq!(placement_of(Storage::Beside, &medium), Placement::Beside);
        assert_eq!(placement_of(Storage::Library, &fixed), Placement::Library);
    }

    #[test]
    fn writing_falls_back_to_the_library() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-files-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)?;
        // A file where the NAVP folder would go: writing beside fails.
        std::fs::write(root.join(FOLDER), "not a folder")?;
        let medium = Medium { root: root.clone(), name: "Disk".into(), ..Default::default() };
        let library = root.join("library");
        let (dir, placement) =
            dir_for_writing_with(&root.join("a.mp4"), Kind::Subclips, Storage::Beside, &library, &medium)?;
        assert_eq!(placement, Placement::Library);
        assert_eq!(dir, library.join("Disk/subclips"));
        std::fs::remove_file(root.join(FOLDER))?;
        let (dir, placement) =
            dir_for_writing_with(&root.join("a.mp4"), Kind::Subclips, Storage::Auto, &library, &medium)?;
        assert_eq!((dir, placement), (root.join("NAVP/subclips"), Placement::Beside));
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }
}
