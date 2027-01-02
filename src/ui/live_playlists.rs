//! Live playlists in the UI: making one from a folder, and keeping the playlist
//! playing in step with its folder (read again when it is entered and whenever
//! the folder changes while it plays). The folder is never written to.
use super::player::PlayerView;
use crate::engine::MediaSource;
use crate::playlist::collections::watch::FolderWatch;
use crate::playlist::collections::{LiveFolder, PlaylistId, PlaylistPlace};
use crate::playlist::live::{self, FolderScan};
use gpui::{Context, PathPromptOptions, Window};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How often the folder of the playlist playing is looked at, where the
/// system doesn't say when it changes (inotify, Linux), and on network shares
/// (where it doesn't hear of others' changes and each look is a round trip).
const LOCAL_EVERY: Duration = Duration::from_secs(5);
const NETWORK_EVERY: Duration = Duration::from_secs(30);
/// How deep subfolders become sub-playlists.
const MAX_DEPTH: usize = 12;

#[derive(Default)]
pub(super) struct LiveWatch {
    playlist: Option<PlaylistId>,
    stamp: Option<SystemTime>,
    checked: Option<Instant>,
    busy: bool,
    /// Say what the reading changed (F5).
    announce: bool,
    every: Option<Duration>,
    native: Option<crate::playlist::collections::watch::FolderWatch>,
}

/// A live folder as read: its own files and folders, and (when subfolders
/// count) each subfolder's, parents before children.
pub(super) struct LiveRead {
    stamp: Option<SystemTime>,
    pub(super) top: FolderScan,
    below: Vec<(PathBuf, FolderScan)>,
}

/// How a folder is linked.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Link {
    /// Its own files.
    Plain,
    /// Each subfolder a linked sub-playlist.
    Subfolders,
    /// Every file below it in one list.
    Flat,
}

pub(super) fn read_live(folder: &Path, subfolders: bool, flatten: bool) -> Option<LiveRead> {
    let stamp = live::changed_at(folder);
    let mut top = live::scan(folder).ok()?;
    let mut below = Vec::new();
    if subfolders || flatten {
        let mut seen: HashSet<PathBuf> = std::fs::canonicalize(folder).into_iter().collect();
        let mut queue: std::collections::VecDeque<(PathBuf, usize)> =
            top.folders.iter().map(|f| (f.clone(), 1)).collect();
        while let Some((dir, depth)) = queue.pop_front() {
            // A link back up would go round for ever.
            if !std::fs::canonicalize(&dir).is_ok_and(|real| seen.insert(real)) {
                continue;
            }
            let Ok(scan) = live::scan(&dir) else { continue };
            if depth < MAX_DEPTH {
                queue.extend(scan.folders.iter().map(|f| (f.clone(), depth + 1)));
            }
            below.push((dir, scan));
        }
    }
    if flatten {
        // One list, by path: each folder's files together, in name order.
        top.files.extend(below.drain(..).flat_map(|(_, scan)| scan.files));
        top.files.sort_by(|a, b| crate::playlist::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    }
    Some(LiveRead { stamp, top, below })
}

fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

impl PlayerView {
    /// "New Playlist from Folder…": a live playlist of the chosen folder.
    pub(super) fn prompt_live_playlist(&mut self, link: Link, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt_live_playlist_in(link, None, window, cx);
    }

    /// "New linked folder…", put in playlist `parent` (none: at the top).
    pub(super) fn prompt_live_playlist_in(
        &mut self,
        link: Link,
        parent: Option<PlaylistId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reject_pending_history_edit(cx) {
            return;
        }
        if !self.playlist_library.writable || self.playlist_library.collection_id().is_none() {
            return self.osd("Linked folders need a collection that can be written to", cx);
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Link Folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(folder) = paths.into_iter().next() else { return };
            let folder = std::path::absolute(&folder).unwrap_or(folder);
            let _ = this.update_in(cx, |v, window, cx| {
                let made = v.create_live_playlist(folder, link, parent.is_none(), window, cx);
                // Made at the top; then put in its playlist.
                if let Some(parent) = parent
                    && let Some(id) = made
                {
                    v.move_collection_playlist_into(id, Some(parent), cx);
                }
            });
        })
        .detach();
    }

    /// Linked folders of the folders dropped on the playlist header (the
    /// first one becomes the playlist playing). Files dropped with them are
    /// left out: they belong to no linked folder.
    pub(super) fn create_folder_playlists(
        &mut self,
        paths: &[PathBuf],
        link: Link,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.folder_drag = false;
        if self.reject_pending_history_edit(cx) {
            return;
        }
        if !self.playlist_library.writable || self.playlist_library.collection_id().is_none() {
            return self.osd("Linked folders need a collection that can be written to", cx);
        }
        let folders: Vec<PathBuf> =
            paths.iter().filter(|p| p.is_dir()).map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone())).collect();
        if folders.is_empty() {
            return self.osd("Drop a folder to link it", cx);
        }
        for (i, folder) in folders.into_iter().enumerate() {
            self.create_live_playlist(folder, link, i == 0, window, cx);
        }
    }

    fn create_live_playlist(
        &mut self,
        folder: PathBuf,
        link: Link,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PlaylistId> {
        let name = self.playlist_library.unique_playlist_name(&folder_name(&folder));
        let folder_of = folder.clone();
        let place = PlaylistPlace {
            live: Some(LiveFolder {
                path: folder,
                subfolders: link == Link::Subfolders,
                flatten: link == Link::Flat,
                ..Default::default()
            }),
            ..Default::default()
        };
        // Its items come in when it is read, as for any live playlist entered.
        match self.playlist_library.create_inactive(&name, place, Vec::new()) {
            Ok(id) => {
                self.collection_panel.invalidate_media_previews();
                self.offer_camera_folder(id, folder_of, window, cx);
                if activate {
                    self.activate_collection_playlist(id, window, cx);
                } else {
                    // Filled now, like one entered.
                    self.fill_folder_playlist(id, cx);
                }
                cx.notify();
                Some(id)
            }
            Err(err) => {
                self.osd(format!("Could not create the playlist - {err}"), cx);
                None
            }
        }
    }

    /// F5: reads the playing linked folder's folder now.
    pub(super) fn refresh_linked_folder(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.playlist_library.active_playlist_id() else { return };
        if self.playlist_library.playlist_place(id).and_then(|p| p.live.as_ref()).is_none() {
            return self.osd("This playlist isn't a linked folder", cx);
        }
        if self.live_watch.busy {
            return;
        }
        self.live_watch = LiveWatch::default();
        self.live_watch.announce = true;
        self.poll_live_playlist(cx);
    }

    /// Gives a linked folder that isn't playing its folder's files (it is
    /// empty: nothing of the user's to keep).
    fn fill_folder_playlist(&mut self, id: PlaylistId, cx: &mut Context<Self>) {
        let Some(live) = self.playlist_library.playlist_place(id).and_then(|p| p.live.clone()) else { return };
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let path = live.path.clone();
            let read = executor.spawn(async move { read_live(&path, live.subfolders, live.flatten) }).await;
            let _ = this.update(cx, |v, cx| {
                let Some(read) = read else { return };
                let Some(mut place) = v.playlist_library.playlist_place(id).cloned() else { return };
                let Some(live) = place.live.as_mut() else { return };
                let sources = live::reconcile(&[], live, &read.top).unwrap_or_default();
                let (subfolders, folder) = (live.subfolders, live.path.clone());
                let result = v.playlist_library.set_playlist_place(id, |p| *p = place).and_then(|_| {
                    if sources.is_empty() {
                        return Ok(());
                    }
                    v.playlist_library.add_inactive_recorded(id, sources, None).map(|_| ())
                });
                if let Err(err) = result {
                    v.osd(format!("Could not fill the linked folder - {err}"), cx);
                } else {
                    v.generate_folder_thumbnails(id, cx);
                }
                if subfolders {
                    v.add_subfolder_playlists(id, folder, read.below, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// From `tick`: reads the playing playlist's folder again when it was just
    /// entered or the folder changed since.
    pub(super) fn poll_live_playlist(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.playlist_library.active_playlist_id() else { return };
        let Some(folder) = self.playlist_library.playlist_place(id).and_then(|p| p.live.clone()) else {
            self.live_watch = LiveWatch::default();
            return;
        };
        let entered = self.live_watch.playlist != Some(id);
        if self.live_watch.busy || !self.playlist_library.writable {
            return;
        }
        let refresh = super::camera_folders::chosen_refresh(&self.settings);
        let watch = &mut self.live_watch;
        // The system's word that it changed reads it whatever its time says.
        let mut known = watch.stamp;
        if !entered {
            let due = match &watch.native {
                Some(native) if native.failed() => {
                    // Removed, moved or unmounted: looked at now and then from here on.
                    watch.native = None;
                    watch.every = Some(LOCAL_EVERY);
                    true
                }
                Some(native) => {
                    known = None;
                    native.take_changed()
                }
                None => watch.checked.is_none_or(|at| at.elapsed() >= watch.every.unwrap_or(LOCAL_EVERY)),
            };
            if !due {
                return;
            }
        } else {
            *watch = LiveWatch { playlist: Some(id), announce: watch.announce, ..Default::default() };
        }
        watch.checked = Some(Instant::now());
        watch.busy = true;
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let path = folder.path.clone();
            let (read, setup) = executor
                .spawn(async move {
                    // Watched from before it is read, so nothing in between is missed.
                    let setup = entered.then(|| {
                        let network = live::is_network(&path);
                        // The watch sees the folder's own entries only: a
                        // flattened one is looked at every few seconds.
                        let native = if network || folder.flatten { None } else { FolderWatch::new(&path) };
                        let every = match refresh {
                            Some(every) if folder.cameras => every,
                            _ if network => NETWORK_EVERY,
                            _ => LOCAL_EVERY,
                        };
                        (every, native)
                    });
                    // Flattened: a change in a subfolder leaves the folder's time.
                    if known.is_some() && !folder.flatten && live::changed_at(&path) == known {
                        return (None, setup);
                    }
                    (read_live(&path, folder.subfolders, folder.flatten), setup)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.live_watch.busy = false;
                if v.live_watch.playlist == Some(id)
                    && let Some((every, native)) = setup
                {
                    v.live_watch.every = Some(every);
                    v.live_watch.native = native;
                }
                let announce = std::mem::take(&mut v.live_watch.announce);
                if v.live_watch.playlist == Some(id) {
                    match read {
                        Some(read) => {
                            v.live_watch.stamp = read.stamp;
                            let before = v.playlist.items.len();
                            v.apply_live_read(id, read, cx);
                            if announce {
                                let after = v.playlist.items.len();
                                v.osd(format!("Linked folder read again: {after} item(s), was {before}"), cx);
                            }
                        }
                        None if announce => v.osd("The folder can't be read", cx),
                        None => {}
                    }
                }
            });
        })
        .detach();
    }

    fn apply_live_read(&mut self, id: PlaylistId, read: LiveRead, cx: &mut Context<Self>) {
        if self.playlist_library.active_playlist_id() != Some(id) || self.playlist_library.has_pending_remote_history()
        {
            return;
        }
        let Some(mut place) = self.playlist_library.playlist_place(id).cloned() else { return };
        let Some(live) = place.live.as_mut() else { return };
        let items: Vec<MediaSource> = self.playlist.items.iter().map(|item| item.source.clone()).collect();
        if let Some(out) = live::reconcile(&items, live, &read.top) {
            self.set_playlist_sources(&out, cx);
            // New files' pictures (those there already are kept).
            self.generate_folder_thumbnails(id, cx);
        }
        let subfolders = live.subfolders;
        let cameras = live.cameras;
        let folder = live.path.clone();
        if let Err(err) = self.playlist_library.set_playlist_place(id, |p| *p = place) {
            self.osd(format!("Could not update the playlist - {err}"), cx);
        }
        if cameras {
            self.keep_camera_sequence(id, folder.clone(), cx);
        }
        if subfolders {
            self.add_subfolder_playlists(id, folder, read.below, cx);
        }
        cx.notify();
    }

    /// Makes the playing playlist's items these, keeping the items that stay
    /// (and so their titles, thumbnails and the one playing).
    pub(super) fn set_playlist_sources(&mut self, out: &[MediaSource], cx: &mut Context<Self>) {
        self.invalidate_untracked_playlist_edit();
        let keep: HashSet<&MediaSource> = out.iter().collect();
        let removed: HashSet<u64> =
            self.playlist.items.iter().filter(|item| !keep.contains(&item.source)).map(|item| item.id).collect();
        self.playlist.remove_ids(&removed);
        for (index, source) in out.iter().enumerate() {
            if self.playlist.items.get(index).is_some_and(|item| &item.source == source) {
                continue;
            }
            self.playlist.insert(index, vec![source.clone()]);
        }
        self.clear_removed_playlist_selection(&removed, cx);
        self.probe_playlist(cx);
        let snapshot = self.playlist_snapshot();
        self.playlist_library.capture(snapshot, false, false);
        if let Err(err) = self.playlist_library.flush() {
            self.osd(format!("Could not save the playlist - {err}"), cx);
        }
        self.collection_panel.invalidate_media_previews();
    }

    /// A sub-playlist for each subfolder that has none yet. Those there are
    /// keep their items until they are entered; one whose folder went stays.
    fn add_subfolder_playlists(
        &mut self,
        top: PlaylistId,
        folder: PathBuf,
        below: Vec<(PathBuf, FolderScan)>,
        cx: &mut Context<Self>,
    ) {
        let mut playlist_of: HashMap<PathBuf, PlaylistId> = HashMap::from([(folder, top)]);
        let mut made = Vec::new();
        for (dir, scan) in below {
            let Some(parent) = dir.parent().and_then(|p| playlist_of.get(p)).copied() else { continue };
            let existing = self.playlist_library.playlist_children(Some(parent)).into_iter().find(|child| {
                self.playlist_library
                    .playlist_place(*child)
                    .and_then(|p| p.live.as_ref())
                    .is_some_and(|live| live.path == dir)
            });
            let id = match existing {
                Some(id) => id,
                None => {
                    let name = self.playlist_library.unique_playlist_name(&folder_name(&dir));
                    let sources: Vec<MediaSource> =
                        scan.files.iter().map(|path| crate::playlist::source_for_path(path)).collect();
                    let place = PlaylistPlace {
                        parent: Some(parent),
                        live: Some(LiveFolder {
                            path: dir.clone(),
                            subfolders: true,
                            flatten: false,
                            seen: scan.files,
                            generated: true,
                            cameras: false,
                        }),
                        play_children: None,
                        search: None,
                        play_modes: Default::default(),
                        sync_groups: Default::default(),
                        surveillance_system: false,
                    };
                    match self.playlist_library.create_inactive(&name, place, sources) {
                        Ok(id) => {
                            made.push(id);
                            id
                        }
                        Err(err) => {
                            self.osd(format!("Could not make a playlist for '{}' - {err}", dir.display()), cx);
                            return;
                        }
                    }
                }
            };
            playlist_of.insert(dir, id);
        }
        // Their pictures, so the collection panel shows them without each
        // being entered.
        for id in made {
            self.generate_folder_thumbnails(id, cx);
        }
        self.collection_panel.invalidate_media_previews();
    }

    /// Queues the playlist thumbnails of a linked folder's new playlist (it
    /// alone: those in it get theirs as they are made).
    fn generate_folder_thumbnails(&mut self, id: PlaylistId, cx: &mut Context<Self>) {
        let collection = self.playlist_library.collection_id();
        self.generate_inactive_playlist_assets_one(collection, id, false, true, true, cx);
    }

    /// The folder's files the user took out of the playing playlist.
    pub(super) fn live_hidden_files(&self) -> Vec<PathBuf> {
        let Some(id) = self.playlist_library.active_playlist_id() else { return Vec::new() };
        let Some(live) = self.playlist_library.playlist_place(id).and_then(|p| p.live.as_ref()) else {
            return Vec::new();
        };
        let items: Vec<MediaSource> = self.playlist.items.iter().map(|item| item.source.clone()).collect();
        live::hidden(&items, live)
    }

    /// Puts files the user took out back in the playlist, at their place by name.
    pub(super) fn restore_live_files(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(id) = self.playlist_library.active_playlist_id() else { return };
        let Some(mut place) = self.playlist_library.playlist_place(id).cloned() else { return };
        let Some(live) = place.live.as_mut() else { return };
        // Forgetting them makes them new to the next reading.
        let back: HashSet<PathBuf> = files.into_iter().collect();
        live.seen.retain(|path| !back.contains(path));
        let path = live.path.clone();
        if let Err(err) = self.playlist_library.set_playlist_place(id, |p| *p = place) {
            return self.osd(format!("Could not update the playlist - {err}"), cx);
        }
        let read = read_live(&path, false, false);
        if let Some(read) = read {
            self.live_watch.stamp = read.stamp;
            self.apply_live_read(id, read, cx);
        }
    }

    /// Stops following the folder: the playlist keeps its items as they are.
    pub(super) fn stop_following_folder(&mut self, id: PlaylistId, cx: &mut Context<Self>) {
        if let Err(err) = self.playlist_library.set_playlist_place(id, |p| p.live = None) {
            self.osd(format!("Could not update the playlist - {err}"), cx);
        }
        self.live_watch = LiveWatch::default();
        cx.notify();
    }

    pub(super) fn set_live_link(&mut self, id: PlaylistId, link: Link, cx: &mut Context<Self>) {
        let result = self.playlist_library.set_playlist_place(id, |p| {
            if let Some(live) = &mut p.live {
                live.subfolders = link == Link::Subfolders;
                live.flatten = link == Link::Flat;
            }
        });
        if let Err(err) = result {
            self.osd(format!("Could not update the playlist - {err}"), cx);
        }
        // Read again now.
        self.live_watch = LiveWatch::default();
        cx.notify();
    }

    /// "New linked folder…" entries.
    pub(super) fn new_live_menu(&self, writable: bool) -> Vec<super::menu::MenuItem> {
        use super::menu::MenuItem as M;
        let can = writable && self.playlist_library.collection_id().is_some();
        vec![
            M::action("New linked folder…", |this, w, cx| this.prompt_live_playlist(Link::Plain, w, cx))
                .icon(super::super::icons::Icon::LinkedFolder)
                .enabled(can),
            M::action("New linked folder with subfolders…", |this, w, cx| {
                this.prompt_live_playlist(Link::Subfolders, w, cx)
            })
            .enabled(can),
            M::action("New linked folder with flattened subfolders…", |this, w, cx| {
                this.prompt_live_playlist(Link::Flat, w, cx)
            })
            .enabled(can),
        ]
    }

    /// The playing playlist's folder entries: new ones, and those of its folder.
    pub(super) fn live_folder_menu(&self, writable: bool) -> Vec<super::menu::MenuItem> {
        use super::menu::MenuItem as M;
        let mut items = self.new_live_menu(writable);
        let Some(id) = self.playlist_library.active_playlist_id() else { return items };
        items.push(self.play_children_menu(id));
        items.push(self.search_reach_menu(id));
        items.extend(self.surveillance_system_menu(id));
        let Some(live) = self.playlist_library.playlist_place(id).and_then(|p| p.live.clone()) else {
            return items;
        };
        items.push(M::Header(format!("LINKED FOLDER · {}", folder_name(&live.path)).into()));
        items.push(
            M::action("Refresh from disk", |this, _, cx| this.refresh_linked_folder(cx))
                .icon(super::super::icons::Icon::Reset)
                .shortcut_of(&super::actions::RefreshLinkedFolder),
        );
        let hidden = self.live_hidden_files();
        let mut back: Vec<M> = hidden
            .iter()
            .map(|path| {
                let one = vec![path.clone()];
                M::action(folder_name(path), move |this, _, cx| this.restore_live_files(one.clone(), cx))
            })
            .collect();
        if back.len() > 1 {
            let all = hidden.clone();
            back.insert(0, M::action("All of them", move |this, _, cx| this.restore_live_files(all.clone(), cx)));
        }
        items.push(
            M::submenu(format!("Removed items ({})", hidden.len()), back).enabled(writable && !hidden.is_empty()),
        );
        let hide = self.settings.hide_empty_folders;
        items.push(
            M::action("Hide empty folders", move |this, _, cx| {
                this.settings.hide_empty_folders = !hide;
                this.settings.save();
                cx.notify();
            })
            .checked(hide),
        );
        let cameras = live.cameras;
        items.push(
            M::action("Surveillance cameras: one sequence by time", move |this, _, cx| {
                this.set_camera_folder(id, !cameras, cx)
            })
            .icon(super::super::icons::Icon::SurveillanceCamera)
            .checked(cameras)
            .enabled(writable),
        );
        let on = live.subfolders;
        let flat = live.flatten;
        items.push(
            M::action("Subfolders as sub-playlists", move |this, _, cx| {
                this.set_live_link(id, if on { Link::Plain } else { Link::Subfolders }, cx)
            })
            .checked(on)
            .enabled(writable),
        );
        items.push(
            M::action("Subfolders flattened into this list", move |this, _, cx| {
                this.set_live_link(id, if flat { Link::Plain } else { Link::Flat }, cx)
            })
            .checked(flat)
            .enabled(writable),
        );
        items.push(
            M::action("Unlink (keep the items)", move |this, _, cx| this.stop_following_folder(id, cx))
                .enabled(writable),
        );
        items
    }

    /// At the end of the playing playlist: goes on into the next sub-playlist
    /// when its setting says so. False if nothing follows.
    pub(super) fn play_next_playlist(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.playlist_library.active_playlist_id() else { return false };
        let library = &self.playlist_library;
        let next = library.next_playlist_to_play(id, self.settings.play_sub_playlists, |p| {
            library.playlist_browse_snapshot(p).is_some_and(|s| !s.sources.is_empty())
        });
        let Some(next) = next else { return false };
        let Some(index) = self.playlist_library.playlist_index(next) else { return false };
        self.switch_playlist_workspace(index, window, cx);
        if self.playlist_library.active_playlist_id() != Some(next) || self.playlist.items.is_empty() {
            return false;
        }
        let name = self.playlist_library.name().to_owned();
        self.play_index(0, window, cx);
        self.osd(format!("Playlist '{name}'"), cx);
        true
    }

    /// The playlist menu's choice of how far wider item searches reach into
    /// it (`SearchReach`): as the playlist above it, or its own.
    pub(super) fn search_reach_menu(&self, id: PlaylistId) -> super::menu::MenuItem {
        use super::menu::MenuItem as M;
        use crate::playlist::collections::SearchReach;
        let own = self.playlist_library.playlist_place(id).and_then(|p| p.search);
        let parents = self.playlist_library.playlist_parents();
        let (inherited, from) = match parents.get(&id) {
            Some(&up) => self.playlist_library.search_reach_from(up),
            None => (SearchReach::Everywhere, None),
        };
        let set = move |value: Option<SearchReach>| {
            move |this: &mut PlayerView, _: &mut Window, cx: &mut Context<PlayerView>| {
                if let Err(err) = this.playlist_library.set_playlist_place(id, |p| p.search = value) {
                    this.osd(format!("Could not update the playlist - {err}"), cx);
                }
                this.all_search.key = None;
                cx.notify();
            }
        };
        let mut items = Vec::new();
        if let Some(from) = from.and_then(|p| self.playlist_library.playlist_browse_name(p)) {
            items.push(
                M::action(format!("As \u{201c}{from}\u{201d} ({})", inherited.label().to_lowercase()), set(None))
                    .checked(own.is_none()),
            );
        }
        let none_set = own.is_none() && from.is_none();
        for reach in [SearchReach::Everywhere, SearchReach::ThisCollection, SearchReach::LeftOut] {
            let on = own == Some(reach) || (none_set && reach == SearchReach::Everywhere);
            items.push(M::action(reach.label(), set(Some(reach))).checked(on));
        }
        M::submenu("In wider search", items).enabled(self.playlist_library.writable)
    }

    /// The playlist menu's choice of playing on into sub-playlists.
    pub(super) fn play_children_menu(&self, id: PlaylistId) -> super::menu::MenuItem {
        use super::menu::MenuItem as M;
        let place = self.playlist_library.playlist_place(id);
        let own = place.and_then(|p| p.play_children);
        let default = self.settings.play_sub_playlists;
        let parents = self.playlist_library.playlist_parents();
        let (inherited, from) = match parents.get(&id) {
            Some(&up) => self.playlist_library.play_children_from(up, default),
            None => (default, None),
        };
        let from = from
            .and_then(|p| self.playlist_library.playlist_browse_name(p))
            .map_or_else(|| "Preferences".to_owned(), |name| format!("\u{201c}{name}\u{201d}"));
        let on_off = |on: bool| if on { "on" } else { "off" };
        let set = move |value: Option<bool>| {
            move |this: &mut PlayerView, _: &mut Window, cx: &mut Context<PlayerView>| {
                if let Err(err) = this.playlist_library.set_playlist_place(id, |p| p.play_children = value) {
                    this.osd(format!("Could not update the playlist - {err}"), cx);
                }
                cx.notify();
            }
        };
        M::submenu(
            "Play on into sub-playlists",
            vec![
                M::action(format!("As {from} ({})", on_off(inherited)), set(None)).checked(own.is_none()),
                M::action("On", set(Some(true))).checked(own == Some(true)),
                M::action("Off", set(Some(false))).checked(own == Some(false)),
            ],
        )
        .enabled(self.playlist_library.writable)
    }

    /// The playlist header while folders are dragged over the playlist: two
    /// places to drop them for linked folders (anywhere else adds their
    /// files, as before).
    pub(super) fn folder_drop_header(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        use gpui::{ExternalPaths, InteractiveElement, IntoElement, ParentElement, Styled, div, px};
        let t = self.theme;
        let target = |id: &'static str, label: &'static str, link: Link| {
            div()
                .id(id)
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .gap_1()
                .rounded(px(5.))
                .border_1()
                .border_dashed()
                .border_color(t.accent)
                .text_size(px(12.))
                .child(super::widgets::icon(super::super::icons::Icon::LinkedFolder, px(14.), t.accent))
                .child(label)
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(t.accent_soft))
                .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                    let paths = paths.paths().to_vec();
                    this.create_folder_playlists(&paths, link, window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }))
        };
        div()
            .flex()
            .gap_1()
            .px_2()
            .py_1()
            .h(px(40.))
            .border_b_1()
            .border_color(t.chrome_border)
            .child(target("folder-drop-new", "New linked folder", Link::Plain))
            .child(target("folder-drop-subfolders", "… with subfolders", Link::Subfolders))
            .child(target("folder-drop-flat", "… with flattened subfolders", Link::Flat))
            .into_any_element()
    }
}
