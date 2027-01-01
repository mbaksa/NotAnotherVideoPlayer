//! The control bar in a window of its own (`Settings::controls_in_window`):
//! the picture on one screen, the controls (and a sequence's timeline) on
//! another. As with the playlist's window, the view only asks `PlayerView`
//! to draw the bar there; keys pressed there go on to the player window,
//! and a menu opened from the bar shows where it was asked for.

use super::player::PlayerView;
use crate::app_name::APP_DISPLAY_NAME;
use gpui::prelude::*;
use gpui::{
    App, Context, IntoElement, MouseButton, MouseMoveEvent, Render, Subscription, TitlebarOptions, WeakEntity, Window,
    WindowBounds, WindowDecorations, WindowOptions, div, px, size,
};

/// Its default size (a sequence's timeline makes it taller).
const SIZE: (f32, f32) = (1100., 110.);
const SEQUENCE_SIZE: (f32, f32) = (1400., 420.);
/// The smallest it can be made.
const MIN: (f32, f32) = (420., 70.);
/// A newly opened window's size is kept only once the compositor has
/// settled it.
const SETTLED: std::time::Duration = std::time::Duration::from_secs(2);

pub struct ControlsWindow {
    player: WeakEntity<PlayerView>,
    _subscriptions: Vec<Subscription>,
}

impl Render for ControlsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.player.upgrade() {
            Some(p) => p.update(cx, |p, cx| p.render_controls_root(window, cx)),
            None => div().into_any_element(),
        }
    }
}

/// The bar in its window, a view of its own drawn cached (as the player
/// window's chrome): it is laid out again only when the player view
/// notifies, not with each of the level meter's frames.
pub struct ControlsChrome {
    player: WeakEntity<PlayerView>,
}

impl Render for ControlsChrome {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.player.upgrade() {
            Some(p) => p.update(cx, |p, cx| p.render_controls_window(window, cx)),
            None => div().into_any_element(),
        }
    }
}

impl PlayerView {
    /// Whether the control bar shows in a window of its own.
    pub(super) fn controls_detached(&self) -> bool {
        self.settings.controls_in_window
    }

    /// Moves the control bar into a window of its own, or back.
    pub(super) fn toggle_controls_window(&mut self, cx: &mut Context<Self>) {
        self.settings.controls_in_window = !self.settings.controls_in_window;
        if !self.settings.controls_in_window {
            self.close_controls_window(cx);
        }
        self.settings.save();
        cx.notify();
    }

    /// Opens or closes the control bar's window as the settings ask:
    /// called at each render of the player window.
    pub(super) fn sync_controls_window(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.windows.controls
            && !cx.windows().iter().any(|w| w.window_id() == h.window_id())
        {
            self.windows.controls = None;
        }
        let wanted = self.controls_detached() && !self.hidden_to_tray;
        if !wanted {
            self.close_controls_window(cx);
            return;
        }
        if self.windows.controls.is_some() || self.windows.controls_opening {
            return;
        }
        self.windows.controls_opening = true;
        let me = cx.entity().downgrade();
        let default = if self.sequence.is_some() { SEQUENCE_SIZE } else { SIZE };
        let (w, h) = self.settings.controls_window_size.unwrap_or(default);
        let places = self.settings.window_places.clone();
        cx.defer(move |cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(super::window_places::bounds_for(
                    "controls",
                    size(px(w.max(MIN.0)), px(h.max(MIN.1))),
                    &places,
                    cx,
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some(format!("Controls – {APP_DISPLAY_NAME}").into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                app_id: Some(crate::app_name::APP_ID.to_string()),
                window_min_size: Some(size(px(MIN.0), px(MIN.1))),
                window_decorations: Some(WindowDecorations::Server),
                session_name: Some("controls".into()),
                focus: false,
                show: true,
                ..Default::default()
            };
            let player = me.clone();
            let opened = cx.open_window(options, move |window, cx| {
                cx.new(|cx| {
                    let mut subs = Vec::new();
                    if let Some(p) = player.upgrade() {
                        subs.push(cx.observe(&p, |_, _, cx| cx.notify()));
                    }
                    let closing = player.clone();
                    // Closing it brings the controls back into the player window.
                    window.on_window_should_close(cx, move |window, cx| {
                        let size = restore_size(window);
                        let _ = closing.update(cx, |v, cx| {
                            if let Some(size) = size.filter(|_| v.controls_window_settled()) {
                                v.settings.controls_window_size = Some(size);
                            }
                            v.windows.controls = None;
                            if !v.windows.controls_closing {
                                v.settings.controls_in_window = false;
                            }
                            v.settings.save();
                            cx.notify();
                        });
                        true
                    });
                    window.set_window_title(&format!("Controls – {APP_DISPLAY_NAME}"));
                    if let Some(p) = player.upgrade() {
                        window.focus(&p.read(cx).controls_focus);
                    }
                    ControlsWindow { player: player.clone(), _subscriptions: subs }
                })
            });
            let _ = me.update(cx, |v, cx| {
                v.windows.controls_opening = false;
                match opened {
                    Ok(handle) => {
                        v.windows.controls = Some(handle);
                        v.windows.controls_opened_at = Some(std::time::Instant::now());
                        // No size of the user's: it follows the bar's height.
                        v.windows.controls_fitted = (!v.settings.controls_window_sized).then_some(h);
                        v.windows.controls_closing = false;
                    }
                    Err(e) => {
                        log::warn!("could not open the controls' window: {e:#}");
                        v.settings.controls_in_window = false;
                    }
                }
                cx.notify();
            });
        });
    }

    fn controls_window_settled(&self) -> bool {
        !self.windows.controls_closing && self.windows.controls_opened_at.is_some_and(|at| at.elapsed() >= SETTLED)
    }

    /// Closes the control bar's window, if open.
    pub(super) fn close_controls_window(&mut self, cx: &mut App) {
        let Some(handle) = self.windows.controls.take() else { return };
        self.windows.controls_closing = true;
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }

    /// Fullscreen for the player window, from whichever window asks (the
    /// controls' own button toggles the picture's window, not theirs).
    pub(super) fn toggle_player_fullscreen(&mut self, window: &mut Window, cx: &mut App) {
        let main = self.windows.main;
        if window.window_handle().window_id() == main.window_id() {
            window.toggle_fullscreen();
            return;
        }
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, _| window.toggle_fullscreen());
        });
    }

    /// The control bar's window: the bar (cached), its level meter over it,
    /// and what tracks the pointer there.
    pub(super) fn render_controls_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        use gpui::{AnyView, StyleRefinement};
        // Keys there go through the bar (its key context and actions).
        if window.focused(cx).is_none() {
            window.focus(&self.controls_focus);
        }
        let chrome = match &self.controls_chrome {
            Some(c) => c.clone(),
            None => {
                let me = cx.entity();
                let c = cx.new(|cx| {
                    cx.observe(&me, |_, _, cx| cx.notify()).detach();
                    ControlsChrome { player: me.downgrade() }
                });
                self.controls_chrome = Some(c.clone());
                c
            }
        };
        div()
            .size_full()
            .relative()
            .bg(self.theme.chrome)
            .child(AnyView::from(chrome).cached(StyleRefinement::default().size_full()))
            .child(self.level_meter_detached.clone())
            .child(self.input_tracker(cx))
            .into_any_element()
    }

    /// The bar in its window.
    pub(super) fn render_controls_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let here = window.window_handle();
        // Its size is kept once the user made it their own (resized away
        // from the bar's height).
        if let Some(size) = restore_size(window).filter(|_| self.controls_window_settled())
            && self.settings.controls_window_size != Some(size)
        {
            if self.windows.controls_fitted.is_some_and(|h| (size.1 - h).abs() >= 2.) {
                self.windows.controls_fitted = None;
                self.settings.controls_window_sized = true;
            }
            self.settings.controls_window_size = Some(size);
        }
        // Opened at a size of NAVP's choosing (none kept), or still at the
        // one it was last fitted to: as high as the bar is, as that changes
        // (a sequence opened or closed). Once resized by hand, left alone.
        let bar_h = f32::from(self.control_bounds.get().size.height).ceil();
        let now = window.viewport_size();
        if bar_h >= MIN.1
            && let Some(fitted) = self.windows.controls_fitted
            && (f32::from(now.height) - fitted).abs() < 2.
            && (bar_h - fitted).abs() >= 2.
        {
            self.windows.controls_fitted = Some(bar_h);
            window.resize(size(now.width, px(bar_h)));
        }
        let (menu_here, dialog_here) = self.overlays_in_window(here);
        self.sequence_fit_rows(window, cx);
        let panel = self.sequence.is_some().then(|| self.sequence_panel(false, cx));
        let bar = self.control_bar(t, false, panel, window, cx);
        let context = if menu_here || dialog_here { "Overlay" } else { "Player" };
        // Its meter's place comes from this layout.
        self.level_meter_detached.read(cx).place.set(None);
        let mut root = div()
            .id("controls-window")
            .key_context(context)
            .track_focus(&self.controls_focus)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .justify_end()
            .bg(t.chrome)
            .text_color(t.text)
            .text_size(px(13.))
            .font_family(".SystemUIFont")
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if this.handle_drag_move(ev, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.drag.is_some() {
                        this.end_drag(window, cx);
                    }
                }),
            );
        root = self.register_actions_in(root, Some(self.windows.main), cx);
        root = root.child(bar);
        if menu_here && let Some(m) = self.render_menu(window, cx) {
            root = root.child(m);
        }
        if dialog_here && let Some(d) = self.render_dialog(window, cx) {
            root = root.child(d);
        }
        if let Some(shield) = self.drag_shield(window, cx) {
            root = root.child(shield);
        }
        root.capture_key_up(cx.listener(|this, ev: &gpui::KeyUpEvent, _, cx| this.shuttle_key_up(ev, cx)))
            .into_any_element()
    }
}

/// The window's size when neither maximized nor full screen.
fn restore_size(window: &Window) -> Option<(f32, f32)> {
    let size = match window.window_bounds() {
        WindowBounds::Windowed(b) | WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => b.size,
    };
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    (w > MIN.0 + 1. && h > MIN.1 + 1.).then_some((w, h))
}
