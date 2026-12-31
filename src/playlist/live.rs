//! Live playlists: a playlist that mirrors a folder (`collections::LiveFolder`).
//! The folder is only read. Its media files become the playlist's items; each
//! subfolder, when asked for, a live sub-playlist of its own.
use super::collections::LiveFolder;
use super::{is_media_path, natural_cmp, source_for_path};
use crate::engine::MediaSource;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What one folder holds, in name order (natural: "2" before "10"). Hidden
/// entries (a leading dot) are left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FolderScan {
    pub files: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
}

pub(crate) fn scan(folder: &Path) -> std::io::Result<FolderScan> {
    let mut out = FolderScan::default();
    for entry in std::fs::read_dir(folder)?.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        // Follows links, as a file manager shows them.
        if path.is_dir() {
            // NAVP's own folder beside the media is no sub-playlist.
            if !crate::navp_files::is_navp_folder(&path) {
                out.folders.push(path);
            }
        } else if (is_media_path(&path) && !crate::engine::take::hidden(&path)) || crate::engine::cdda::is_cue(&path) {
            out.files.push(path);
        }
    }
    let by_name = |a: &PathBuf, b: &PathBuf| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy());
    out.files.sort_by(by_name);
    out.folders.sort_by(by_name);
    Ok(out)
}

/// When the folder last changed (a file added, removed or renamed in it).
pub(crate) fn changed_at(folder: &Path) -> Option<SystemTime> {
    std::fs::metadata(folder).and_then(|m| m.modified()).ok()
}

fn file_of(source: &MediaSource) -> Option<&Path> {
    match source {
        MediaSource::File(path) => Some(path),
        _ => None,
    }
}

/// The playlist's items after the folder was read again, or None if nothing
/// changed. Items whose file is gone from the folder go; files never seen
/// before come in (in name order among the folder's items while those are
/// still in name order, otherwise at the end). A file seen before that is not
/// in the playlist was removed by the user and stays out. Anything else the
/// user put in the playlist stays where it is. `live.seen` is brought up to date.
pub(crate) fn reconcile(items: &[MediaSource], live: &mut LiveFolder, scan: &FolderScan) -> Option<Vec<MediaSource>> {
    let present: HashSet<&Path> = scan.files.iter().map(PathBuf::as_path).collect();
    let seen: HashSet<PathBuf> = live.seen.iter().cloned().collect();
    let flatten = live.flatten;
    let inside = |path: &Path| belongs(path, &live.path, flatten);
    let mut out: Vec<MediaSource> = items
        .iter()
        .filter(|source| file_of(source).is_none_or(|path| !inside(path) || present.contains(path)))
        .cloned()
        .collect();
    let new: Vec<&PathBuf> = scan.files.iter().filter(|path| !seen.contains(*path)).collect();
    let in_playlist: HashSet<&Path> = out.iter().filter_map(file_of).collect();
    let new: Vec<&PathBuf> = new.into_iter().filter(|path| !in_playlist.contains(path.as_path())).collect();
    let ordered = {
        let own: Vec<&Path> = out.iter().filter_map(file_of).filter(|p| inside(p)).collect();
        own.windows(2).all(|w| natural_cmp(&w[0].to_string_lossy(), &w[1].to_string_lossy()).is_le())
    };
    for path in new {
        let source = source_for_path(path);
        // Right after the folder's last item that comes before it by name (or
        // before its first one), so items from elsewhere keep their place.
        fn own<'a>(item: &'a MediaSource, folder: &Path, flatten: bool) -> Option<&'a Path> {
            file_of(item).filter(|p| belongs(p, folder, flatten))
        }
        let folder = live.path.clone();
        let own = |item: &MediaSource| own(item, &folder, flatten).map(Path::to_path_buf);
        let before = |p: &Path| natural_cmp(&p.to_string_lossy(), &path.to_string_lossy()).is_lt();
        let at = if ordered {
            match out.iter().rposition(|item| own(item).is_some_and(|p| before(&p))) {
                Some(i) => i + 1,
                None => out.iter().position(|item| own(item).is_some()).unwrap_or(out.len()),
            }
        } else {
            out.len()
        };
        out.insert(at, source);
    }
    let now_seen: Vec<PathBuf> = scan.files.clone();
    let seen_changed = now_seen.iter().collect::<HashSet<_>>() != live.seen.iter().collect::<HashSet<_>>();
    live.seen = now_seen;
    (out != items || seen_changed).then_some(out).filter(|out| out != items)
}

/// Whether `path` is one of the linked folder's own files: in it, or with
/// its subfolders flattened, anywhere below it.
fn belongs(path: &Path, folder: &Path, flatten: bool) -> bool {
    if flatten { path.starts_with(folder) && path != folder } else { path.parent() == Some(folder) }
}

/// The files of the folder the user removed from the playlist (to show again).
pub(crate) fn hidden(items: &[MediaSource], live: &LiveFolder) -> Vec<PathBuf> {
    let in_playlist: HashSet<&Path> = items.iter().filter_map(file_of).collect();
    live.seen.iter().filter(|path| !in_playlist.contains(path.as_path())).cloned().collect()
}

/// Whether `folder` is on a network share (NFS, SMB, SSHFS…), which is looked
/// at less often: each look is a round trip to the server.
pub(crate) fn is_network(folder: &Path) -> bool {
    let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/mountinfo")
            .ok()
            .and_then(|info| mount_type(&info, &folder))
            .is_some_and(|kind| network_type(&kind))
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else { return false };
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: a valid C string and a zeroed statfs for the kernel to fill.
        if unsafe { libc::statfs(path.as_ptr(), &mut stat) } != 0 {
            return false;
        }
        stat.f_flags & libc::MNT_LOCAL as u32 == 0
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::path::{Component, Prefix};
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDriveTypeW(root: *const u16) -> u32;
        }
        const DRIVE_REMOTE: u32 = 4;
        match folder.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    let root: Vec<u16> =
                        std::ffi::OsString::from(format!("{}:\\", letter as char)).encode_wide().chain([0]).collect();
                    // SAFETY: a NUL-terminated wide string.
                    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
                }
                _ => false,
            },
            _ => false,
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = folder;
        false
    }
}

/// The type of the file system `path` is on, from /proc/self/mountinfo (the
/// mount with the longest mount point above it; of mounts on the same point,
/// the last, which is on top: autofs then the disk it mounts).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn mount_type(info: &str, path: &Path) -> Option<String> {
    let unescape = |s: &str| s.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\");
    info.lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let point = PathBuf::from(unescape(left.split(' ').nth(4)?));
            let kind = right.split(' ').next()?.to_owned();
            path.starts_with(&point).then_some((point.as_os_str().len(), kind))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, kind)| kind)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn network_type(kind: &str) -> bool {
    const NETWORK: &[&str] =
        &["nfs", "nfs4", "cifs", "smb3", "smbfs", "9p", "afs", "ceph", "glusterfs", "davfs", "ncpfs", "lustre"];
    // FUSE: sshfs, rclone, GVfs and such; fuseblk is a local disk (NTFS).
    NETWORK.contains(&kind)
        || kind.strip_prefix("fuse.").is_some_and(|sub| {
            ["sshfs", "rclone", "gvfsd-fuse", "s3fs", "curlftpfs", "davfs2", "smbnetfs", "gcsfuse"].contains(&sub)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(dir: &Path, name: &str) -> PathBuf {
        dir.join(name)
    }

    fn sources(paths: &[&PathBuf]) -> Vec<MediaSource> {
        paths.iter().map(|p| MediaSource::File((*p).clone())).collect()
    }

    #[test]
    fn a_flattened_folder_takes_its_subfolders_files_in_path_order() {
        let dir = PathBuf::from("/media/show");
        let (a, b, c) = (file(&dir, "a.mkv"), dir.join("Day 1/b.mkv"), dir.join("Day 2/c.mkv"));
        let mut live = LiveFolder { path: dir.clone(), flatten: true, ..Default::default() };
        let scan = FolderScan { files: vec![a.clone(), b.clone(), c.clone()], folders: Vec::new() };
        assert_eq!(reconcile(&[], &mut live, &scan), Some(sources(&[&a, &b, &c])));
        // A file in a subfolder deleted, one added between: kept in order.
        let new = dir.join("Day 1/b2.mkv");
        let scan = FolderScan { files: vec![a.clone(), b.clone(), new.clone()], folders: Vec::new() };
        assert_eq!(reconcile(&sources(&[&a, &b, &c]), &mut live, &scan), Some(sources(&[&a, &b, &new])));
    }

    #[test]
    fn live_folder_adds_new_files_keeps_removed_ones_out_and_drops_deleted() {
        let dir = PathBuf::from("/media/show");
        let (a, b, c, d) = (file(&dir, "a.mkv"), file(&dir, "b.mkv"), file(&dir, "c.mkv"), file(&dir, "d10.mkv"));
        let other = PathBuf::from("/elsewhere/x.mp4");
        let mut live = LiveFolder { path: dir.clone(), ..Default::default() };
        // First read: everything, in name order.
        let scan = FolderScan { files: vec![a.clone(), b.clone(), c.clone()], folders: vec![] };
        let items = reconcile(&[], &mut live, &scan).unwrap();
        assert_eq!(items, sources(&[&a, &b, &c]));
        assert_eq!(live.seen.len(), 3);
        // The user removes b and adds a file from elsewhere; nothing changes on disk.
        let items = sources(&[&a, &c, &other]);
        assert_eq!(reconcile(&items, &mut live, &scan), None);
        assert_eq!(hidden(&items, &live), vec![b.clone()]);
        // A new file comes in at its place by name; c is deleted on disk.
        let d2 = file(&dir, "b2.mkv");
        let scan = FolderScan { files: vec![a.clone(), b.clone(), d2.clone(), d.clone()], folders: vec![] };
        let out = reconcile(&items, &mut live, &scan).unwrap();
        assert_eq!(out, sources(&[&a, &d2, &d, &other]));
        assert!(!live.seen.contains(&c));
        // Reordered by hand: new files go at the end.
        let items = sources(&[&d, &a, &d2, &other]);
        let e = file(&dir, "aa.mkv");
        let scan = FolderScan { files: vec![a.clone(), e.clone(), b.clone(), d2.clone(), d.clone()], folders: vec![] };
        let out = reconcile(&items, &mut live, &scan).unwrap();
        assert_eq!(out, sources(&[&d, &a, &d2, &other, &e]));
    }

    #[test]
    fn mount_types_tell_network_shares_from_local_disks() {
        let info = "\
22 1 0:21 / / rw - btrfs /dev/nvme0n1p3 rw
39 22 0:40 / /mnt/data rw - autofs systemd-1 rw
40 39 8:17 / /mnt/data rw - fuseblk /dev/sdb1 rw
41 22 0:50 / /mnt/nas rw - cifs //nas/share rw
42 41 0:51 / /mnt/nas/My\\040Videos rw - nfs4 nas:/v rw
43 22 0:52 / /home/u/remote rw - fuse.sshfs u@host: rw";
        let kind = |p: &str| mount_type(info, Path::new(p)).unwrap();
        assert_eq!(kind("/home/u/Videos"), "btrfs");
        assert_eq!(kind("/mnt/data/Concert"), "fuseblk");
        assert_eq!(kind("/mnt/nas/x"), "cifs");
        assert_eq!(kind("/mnt/nas/My Videos/a"), "nfs4");
        assert!(!network_type(&kind("/mnt/data/Concert")));
        assert!(network_type(&kind("/mnt/nas/x")));
        assert!(network_type(&kind("/home/u/remote/clips")));
        assert!(!network_type(&kind("/home/u/Videos")));
    }

    #[test]
    fn live_folder_scan_lists_media_and_folders_in_natural_order() {
        let root = std::env::temp_dir().join(format!("navp-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Day 10")).unwrap();
        std::fs::create_dir_all(root.join("Day 2")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        for name in ["clip10.mp4", "clip2.mp4", "notes.txt", ".clip.mp4"] {
            std::fs::write(root.join(name), b"").unwrap();
        }
        let scan = scan(&root).unwrap();
        let names =
            |v: &[PathBuf]| v.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(&scan.files), ["clip2.mp4", "clip10.mp4"]);
        assert_eq!(names(&scan.folders), ["Day 2", "Day 10"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
