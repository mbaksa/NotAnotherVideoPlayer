//! The playlist in a window of its own (Settings::playlist_in_window).
//!
//! The window's view only asks `PlayerView` to draw the playlist region in
//! it: one state, one set of handlers, in two windows. Keys pressed there
//! that aren't the playlist's go on to the player window. A menu or a
//! playlist's dialog opens in the window it was asked for from.

use super::dialogs::Dialog;
use super::player::PlayerView;
use crate::app_name::APP_DISPLAY_NAME;
use gpui::Focusable;
use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, Context, IntoElement, MouseButton, MouseMoveEvent, Render, Subscription, TitlebarOptions,
    WeakEntity, Window, WindowBounds, WindowDecorations, WindowHandle, WindowOptions, div, px, size,
};

/// Its default size.
const SIZE: (f32, f32) = (380., 640.);
/// The smallest it can be made.
const MIN: (f32, f32) = (240., 200.);
/// A newly opened window's size is not kept for this long: until the
/// compositor has settled it, it may be one it passes through.
const SETTLED: std::time::Duration = std::time::Duration::from_secs(2);

/// The windows of the player: which one input came from, and where the
/// menu and the dialog show.
pub struct Windows {
    pub main: AnyWindowHandle,
    pub playlist: Option<WindowHandle<PlaylistWindow>>,
    /// The control bar's own window (`controls_window.rs`).
    pub controls: Option<WindowHandle<super::controls_window::ControlsWindow>>,
    pub controls_opening: bool,
    pub controls_opened_at: Option<std::time::Instant>,
    pub controls_closing: bool,
    /// The height the controls' window was last made to fit the bar
    /// (none once the user sized it).
    pub controls_fitted: Option<f32>,
    /// The scopes' own window (`scopes_window.rs`).
    pub scopes: Option<AnyWindowHandle>,
    pub scopes_opening: bool,
    pub scopes_closing: bool,
    /// Asked to open (it opens after the render that asks).
    opening: bool,
    /// When it opened: its size is kept only once it has settled (see
    /// `SETTLED`).
    opened_at: Option<std::time::Instant>,
    /// The size it was opened at, and how often it was asked again: a size
    /// asked for before the compositor's first configure can be lost
    /// (Wayland), and it opened at a small size of its own at times.
    requested: Option<((f32, f32), u8)>,
    /// It is being closed (by NAVP, or NAVP is quitting): its size is no
    /// longer its own (the compositor may squash it on the way out).
    pub closing: bool,
    /// Where the last click or key went.
    pub input: Option<AnyWindowHandle>,
    menu: Option<AnyWindowHandle>,
    dialog: Option<AnyWindowHandle>,
}

impl Windows {
    pub fn new(main: AnyWindowHandle) -> Self {
        Self {
            main,
            playlist: None,
            controls: None,
            controls_opening: false,
            controls_opened_at: None,
            controls_closing: false,
            controls_fitted: None,
            scopes: None,
            scopes_opening: false,
            scopes_closing: false,
            opening: false,
            opened_at: None,
            requested: None,
            closing: false,
            input: None,
            menu: None,
            dialog: None,
        }
    }

    fn playlist_handle(&self) -> Option<AnyWindowHandle> {
        self.playlist.map(|h| h.into())
    }

    fn controls_handle(&self) -> Option<AnyWindowHandle> {
        self.controls.map(|h| h.into())
    }
}

fn same(a: Option<AnyWindowHandle>, b: AnyWindowHandle) -> bool {
    a.is_some_and(|a| a.window_id() == b.window_id())
}

/// The playlist's window: everything in it comes from the player view.
pub struct PlaylistWindow {
    player: WeakEntity<PlayerView>,
    _subscriptions: Vec<Subscription>,
}

impl Render for PlaylistWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.player.upgrade() {
            Some(p) => p.update(cx, |p, cx| p.render_playlist_window(window, cx)),
            None => div().into_any_element(),
        }
    }
}

impl Dialog {
    /// A dialog of the playlist or the collection: shown in the playlist's
    /// window when asked for there.
    fn of_the_playlist(&self) -> bool {
        matches!(
            self,
            Dialog::NamePlaylist(_)
                | Dialog::RenameInactivePlaylist(_)
                | Dialog::NewCollection
                | Dialog::PromoteCollection
                | Dialog::RenameCollection
                | Dialog::CollectionThumbnailQuality
                | Dialog::CollectionImportRules(_)
                | Dialog::PlaylistImportRules(..)
                | Dialog::PlaylistThumbnailQuality(..)
                | Dialog::DeleteCollection
                | Dialog::SwitchCollectionDrafts(..)
                | Dialog::EditPlaylistItemTitle(_)
                | Dialog::RenameFile(_)
                | Dialog::SyncGroupName
                | Dialog::DuplicatePlaylist
                | Dialog::DuplicateInactivePlaylist(..)
                | Dialog::DeletePlaylist
                | Dialog::DeleteInactivePlaylist(..)
                | Dialog::RecycleBin
                | Dialog::ResolveSourceMove(..)
                | Dialog::ResolveDestinationMove(..)
        )
    }
}

impl PlayerView {
    /// Whether the playlist shows in a window of its own.
    pub(super) fn playlist_detached(&self) -> bool {
        self.settings.playlist_in_window
    }

    /// Turns the playlist's own window on or off. Either way the playlist
    /// shows afterwards.
    pub(super) fn toggle_playlist_window(&mut self, cx: &mut Context<Self>) {
        self.settings.playlist_in_window = !self.settings.playlist_in_window;
        self.show_playlist = true;
        self.settings.set_playlist_visibility(false, true);
        self.playlist_autohide_open = false;
        self.playlist_previews.hover = None;
        self.playlist_hovered = None;
        if !self.settings.playlist_in_window {
            self.close_playlist_window(cx);
        }
        self.settings.save();
        cx.notify();
    }

    /// Opens or closes the playlist's window as the settings ask: called
    /// at each render of the player window.
    pub(super) fn sync_playlist_window(&mut self, cx: &mut Context<Self>) {
        // Closed by its window manager, or never opened.
        if let Some(h) = self.windows.playlist
            && !cx.windows().iter().any(|w| w.window_id() == h.window_id())
        {
            self.windows.playlist = None;
        }
        let wanted = self.playlist_detached() && self.show_playlist && !self.hidden_to_tray;
        if !wanted {
            self.close_playlist_window(cx);
            return;
        }
        if self.windows.playlist.is_some() || self.windows.opening {
            return;
        }
        self.windows.opening = true;
        let me = cx.entity().downgrade();
        // A size at the very least is the system's, not the user's (see
        // `restore_size`): one kept before that was known gives way.
        let (w, h) = self.settings.playlist_window_size.filter(|size| !at_least(*size)).unwrap_or(SIZE);
        log::debug!("playlist window: opening at {w}×{h} (kept {:?})", self.settings.playlist_window_size);
        self.windows.requested = Some(((w.max(MIN.0), h.max(MIN.1)), 0));
        let places = self.settings.window_places.clone();
        let playlist_focus = self.playlist_focus.clone();
        let collection_focus = self.collection_panel.focus.clone();
        let browse_focus = self.collection_panel.browse.focus.clone();
        // Not now: opening draws the window, which asks this view, which is
        // busy rendering.
        cx.defer(move |cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(super::window_places::bounds_for(
                    "playlist",
                    size(px(w.max(MIN.0)), px(h.max(MIN.1))),
                    &places,
                    cx,
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some(format!("Playlist – {APP_DISPLAY_NAME}").into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                app_id: Some(crate::app_name::APP_ID.to_string()),
                window_min_size: Some(size(px(MIN.0), px(MIN.1))),
                window_decorations: Some(WindowDecorations::Server),
                session_name: Some("playlist".into()),
                focus: true,
                show: true,
                ..Default::default()
            };
            let player = me.clone();
            let opened = cx.open_window(options, move |window, cx| {
                cx.new(|cx| {
                    let mut subs = Vec::new();
                    for handle in [&playlist_focus, &collection_focus, &browse_focus] {
                        subs.push(cx.on_focus(handle, window, |_, _, cx| cx.notify()));
                        subs.push(cx.on_blur(handle, window, |_, _, cx| cx.notify()));
                    }
                    if let Some(p) = player.upgrade() {
                        subs.push(cx.observe(&p, |_, _, cx| cx.notify()));
                    }
                    let closing = player.clone();
                    window.on_window_should_close(cx, move |window, cx| {
                        let size = restore_size(window);
                        let _ = closing.update(cx, |v, cx| {
                            // Closing it hides the playlist; showing it again opens it.
                            if let Some(size) = size.filter(|_| v.playlist_window_settled()) {
                                v.keep_playlist_window_size(size, "closed");
                            }
                            v.show_playlist = false;
                            v.settings.set_playlist_visibility(false, false);
                            v.windows.playlist = None;
                            v.settings.save();
                            cx.notify();
                        });
                        true
                    });
                    window.focus(&playlist_focus);
                    PlaylistWindow { player: player.clone(), _subscriptions: subs }
                })
            });
            let _ = me.update(cx, |v, cx| {
                v.windows.opening = false;
                match opened {
                    Ok(handle) => {
                        v.windows.playlist = Some(handle);
                        v.windows.opened_at = Some(std::time::Instant::now());
                        v.windows.closing = false;
                    }
                    Err(e) => {
                        log::warn!("could not open the playlist's window: {e:#}");
                        v.settings.playlist_in_window = false;
                    }
                }
                cx.notify();
            });
        });
    }

    /// Whether the playlist's window has been open long enough for its size to
    /// be its own (see `SETTLED`).
    fn playlist_window_settled(&self) -> bool {
        !self.windows.closing && self.windows.opened_at.is_some_and(|at| at.elapsed() >= SETTLED)
    }

    /// Keeps the playlist window's size for next time (saved with the
    /// settings), saying so in the log when it changes.
    fn keep_playlist_window_size(&mut self, size: (f32, f32), why: &str) {
        if self.settings.playlist_window_size != Some(size) {
            log::debug!("playlist window: size {:?} → {size:?} ({why})", self.settings.playlist_window_size);
            self.settings.playlist_window_size = Some(size);
        }
    }

    /// Closes the playlist's window, if open (its size is kept at each of
    /// its renders). Afterwards: asked from that window itself (its button),
    /// it is busy handling the click, and can't be closed now.
    pub(super) fn close_playlist_window(&mut self, cx: &mut App) {
        let Some(handle) = self.windows.playlist.take() else { return };
        self.windows.closing = true;
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }

    /// `overlays_in` for another of the player's windows.
    pub(super) fn overlays_in_window(&mut self, here: AnyWindowHandle) -> (bool, bool) {
        self.overlays_in(here)
    }

    /// Whether the menu and the dialog show in `here` (and which of them).
    fn overlays_in(&mut self, here: AnyWindowHandle) -> (bool, bool) {
        let w = &mut self.windows;
        let playlist = w.playlist_handle();
        let controls = w.controls_handle();
        // Where they were asked for from, while that window is open (a
        // dialog of the controls' window shows in the player's).
        let main = w.main;
        let input = w.input.filter(|i| playlist.is_some_and(|p| p.window_id() == i.window_id())).unwrap_or(main);
        let menu_input = w
            .input
            .filter(|i| [playlist, controls].iter().flatten().any(|p| p.window_id() == i.window_id()))
            .unwrap_or(main);
        match self.menu {
            None => w.menu = None,
            Some(_) if w.menu.is_none() => w.menu = Some(menu_input),
            _ => {}
        }
        match self.dialog {
            None => w.dialog = None,
            Some(d) if w.dialog.is_none() => w.dialog = Some(if d.of_the_playlist() { input } else { main }),
            _ => {}
        }
        // A window since closed: back to the player's.
        let open = |h: Option<AnyWindowHandle>| match h {
            Some(h)
                if h.window_id() != main.window_id()
                    && ![playlist, controls].iter().flatten().any(|p| p.window_id() == h.window_id()) =>
            {
                Some(main)
            }
            h => h,
        };
        w.menu = open(w.menu);
        w.dialog = open(w.dialog);
        (same(w.menu, here), same(w.dialog, here))
    }

    /// Sets the player window's title, also when `window` is the
    /// playlist's (an item played from there).
    pub(super) fn set_player_title(&self, title: &str, window: &mut Window, cx: &mut App) {
        let main = self.windows.main;
        if window.window_handle().window_id() == main.window_id() {
            window.set_window_title(title);
            return;
        }
        let title = title.to_string();
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, _| window.set_window_title(&title));
        });
    }

    /// Whether the menu and the dialog show in the player's window.
    pub(super) fn overlays_in_main(&mut self) -> (bool, bool) {
        let main = self.windows.main;
        self.overlays_in(main)
    }

    /// Keys that are the playlist's own (anything else pressed in its
    /// window goes on to the player's).
    pub(super) fn playlist_action(name: &str) -> bool {
        (name.starts_with("Playlist") && name != "PlaylistFocusPlayer")
            || name.starts_with("Combo")
            || name.starts_with("Collection")
            || name == "CloseOverlay"
    }

    /// The playlist's window.
    pub(super) fn render_playlist_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let here = window.window_handle();
        let s = window.viewport_size();
        if let Some(size) = restore_size(window).filter(|_| self.playlist_window_settled()) {
            self.keep_playlist_window_size(size, "resized");
        }
        // Not yet settled and much smaller than asked: the size was lost
        // (Wayland, before the first configure); asked again, a few times.
        if !self.playlist_window_settled()
            && let Some(((w, h), tries)) = self.windows.requested
            && tries < 3
            && (f32::from(s.width) < w * 0.8 || f32::from(s.height) < h * 0.8)
        {
            log::debug!("playlist window: {}×{} is not the {w}×{h} asked for; asking again", s.width, s.height);
            self.windows.requested = Some(((w, h), tries + 1));
            window.resize(size(px(w), px(h)));
        }
        let (menu_here, dialog_here) = self.overlays_in(here);
        let overlay_open = menu_here || dialog_here;
        let width = f32::from(s.width);
        let playlist_filter_focused = self.playlist_filter_open
            && self.inputs.get("playlist_filter").is_some_and(|input| input.focus_handle(cx).is_focused(window));
        let playlist_focused = self.playlist_focus.is_focused(window);
        let browse_focused = self.browse_keyboard_focused(window, cx);
        let collection_focused = self.collection_panel.open && self.collection_panel.focus.is_focused(window);
        let collection_filter_focused = self.collection_panel.open && self.collection_filter_focused(window, cx);
        let context = if overlay_open {
            if self.menu.as_ref().is_some_and(|menu| menu.playlist_switch.is_some()) {
                "Overlay SearchCombo"
            } else {
                "Overlay"
            }
        } else if collection_filter_focused {
            "EditingCollectionText"
        } else if browse_focused {
            "BrowsingPlaylist"
        } else if collection_focused {
            if self.browsed_playlist_id().is_some() {
                "CollectionBrowser BrowsingPlaylist"
            } else {
                "Player CollectionBrowser"
            }
        } else if playlist_filter_focused {
            "EditingText"
        } else if playlist_focused {
            "Player Playlist PlaylistVisible"
        } else {
            "Player PlaylistVisible"
        };

        // Before the playlist, which clears and measures its rows again.
        let side_card = self.side_card(super::side_card::Place::PlaylistWindow, window, cx);
        // The collection panel beside the playlist, which takes the rest.
        let mut row = div().flex_1().min_h_0().flex();
        let mut rest = width;
        if self.collection_panel.open {
            rest -= self.collection_panel_width_in(width);
            row = row.child(self.render_collection_panel(window, cx));
        }
        let browsed = self.browsed_playlist_id().and_then(|id| self.render_browsed_playlist(id, window, cx));
        if let Some(browsed) = browsed {
            row = row.child(browsed);
        } else if self.playlist_shown() {
            if self.browsed_playlist_id().is_none() {
                self.collection_panel.browse.hide();
            }
            self.playlist_fill = Some(rest.max(120.));
            let panel = self.playlist_panel(window, cx);
            self.playlist_fill = None;
            row = row.child(div().flex_1().min_w_0().flex().flex_col().min_h_0().child(panel));
        }

        let mut root = div()
            .id("playlist-window")
            .key_context(context)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(t.surface)
            .text_color(t.text)
            .text_size(px(13.))
            .font_family(".SystemUIFont")
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if this.validate_collection_scrub(window, cx) {
                    cx.notify();
                }
                this.playlist_previews.pointer = Some(ev.position);
                // The player's tick can't read the pointer here.
                if this.update_playlist_bitrate(window, cx) {
                    cx.notify();
                }
                if this.cache_badges.audio_hover.as_ref().is_some_and(|h| !h.bounds.contains(&ev.position)) {
                    this.cache_badges.audio_hover = None;
                    cx.notify();
                }
                if this.menu.is_none()
                    && this.playlist_previews.hover.as_ref().is_some_and(|h| !h.bounds.contains(&ev.position))
                {
                    this.playlist_previews.hover = None;
                    this.refresh_playlist_hover(cx);
                    cx.notify();
                }
                if this.update_playlist_pan(ev, cx) {
                    cx.stop_propagation();
                    return;
                }
                this.handle_drag_move(ev, window, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.finish_playlist_pan(MouseButton::Left, window, cx);
                    this.playlist_dragging = false;
                    this.pl_drop = None;
                    this.end_drag(window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, _, window, cx| {
                    this.finish_playlist_pan(MouseButton::Middle, window, cx);
                }),
            )
            .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                if !*hovered {
                    this.playlist_previews.pointer = None;
                    let had = this.validate_collection_scrub(window, cx)
                        | this.playlist_previews.hover.take().is_some()
                        | this.cache_badges.audio_hover.take().is_some()
                        | this.playlist_bitrate.update(None);
                    if had {
                        this.refresh_playlist_hover(cx);
                        cx.notify();
                    }
                }
            }))
            .child(self.input_tracker(cx))
            .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, window, cx| {
                this.dropping = false;
                let p = paths.paths().to_vec();
                this.open_paths(p, window, cx);
            }));
        root = self.register_actions_in(root, Some(self.windows.main), cx);
        root = root.child(row);
        if let Some(card) = side_card {
            root = root.child(card);
        }
        if self.collection_panel.open
            && let Some(preview) = self.collection_scrub_popup(window, cx)
        {
            root = root.child(preview);
        }
        if menu_here && let Some(m) = self.render_menu(window, cx) {
            root = root.child(m);
        }
        if dialog_here {
            if let Some(d) = self.render_dialog(window, cx) {
                root = root.child(d);
            }
            if let Some(preview) = self.trash_hover_popup() {
                root = root.child(preview);
            }
        }
        if let Some(shield) = self.drag_shield(window, cx) {
            root = root.child(shield);
        }
        root.capture_key_up(cx.listener(|this, ev: &gpui::KeyUpEvent, _, cx| this.shuttle_key_up(ev, cx)))
            .into_any_element()
    }

    /// While a panel's or bar's edge is dragged (`Drag::shield`), a layer
    /// over the whole window that takes the pointer: its cursor holds, and
    /// nothing under it hovers or sets its own until the button is let go.
    pub(super) fn drag_shield(&self, window: &Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let cursor = self.drag.as_ref()?.shield?;
        // Only in the window the drag started in.
        let here = window.window_handle();
        if self.windows.input.is_some_and(|w| w.window_id() != here.window_id()) {
            return None;
        }
        Some(
            div()
                .id("drag-shield")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .cursor(cursor)
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                    this.handle_drag_move(ev, window, cx);
                    cx.stop_propagation();
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.end_drag(window, cx);
                        cx.notify();
                    }),
                )
                .into_any_element(),
        )
    }

    /// Notes which window each click and key goes to (see [`Windows`]).
    pub(super) fn input_tracker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        gpui::canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let down = weak.clone();
                window.on_mouse_event(move |_: &gpui::MouseDownEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Capture {
                        let here = window.window_handle();
                        let _ = down.update(cx, |this, cx| {
                            this.windows.input = Some(here);
                            // A click in another window than the open menu's
                            // closes it, like a click beside it: a menu this
                            // click opens then shows here, not over there.
                            if this.menu.is_some()
                                && this.windows.menu.is_some_and(|m| m.window_id() != here.window_id())
                            {
                                this.close_menu(cx);
                                this.windows.menu = None;
                            }
                        });
                    }
                });
                let key = weak.clone();
                window.on_key_event(move |_: &gpui::KeyDownEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Capture {
                        let here = window.window_handle();
                        let _ = key.update(cx, |this, _| this.windows.input = Some(here));
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }
}

/// The size the playlist's window has when neither maximized nor full
/// screen: what it opens at next time. Not a maximized window's size, none
/// before the window has one (it opens at the size asked for anyway), and
/// not its very least (`at_least`).
fn restore_size(window: &Window) -> Option<(f32, f32)> {
    let size = match window.window_bounds() {
        WindowBounds::Windowed(b) | WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => b.size,
    };
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    (w >= MIN.0 && h >= MIN.1 && !at_least((w, h))).then_some((w, h))
}

/// Whether `size` is the window's very least: not one the user chooses
/// (dragged that small exactly), but one the window is held at when the
/// compositor asks for less (an empty or tiny configure). Kept, every later
/// opening was that small.
fn at_least((w, h): (f32, f32)) -> bool {
    w <= MIN.0 + 1. && h <= MIN.1 + 1.
}
