//! The scopes in a window of their own (View › Scopes): waveform, RGB
//! parade, vectorscope and histogram of the picture shown, side by side,
//! each switched on or off in its header. The window looks for a new
//! picture from the player every few milliseconds and measures each one
//! off the UI thread (`scopes::sample`, then every scope on a thread of its
//! own: `scopes::render`), at the size each scope has on screen; a picture
//! that comes while one is being measured waits, the ones between are
//! left out.

use super::player::{PlayerView, RETIRE_AFTER};
use super::scopes::{self, ScopeKind};
use crate::app_name::APP_DISPLAY_NAME;
use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, Corners, Pixels, Render, RenderImage, SharedString, TitlebarOptions,
    WeakEntity, Window, WindowBounds, WindowDecorations, WindowOptions, canvas, div, px, size,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const SIZE: (f32, f32) = (900., 380.);
const MIN: (f32, f32) = (320., 200.);
/// How often the player is asked for a new picture (cheap: it compares an
/// address), so the scopes follow every picture up to 120 a second.
const EVERY: Duration = Duration::from_millis(8);
const HEADER_H: f32 = 34.;

/// What a set of scopes was made from: the picture (by its address), the
/// look over it, the scopes shown and their sizes.
#[derive(Clone, PartialEq)]
struct Made {
    frame: usize,
    look: usize,
    places: Vec<(ScopeKind, (usize, usize))>,
}

/// Each scope's size on screen (device pixels), as the last layout measured it.
type Places = Rc<RefCell<Vec<(ScopeKind, (usize, usize))>>>;

pub struct ScopesWindow {
    player: WeakEntity<PlayerView>,
    made: Option<Made>,
    busy: bool,
    images: Vec<(ScopeKind, Arc<RenderImage>)>,
    retired: Vec<(Arc<RenderImage>, u8)>,
    /// Each scope's place on screen, in device pixels (from the last layout).
    places: Places,
}

impl ScopesWindow {
    fn new(player: WeakEntity<PlayerView>, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                if this.update(cx, |w, cx| w.look_again(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self { player, made: None, busy: false, images: Vec::new(), retired: Vec::new(), places: Places::default() }
    }

    /// Measures the player's picture again when it, its look or the
    /// scopes' places changed (and nothing is being measured).
    fn look_again(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(player) = self.player.upgrade() else { return };
        let p = player.read(cx);
        let Some(frame) = p.frame.clone() else { return };
        let look = p.frame_look.clone();
        let (w, h) = (p.frame_size.0 as usize, p.frame_size.1 as usize);
        let pad = p.frame_pad as usize;
        let places: Vec<_> =
            self.places.borrow().iter().copied().filter(|(k, _)| p.settings.scopes_shown.contains(k)).collect();
        if places.is_empty() || w == 0 || h == 0 {
            return;
        }
        let made = Made {
            frame: Arc::as_ptr(&frame) as usize,
            look: look.as_ref().map_or(0, |l| Arc::as_ptr(l) as usize),
            places: places.clone(),
        };
        if self.made.as_ref() == Some(&made) {
            return;
        }
        self.busy = true;
        let task = cx.background_executor().spawn(async move {
            let stride = frame.size(0).width.0 as usize;
            let bytes = frame.as_bytes(0).unwrap_or(&[]);
            let samples = scopes::sample(bytes, stride, (w, h), pad, look.as_ref());
            let samples = &samples;
            std::thread::scope(|s| {
                let jobs: Vec<_> = places
                    .iter()
                    .map(|&(kind, (sw, sh))| {
                        s.spawn(move || {
                            let px = scopes::render(kind, samples, sw, sh);
                            let (sw, sh) = (sw.clamp(16, 4096), sh.clamp(16, 4096));
                            let buf = image::RgbaImage::from_raw(sw as u32, sh as u32, px)?;
                            Some((kind, Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buf)]))))
                        })
                    })
                    .collect();
                jobs.into_iter().filter_map(|j| j.join().ok().flatten()).collect::<Vec<_>>()
            })
        });
        cx.spawn(async move |this, cx| {
            let images = task.await;
            let _ = this.update(cx, |w, cx| {
                w.busy = false;
                w.made = Some(made);
                for (_, old) in std::mem::replace(&mut w.images, images) {
                    w.retired.push((old, 0));
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for ScopesWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Replaced pictures go a few renders later (GPUI frees their
        // textures at once).
        for (img, age) in self.retired.iter_mut() {
            *age += 1;
            if *age > RETIRE_AFTER {
                let _ = window.drop_image(img.clone());
            }
        }
        self.retired.retain(|(_, age)| *age <= RETIRE_AFTER);
        let Some(player) = self.player.upgrade() else { return div().into_any_element() };
        let (theme, shown) = {
            let p = player.read(cx);
            (p.theme, p.settings.scopes_shown.clone())
        };
        let scale = window.scale_factor();
        let mut header = div().h(px(HEADER_H)).px_2().flex().items_center().gap_1().flex_none();
        for kind in ScopeKind::ALL {
            let on = shown.contains(&kind);
            let weak = self.player.clone();
            header = header.child(
                div()
                    .id(SharedString::from(format!("scope-{kind:?}")))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_size(px(12.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(theme.accent_soft).text_color(theme.text))
                    .when(!on, |d| d.text_color(theme.text_dim).hover(|d| d.bg(theme.hover)))
                    .child(kind.label())
                    .tooltip(super::widgets::tooltip(kind.hint(), theme))
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |p, cx| p.toggle_scope(kind, cx));
                    }),
            );
        }
        let mut cells = div().flex_1().min_h_0().flex().gap_1().p_1();
        let places = self.places.clone();
        places.borrow_mut().retain(|(k, _)| shown.contains(k));
        for kind in shown.iter().copied() {
            let image = self.images.iter().find(|(k, _)| *k == kind).map(|(_, i)| i.clone());
            let places = places.clone();
            let labels = matches!(kind, ScopeKind::Waveform | ScopeKind::Parade);
            let cell = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .relative()
                .bg(gpui::black())
                .rounded_sm()
                .overflow_hidden()
                .child(
                    canvas(
                        move |bounds: Bounds<Pixels>, _, _| {
                            let w = (f32::from(bounds.size.width) * scale).round() as usize;
                            let h = (f32::from(bounds.size.height) * scale).round() as usize;
                            let mut p = places.borrow_mut();
                            match p.iter_mut().find(|(k, _)| *k == kind) {
                                Some(slot) => slot.1 = (w, h),
                                None => p.push((kind, (w, h))),
                            }
                        },
                        move |bounds, _, window, _| {
                            if let Some(img) = image {
                                let _ = window.paint_image(bounds, Corners::default(), img, 0, false);
                            }
                        },
                    )
                    .size_full(),
                )
                .when(labels, |d| d.children(level_labels(theme)));
            cells = cells.child(cell);
        }
        if shown.is_empty() {
            cells = cells.child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.text_dim)
                    .child("Choose a scope above"),
            );
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.chrome)
            .text_color(theme.text)
            .font_family(".SystemUIFont")
            .child(header)
            .child(cells)
            .into_any_element()
    }
}

/// 0, 25, 50, 75, 100 beside a waveform's lines.
fn level_labels(theme: super::theme::Theme) -> Vec<gpui::AnyElement> {
    [(100, 0.0), (75, 0.25), (50, 0.5), (25, 0.75), (0, 1.0)]
        .into_iter()
        .map(|(label, at)| {
            // The lines sit `MARGIN` px in from the top and bottom.
            let m = scopes::MARGIN as f32;
            div()
                .absolute()
                .left(px(3.))
                .top(gpui::relative(at))
                .mt(px(m * (1.0 - 2.0 * at) - if at > 0.9 { 12. } else { 1. }))
                .text_size(px(9.))
                .text_color(theme.text_dim.opacity(0.8))
                .child(format!("{label}"))
                .into_any_element()
        })
        .collect()
}

impl PlayerView {
    /// Opens the scopes' window, or closes it.
    pub(super) fn toggle_scopes_window(&mut self, cx: &mut Context<Self>) {
        self.settings.scopes_open = !self.settings.scopes_open;
        if !self.settings.scopes_open {
            self.close_scopes_window(cx);
        }
        self.settings.save();
        cx.notify();
    }

    /// Shows or hides one scope (the others keep their places).
    fn toggle_scope(&mut self, kind: ScopeKind, cx: &mut Context<Self>) {
        let shown = &mut self.settings.scopes_shown;
        if let Some(i) = shown.iter().position(|k| *k == kind) {
            shown.remove(i);
        } else {
            shown.push(kind);
            shown.sort_by_key(|k| ScopeKind::ALL.iter().position(|a| a == k));
        }
        self.settings.save();
        cx.notify();
    }

    /// Opens or closes the scopes' window as the settings ask (from each
    /// render of the player window).
    pub(super) fn sync_scopes_window(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.windows.scopes
            && !cx.windows().iter().any(|w| w.window_id() == h.window_id())
        {
            self.windows.scopes = None;
        }
        if !self.settings.scopes_open || self.hidden_to_tray {
            self.close_scopes_window(cx);
            return;
        }
        if self.windows.scopes.is_some() || self.windows.scopes_opening {
            return;
        }
        self.windows.scopes_opening = true;
        let me = cx.entity().downgrade();
        let (w, h) = self.settings.scopes_window_size.unwrap_or(SIZE);
        let places = self.settings.window_places.clone();
        cx.defer(move |cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(super::window_places::bounds_for(
                    "scopes",
                    size(px(w.max(MIN.0)), px(h.max(MIN.1))),
                    &places,
                    cx,
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some(format!("Scopes – {APP_DISPLAY_NAME}").into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                app_id: Some(crate::app_name::APP_ID.to_string()),
                window_min_size: Some(size(px(MIN.0), px(MIN.1))),
                window_decorations: Some(WindowDecorations::Server),
                session_name: Some("scopes".into()),
                focus: false,
                show: true,
                ..Default::default()
            };
            let player = me.clone();
            let opened = cx.open_window(options, move |window, cx| {
                cx.new(|cx| {
                    let closing = player.clone();
                    window.on_window_should_close(cx, move |window, cx| {
                        let size = restore_size(window);
                        let _ = closing.update(cx, |v, cx| {
                            if let Some(size) = size {
                                v.settings.scopes_window_size = Some(size);
                            }
                            v.windows.scopes = None;
                            if !v.windows.scopes_closing {
                                v.settings.scopes_open = false;
                            }
                            v.settings.save();
                            cx.notify();
                        });
                        true
                    });
                    window.set_window_title(&format!("Scopes – {APP_DISPLAY_NAME}"));
                    // Its header follows the player's settings.
                    if let Some(p) = player.upgrade() {
                        cx.observe(&p, |_, _, cx| cx.notify()).detach();
                    }
                    ScopesWindow::new(player.clone(), cx)
                })
            });
            let _ = me.update(cx, |v, cx| {
                v.windows.scopes_opening = false;
                match opened {
                    Ok(handle) => {
                        v.windows.scopes = Some(handle.into());
                        v.windows.scopes_closing = false;
                    }
                    Err(e) => {
                        log::warn!("could not open the scopes' window: {e:#}");
                        v.settings.scopes_open = false;
                    }
                }
                cx.notify();
            });
        });
    }

    /// Closes the scopes' window, if open, keeping its size.
    pub(super) fn close_scopes_window(&mut self, cx: &mut App) {
        let Some(handle) = self.windows.scopes.take() else { return };
        self.windows.scopes_closing = true;
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }

    /// The scopes' window, for keeping its place.
    pub(super) fn scopes_window(&self) -> Option<AnyWindowHandle> {
        self.windows.scopes
    }
}

/// The window's size when neither maximized nor full screen.
fn restore_size(window: &Window) -> Option<(f32, f32)> {
    let size = match window.window_bounds() {
        WindowBounds::Windowed(b) | WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => b.size,
    };
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    (w >= MIN.0 && h >= MIN.1).then_some((w, h))
}
