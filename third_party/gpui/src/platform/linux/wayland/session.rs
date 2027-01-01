//! xdg-session-management (NAVP): the compositor puts windows back where
//! they were (position, size, screen), which a Wayland client can't do.
//! One session for the app, asked for at its first window that has a
//! `session_name`; each such window is restored under its name before its
//! first commit.

use std::cell::RefCell;

use collections::HashMap;
use wayland_backend::client::ObjectId;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, protocol::wl_surface};
use wayland_protocols::xdg::shell::client::xdg_toplevel;

use super::client::WaylandClientStatePtr;
use protocol::{
    xdg_session_manager_v1::{self, XdgSessionManagerV1},
    xdg_session_v1::{self, XdgSessionV1},
    xdg_toplevel_session_v1::{self, XdgToplevelSessionV1},
};

/// The protocol's client side, generated from its XML (staging in
/// wayland-protocols 1.45; not in the Rust crate gpui uses).
#[allow(missing_docs, clippy::all, non_upper_case_globals, non_camel_case_types, unused_imports)]
pub(super) mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::xdg::shell::client::*;

    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::xdg::shell::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/xdg-session-management-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("protocols/xdg-session-management-v1.xml");
}

#[derive(Default)]
struct State {
    session: Option<XdgSessionV1>,
    /// Taken over by another client: no more windows join it.
    replaced: bool,
    /// Each window's handle in the session, by its surface, destroyed with
    /// the window so its name is free for the next one.
    windows: HashMap<ObjectId, (String, XdgToplevelSessionV1)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Before `surface`'s first commit: puts `toplevel` back as it was under
/// `name` in the app's session (or adds it, if the session doesn't know it).
pub(super) fn restore(
    manager: &XdgSessionManagerV1,
    qh: &QueueHandle<WaylandClientStatePtr>,
    surface: &wl_surface::WlSurface,
    toplevel: &xdg_toplevel::XdgToplevel,
    name: &str,
) {
    STATE.with_borrow_mut(|s| {
        if s.replaced || s.windows.values().any(|(n, _)| n == name) {
            return;
        }
        let session = s.session.get_or_insert_with(|| {
            let wanted = crate::window_session::wanted_session();
            log::info!("window session: asking for {}", wanted.as_deref().unwrap_or("a new one"));
            manager.get_session(xdg_session_manager_v1::Reason::Launch, wanted, qh, ())
        });
        let handle = session.restore_toplevel(toplevel, name.to_string(), qh, ());
        s.windows.insert(surface.id(), (name.to_string(), handle));
    });
}

/// The window of `surface` is going: its handle in the session goes too
/// (the compositor keeps its state).
pub(super) fn forget(surface: &ObjectId) {
    STATE.with_borrow_mut(|s| {
        if let Some((_, handle)) = s.windows.remove(surface) {
            handle.destroy();
        }
    });
}

impl Dispatch<XdgSessionManagerV1, ()> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        _: &XdgSessionManagerV1,
        _: xdg_session_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgSessionV1, ()> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        _: &XdgSessionV1,
        event: xdg_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_session_v1::Event::Created { session_id } => {
                log::info!("window session: new, {session_id}");
                crate::window_session::session_given(Some(session_id));
            }
            xdg_session_v1::Event::Restored => {
                log::info!("window session: restored");
                crate::window_session::session_given(crate::window_session::wanted_session());
            }
            xdg_session_v1::Event::Replaced => {
                log::info!("window session: taken over by another client");
                STATE.with_borrow_mut(|s| {
                    s.replaced = true;
                    for (_, (_, handle)) in s.windows.drain() {
                        handle.destroy();
                    }
                    if let Some(session) = s.session.take() {
                        session.destroy();
                    }
                });
            }
        }
    }
}

impl Dispatch<XdgToplevelSessionV1, ()> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        _: &XdgToplevelSessionV1,
        event: xdg_toplevel_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Its only event: restored.
        let xdg_toplevel_session_v1::Event::Restored { .. } = event;
        log::debug!("window session: a window put back as it was");
    }
}
