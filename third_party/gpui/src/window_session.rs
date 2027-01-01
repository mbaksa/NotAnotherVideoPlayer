//! The window manager's session for the app's windows (NAVP): on Wayland,
//! xdg-session-management puts windows back where they were (the client
//! can't place them itself). The app keeps the session's id between runs.

use std::sync::Mutex;

struct Session {
    /// The id to ask for (from an earlier run).
    wanted: Option<String>,
    /// The id the compositor gave (or took back), to keep for next time.
    current: Option<String>,
}

static SESSION: Mutex<Session> = Mutex::new(Session { wanted: None, current: None });

/// The session to put the app's windows back from: the id
/// [`window_session`] gave in an earlier run, or None for a new one. Call it
/// before the first window opens; windows take part through
/// `WindowOptions::session_name`.
pub fn set_window_session(id: Option<String>) {
    let mut s = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    s.wanted = id.filter(|id| !id.is_empty());
}

/// The session's id to keep for next time, once the compositor gave one
/// (None where there is no such session, or not yet).
pub fn window_session() -> Option<String> {
    SESSION.lock().unwrap_or_else(|e| e.into_inner()).current.clone()
}

#[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
pub(crate) fn wanted_session() -> Option<String> {
    SESSION.lock().unwrap_or_else(|e| e.into_inner()).wanted.clone()
}

#[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
pub(crate) fn session_given(id: Option<String>) {
    SESSION.lock().unwrap_or_else(|e| e.into_inner()).current = id;
}
