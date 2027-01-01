# gpui 0.2.2, patched for NAVP

These changes were first made for MavPlayer, the project NAVP was forked from;
comments in the code that say "MavPlayer patch" mark them and are kept as the
notice of modification.

This is the crates.io release of [gpui](https://github.com/zed-industries/zed)
0.2.2 (Apache-2.0), applied through `[patch.crates-io]` in NAVP's
`Cargo.toml`. The package's `examples/` folder (and its `[[example]]` entries
in `Cargo.toml`) is left out.

The patch adds `Window::set_window_visible(bool)` (`PlatformWindow::set_visible`,
a no-op by default). "Play in the background" uses it to hide the player
window to the tray while playback goes on, and to bring it back: GPUI ends its
event loop when the last window *closes* on Linux and Windows, so the window
must stay open, only unshown.

- Wayland (`platform/linux/wayland/window.rs`): hiding attaches no buffer,
  which unmaps the toplevel; `frame` then draws nothing (a buffer attached
  while unmapped would map it without a configure). Showing sets the title,
  app ID, minimum size and decoration mode again (an unmapped toplevel forgets
  them), commits without a buffer and draws once the configure is
  acknowledged, as for a new window. The state keeps the title and minimum
  size for this.
- X11: `UnmapWindow` / `MapWindow` (an unmapped window is withdrawn).
- Windows: `ShowWindowAsync` with `SW_HIDE` / `SW_SHOW`.
- macOS: `orderOut:` / `makeKeyAndOrderFront:`.

It also adds `Window::activate_window_with_token(&str)`
(`PlatformWindow::activate_with_token`, `activate` by default). A tray host
hands its item an XDG activation token with each click; GPUI's own
`activate_window` asks for one with the window's last input serial, which
KWin refuses when the click was on the panel, so a window shown from the tray
could come up behind others. On Wayland the token is used with
`xdg_activation_v1.activate`; a window that is hidden or not yet configured
keeps it and is activated right after its first frame once mapped.

On Wayland, an idle window no longer wakes at the display's refresh rate.
Upstream asks for a frame callback and commits on every frame, whether it drew
anything or not, so a window with nothing to draw still ran its frame loop 60
times a second (or more on faster displays). Now (`platform/linux/wayland/window.rs`,
`FrameLoop`):

- `completed_frame` asks for the next frame callback and commits only when the
  frame drew (presented) a scene, so the loop stops once nothing changes.
- `PlatformWindow::frame_waker` (`None` elsewhere: other platforms poll) gives
  the window's `WindowInvalidator` a function it calls when the window becomes
  dirty (`invalidate_view`, `set_dirty(true)`), and `Window::on_next_frame` calls
  it too. If no frame callback is pending, it runs a frame from the event loop
  (`insert_idle`), never from inside the caller.
- A wake that comes while a frame is running keeps the loop going at the
  compositor's pace for one more frame, even if this one draws nothing, so
  next-frame callbacks that ask for another frame cannot spin.
- Hiding or showing the window forgets a pending callback (one asked for
  before hiding may never come), so showing it can start the loop again.
- An interactive resize's configure starts a frame too (patch 0007). Its
  throttle (one resize per frame) is lifted only by the next frame, and a
  configure that leaves the size as it was draws nothing; with the loop
  stopped, every later configure of the drag was dropped unacknowledged and
  the resize froze (often under a shape constraint, which turns many drag
  steps into the same size).

A `ShapeConstraint` may carry an `ExtraRamp` (patch 0009): room beside the
shaped area whose height grows linearly with the window's width over a
stretch (NAVP's filmstrip, lower in narrower windows, makes its control bar
taller in wider ones). `fit` takes it into account both ways (the height for
a width, and the width for a height, solved per stretch), so a resize lands
on the size the filmstrip's new height needs. X11's aspect hints still use
the extra height at the ramp's start.

On Wayland, a window's display has the output's logical geometry, and stays
the output the window was on (patch 0008). Upstream took the bounds from
`wl_output`'s mode divided by an integer scale, so a 1920×1200 output at 1.5
(scale 2) became a 960×600 display; it now binds xdg-output
(`zxdg_output_manager_v1`) and uses its logical position and size
(`Output::logical`), for `displays()` too. And upstream made the display of a
window the entered output with the highest scale: a window on a large scale-1
monitor that reached a scale-2 laptop screen took that screen's size. Now it
is the largest output (by logical area) the window is on.

Besides that, two float literals in `src/taffy.rs` are typed `f32` (a
future-incompatibility warning that path dependencies show).

Windows also implements `PlatformWindow::start_window_move` for client-area
mouse drags. A private posted message defers the native caption move until
the input callback returns. It finishes the GPUI mouse press and releases
capture before entering the Win32 move loop. Native title-bar dragging is
left to the existing non-client handling.

On Wayland, `Window::resize` set the xdg window geometry in device pixels,
while `handle_toplevel_event` (and the protocol) uses surface coordinates,
i.e. logical pixels. Under fractional scaling the compositor then made the
window that many times larger than its content, the rest left blank. The
patch (`0003-wayland-resize-geometry.patch`) sets it in logical pixels.

It also adds `Window::set_shape_constraint(Option<ShapeConstraint>)`
(`PlatformWindow::set_shape_constraint`, a no-op by default;
`0004-shape-constraint.patch`). While the user resizes the window, it keeps
`(width - extra.width) / (height - extra.height)` at `ratio`, so a player's
picture area keeps the picture's shape: the side dragged leads and the other
follows. The side that leads is chosen by the drag's first move and kept to
its end (`ShapeDrag`), so the window doesn't jump between the two, and the
minimum size is kept. `resize`, maximizing and full screen are
not affected.

- Wayland: applied to the size of each configure in the `resizing` state
  and the one that ends it (not when tiled), as mpv does; the result may
  pass the configured size in the other direction.
- X11: ICCCM aspect hints (min = max) with the base size set to `extra`.
- Windows: `WM_SIZING` changes the dragged rectangle; an edge leads, at a
  corner the side that moved more.
- macOS: the delegate's `windowWillResize:toSize:`, the drag ending at
  `windowDidEndLiveResize:`.

On macOS, `resize` keeps the window's top-left corner in place
(`setFrameTopLeftPoint:` after `setContentSize:`, which keeps the bottom-left
one): a window that grows for a side panel or the video's shape keeps its
title bar where the user left it.

`GPUI_RUNTIME_SHADERS` (Windows; `0006-runtime-shaders.patch`): the build
script then emits `cfg(gpui_runtime_shaders)` and runs no fxc.exe. The
shaders' source (its one include put in place) is compiled into the
binary, and Windows' own `d3dcompiler_47.dll` compiles it at startup
(`D3DCompile`, optimized). Upstream's runtime path, taken in debug builds,
reads the source from the build machine's path, so its binaries run only
where they were built. This lets a release build be made on Linux for trying
it on Windows (`scripts/build-windows-cross.sh`); packages still use fxc.

From MavPlayer (`0010-mavplayer-fixes.patch`):

- Wayland: waking the frame loop also wakes the event loop
  (`LoopSignal::wakeup`, passed in by `client.rs`). GPUI runs its tasks in
  idle callbacks, and calloop runs an idle added from inside one only after
  its next poll returns: without the wake-up, a frame waited for an
  unrelated event (a timer), so video frames reached the compositor up to
  20 ms late and in uneven pairs, which made variable-refresh displays
  flicker.
- Wayland: `resize` also records the size as the window's restore size
  (`window_bounds`) unless it is maximized or fullscreen. Upstream kept the
  last size the compositor configured, so un-maximizing a window the app had
  resized brought back an older size.
- `stacksafe` is raised from 0.1 to 1.0.2 or later. 0.1's macro uses
  `proc-macro-error2`, which re-exports a private `extern crate`: Rust warns
  that it will become an error (rust-lang/rust#127909), and no fixed release
  exists.

From MavPlayer 0.5.1 (`0011-wayland-first-configure.patch`):

- Wayland: a window draws nothing until its first configure is acknowledged
  (`run_frame`); that configure draws. With the frame loop woken by any view
  asking for a redraw (`frame_waker`), one asking early had a frame drawn
  before it: KWin showed the window without its state for a moment, or, if
  the configure hadn't been sent yet, ended the connection with a protocol
  error.
- Wayland: a window fullscreen from the start gets its normal size back when
  it leaves fullscreen and the compositor leaves the size to it (it stayed
  screen-sized).

NAVP (`0012-hit-test-half-open.patch`):

- Hit testing takes a hitbox's bounds as half-open (right and bottom edges
  outside). `Bounds::contains` includes both edges, so with the pointer
  exactly on the line between two menu rows both counted as hovered and
  both were highlighted.

NAVP (`0013-picture-luts.patch`):

- Picture LUTs: `set_picture_lut(id, PictureLut)` registers a 3D color table
  (RGBA8, red fastest) and `Window::paint_image_with_lut` draws an image
  through one, with how much of it in the sprite's former `pad` field (id in
  the top 24 bits, mix in the low 8; the layout is unchanged, so the Metal
  and HLSL shaders need nothing). The blade renderer uploads each table as a
  3D texture, samples it in `fs_poly_sprite` (hardware trilinear) and lets
  go of tables unused for 600 frames; the scene splits sprite batches where
  the LUT changes. `picture_luts_supported()` is true on Linux and FreeBSD
  only: Metal and DirectX draw such images without the LUT (NAVP then lays
  the look over on the CPU).

NAVP (`0014-wayland-session-management.patch`):

- Wayland windows are put back where they were: `set_window_session(id)`
  before the first window and `WindowOptions::session_name` per window;
  the client side of xdg-session-management v1 (staging; bindings generated
  by wayland-scanner from `protocols/xdg-session-management-v1.xml`, MIT,
  copied unmodified from wayland-protocols, whose Rust crate doesn't carry
  them yet) asks for the session at the first such window and sends
  `restore_toplevel` before its first commit; `window_session()` gives the
  id to keep. A window's session handle goes after its toplevel (KWin
  stores its state then). Compositors without the protocol ignore it; other
  platforms too. Checked with KWin 6.8.

NAVP (`0015-atlas-removed-before-drawn.patch`):

- A Blade atlas texture removed before the frame that made it was drawn
  (an image dropped after two renders, when renders ran ahead of the
  frames drawn) took its pending initialization and upload with it:
  `flush_initializations` unwrapped a missing texture and panicked. Its
  pending work now goes with it, and a flush skips textures gone.

NAVP (`0016-x11-window-position.patch`):

- On X11 a window opens where its bounds say: their origin goes into
  WM_NORMAL_HINTS as a user-specified position with static gravity (the
  point is the window's own corner), so window managers such as KWin
  don't place it elsewhere, and the window is created there, not two
  pixels to the right (a window put back where it was reported crept
  across the screen). The 0,0 workaround stays.
