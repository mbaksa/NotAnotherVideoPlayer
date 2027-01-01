//! Where NAVP's windows were (the player, the playlist's and the control
//! bar's), so they open there again. On Wayland the compositor does it
//! (xdg-session-management, `Settings::window_session`) and clients can't
//! know their place; on X11, Windows and macOS NAVP keeps each window's
//! top-left corner and uses it when it lies on a display now.

use super::player::PlayerView;
use gpui::{App, Bounds, Context, Pixels, Size, Window, WindowBounds, point, px};

/// Whether NAVP keeps its windows' places (not on Wayland).
pub(super) fn keeps_places(cx: &App) -> bool {
    cx.compositor_name() != "Wayland"
}

/// The bounds a window `name` opens with at `size`: where it was, if that
/// is on a display now (its top edge reachable), else centred.
pub(super) fn bounds_for(
    name: &str,
    size: Size<Pixels>,
    places: &std::collections::BTreeMap<String, (f32, f32)>,
    cx: &App,
) -> Bounds<Pixels> {
    if keeps_places(cx)
        && let Some(&(x, y)) = places.get(name)
    {
        // A little in from the top-left corner: the title bar's left end.
        let grip = point(px(x + 40.), px(y + 10.));
        if cx.displays().iter().any(|d| d.bounds().contains(&grip)) {
            return Bounds::new(point(px(x), px(y)), size);
        }
    }
    Bounds::centered(None, size, cx)
}

/// A window's top-left corner when neither maximized nor full screen.
fn place_of(window: &Window) -> (f32, f32) {
    let b = match window.window_bounds() {
        WindowBounds::Windowed(b) | WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => b,
    };
    (f32::from(b.origin.x).round(), f32::from(b.origin.y).round())
}

impl PlayerView {
    /// Keeps where each of NAVP's windows is (from `tick`): `window` is the
    /// player's.
    pub(super) fn keep_window_places(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !keeps_places(cx) {
            return;
        }
        let mut places = vec![("player", place_of(window))];
        if let Some(h) = self.windows.playlist.map(gpui::AnyWindowHandle::from)
            && let Ok(p) = gpui::AnyWindowHandle::update(h, cx, |_, w, _| place_of(w))
        {
            places.push(("playlist", p));
        }
        if let Some(h) = self.windows.controls.map(gpui::AnyWindowHandle::from)
            && let Ok(p) = gpui::AnyWindowHandle::update(h, cx, |_, w, _| place_of(w))
        {
            places.push(("controls", p));
        }
        if let Some(h) = self.scopes_window()
            && let Ok(p) = gpui::AnyWindowHandle::update(h, cx, |_, w, _| place_of(w))
        {
            places.push(("scopes", p));
        }
        for (name, place) in places {
            if self.settings.window_places.get(name) != Some(&place) {
                self.settings.window_places.insert(name.to_owned(), place);
            }
        }
    }
}
