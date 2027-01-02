//! Zooming into the picture: around the pointer (Ctrl and the wheel), moved
//! by dragging it or its overview, the whole picture again from the control
//! bar. A sequence's cameras each keep their own zoom (the grid's cells
//! too), through every clip of the camera.

use gpui::{Bounds, Context, Pixels, Point, Window, point, px, size};

use super::player::Aspect;
use super::player::PlayerView;

/// How far in the picture is zoomed, and the point of it (fractions of the
/// picture) at the middle of the area, as far as the picture covers it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    pub scale: f32,
    pub at: (f32, f32),
}

impl Default for Zoom {
    fn default() -> Self {
        NONE
    }
}

/// The whole picture.
pub const NONE: Zoom = Zoom { scale: 1.0, at: (0.5, 0.5) };
/// The furthest in.
pub const MOST: f32 = 16.0;
/// The least (the keys zoom out below the whole picture; the wheel doesn't).
pub const LEAST: f32 = 0.25;
/// Each wheel notch or key press.
const STEP: f32 = 1.15;

impl Zoom {
    pub fn zoomed(self) -> bool {
        self.scale > 1.001
    }

    /// Where a `w`×`h` picture (already zoomed) is placed in `area`: `at` in
    /// the middle, but never leaving part of the area empty that the
    /// picture could cover.
    pub fn place(self, area: Bounds<Pixels>, w: f32, h: f32) -> (f32, f32) {
        let axis = |start: f32, len: f32, size: f32, at: f32| {
            if size > len {
                (start + len / 2.0 - at * size).clamp(start + len - size, start)
            } else {
                start + (len - size) / 2.0
            }
        };
        (
            axis(f32::from(area.origin.x), f32::from(area.size.width), w, self.at.0),
            axis(f32::from(area.origin.y), f32::from(area.size.height), h, self.at.1),
        )
    }

    /// `at` as `place` shows it, for a `w`×`h` picture in `area`, so the
    /// next move starts from what is seen.
    fn clamped(self, area: Bounds<Pixels>, w: f32, h: f32) -> Zoom {
        let axis = |len: f32, size: f32, at: f32| {
            if size > len {
                let half = len / 2.0 / size;
                at.clamp(half, 1.0 - half)
            } else {
                0.5
            }
        };
        Zoom {
            scale: self.scale,
            at: (axis(f32::from(area.size.width), w, self.at.0), axis(f32::from(area.size.height), h, self.at.1)),
        }
    }

    /// Zoomed to `scale`, the point of the picture under `p` staying there
    /// (`r`: where the picture is now).
    pub fn around(self, area: Bounds<Pixels>, r: Bounds<Pixels>, p: Point<Pixels>, scale: f32) -> Zoom {
        let (rw, rh) = (f32::from(r.size.width).max(1.0), f32::from(r.size.height).max(1.0));
        let k = scale / self.scale.max(1e-3);
        let (w, h) = (rw * k, rh * k);
        let f = (
            ((f32::from(p.x) - f32::from(r.origin.x)) / rw).clamp(0.0, 1.0),
            ((f32::from(p.y) - f32::from(r.origin.y)) / rh).clamp(0.0, 1.0),
        );
        let origin = (f32::from(p.x) - f.0 * w, f32::from(p.y) - f.1 * h);
        let middle = (
            f32::from(area.origin.x) + f32::from(area.size.width) / 2.0,
            f32::from(area.origin.y) + f32::from(area.size.height) / 2.0,
        );
        Zoom { scale, at: ((middle.0 - origin.0) / w, (middle.1 - origin.1) / h) }.clamped(area, w, h)
    }

    /// Moved by the pointer's `dx`, `dy` (the picture follows it).
    pub fn pan(self, area: Bounds<Pixels>, r: Bounds<Pixels>, dx: f32, dy: f32) -> Zoom {
        let (w, h) = (f32::from(r.size.width).max(1.0), f32::from(r.size.height).max(1.0));
        Zoom { scale: self.scale, at: (self.at.0 - dx / w, self.at.1 - dy / h) }.clamped(area, w, h)
    }

    /// With the point `f` (fractions of the picture) in the middle.
    pub fn centred_on(self, area: Bounds<Pixels>, r: Bounds<Pixels>, f: (f32, f32)) -> Zoom {
        let (w, h) = (f32::from(r.size.width).max(1.0), f32::from(r.size.height).max(1.0));
        Zoom { scale: self.scale, at: f }.clamped(area, w, h)
    }
}

/// The part of the picture `r` that `area` shows, as fractions of it.
pub fn visible(area: Bounds<Pixels>, r: Bounds<Pixels>) -> Bounds<f32> {
    let (rw, rh) = (f32::from(r.size.width).max(1.0), f32::from(r.size.height).max(1.0));
    let x0 = ((f32::from(area.left()) - f32::from(r.left())) / rw).clamp(0.0, 1.0);
    let y0 = ((f32::from(area.top()) - f32::from(r.top())) / rh).clamp(0.0, 1.0);
    let x1 = ((f32::from(area.right()) - f32::from(r.left())) / rw).clamp(0.0, 1.0);
    let y1 = ((f32::from(area.bottom()) - f32::from(r.top())) / rh).clamp(0.0, 1.0);
    Bounds::new(point(x0, y0), size(x1 - x0, y1 - y0))
}

/// The overview of a zoomed picture: the whole picture, small, in the top
/// right corner of `area` (none in a small area).
pub fn overview_rect(area: Bounds<Pixels>, shape: f64) -> Option<Bounds<Pixels>> {
    let (aw, ah) = (f32::from(area.size.width), f32::from(area.size.height));
    let shape = if shape > 0.0 && shape.is_finite() { shape as f32 } else { 16.0 / 9.0 };
    let w = (aw * 0.2).clamp(80.0, 220.0);
    let h = w / shape;
    let margin = if aw < 500.0 { 6.0 } else { 12.0 };
    if w + 2.0 * margin > aw * 0.5 || h + 2.0 * margin > ah * 0.5 {
        return None;
    }
    let x = f32::from(area.right()) - margin - w;
    let y = f32::from(area.top()) + margin;
    Some(Bounds::new(point(px(x.round()), px(y.round())), size(px(w.round()), px(h.round()))))
}

/// Whose zoom: the picture of a file, or a sequence's camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Main,
    Camera(usize),
}

/// A press on a zoomed picture, held: it is moved (or, on its overview,
/// the part shown goes where the pointer is).
pub struct Hold {
    target: Target,
    overview: bool,
    last: Point<Pixels>,
    /// Moved past a click: the release pauses nothing.
    pub moved: bool,
}

impl PlayerView {
    /// The zoom of `target`.
    pub(super) fn zoom_of(&self, target: Target) -> Zoom {
        match (target, self.sequence.as_ref()) {
            (Target::Camera(camera), Some(seq)) => seq.zooms.get(&camera).copied().unwrap_or(NONE),
            _ => self.zoom,
        }
    }

    fn set_zoom_of(&mut self, target: Target, zoom: Zoom, cx: &mut Context<Self>) {
        let was = self.zoom_of(target);
        match (target, self.sequence.as_mut()) {
            (Target::Camera(camera), Some(seq)) => {
                // Linked: every camera alike.
                let cameras: Vec<usize> =
                    if self.settings.link_camera_zoom { (0..seq.cameras.len()).collect() } else { vec![camera] };
                for camera in cameras {
                    if zoom == NONE {
                        seq.zooms.remove(&camera);
                    } else {
                        seq.zooms.insert(camera, zoom);
                    }
                }
                // A camera zoomed in plays its main stream (`low_for`):
                // `sequence_tick` sees the stream differ and seeks it.
                let _ = was;
            }
            _ => self.zoom = zoom,
        }
        cx.notify();
    }

    /// The main picture's zoom (a sequence's: the camera it shows).
    pub(super) fn picture_zoom(&self) -> Zoom {
        self.zoom_of(self.main_zoom_target())
    }

    fn main_zoom_target(&self) -> Target {
        match self.sequence.as_ref().and_then(|seq| seq.shown_camera().or(Some(seq.active))) {
            Some(camera) => Target::Camera(camera),
            None => Target::Main,
        }
    }

    /// What the keys and the control bar's button zoom: the picture, or in
    /// a sequence's grid the chosen camera.
    pub(super) fn zoom_target(&self) -> Target {
        match self.sequence.as_ref() {
            Some(seq) if seq.grid => Target::Camera(seq.active),
            _ => self.main_zoom_target(),
        }
    }

    /// What the pointer at `p` zooms, with its area and where its picture
    /// is now.
    fn zoom_under(&self, p: Point<Pixels>, window: &Window) -> Option<(Target, Bounds<Pixels>, Bounds<Pixels>)> {
        if self.sequence.as_ref().is_some_and(|s| s.grid) {
            let camera = self.sequence_camera_under(p, window.is_fullscreen())?;
            let (cell, shape) = self.sequence_cell_of(camera, window.is_fullscreen())?;
            let zoom = self.zoom_of(Target::Camera(camera));
            return Some((Target::Camera(camera), cell, super::render::video_rect(cell, shape, Aspect::Auto, zoom)));
        }
        self.frame.as_ref()?;
        let area = self.video_bounds.get();
        area.contains(&p).then(|| {
            let target = self.main_zoom_target();
            let r = super::render::video_rect(area, self.frame_shape, self.aspect, self.zoom_of(target));
            (target, area, r)
        })
    }

    /// Ctrl and the wheel over the picture: zoomed around the pointer.
    pub(super) fn zoom_wheel(&mut self, p: Point<Pixels>, steps: f32, window: &Window, cx: &mut Context<Self>) {
        let Some((target, area, r)) = self.zoom_under(p, window) else { return };
        let zoom = self.zoom_of(target);
        let scale = (zoom.scale * STEP.powf(steps)).clamp(1.0_f32.min(zoom.scale), MOST);
        let next = if scale <= 1.001 { NONE } else { zoom.around(area, r, p, scale) };
        self.set_zoom_of(target, next, cx);
    }

    /// What the wheel over the picture does, by what plays: a multicam
    /// sequence, a video without sound, anything else.
    pub(super) fn wheel_action(&self) -> crate::settings::ScrollAction {
        if self.sequence.is_some() {
            return self.settings.scroll_action_multicam;
        }
        let silent_video = self.player.with_state(|s| {
            s.media
                .as_ref()
                .is_some_and(|m| m.has_video() && m.tracks_of(crate::engine::TrackKind::Audio).next().is_none())
        });
        if silent_video { self.settings.scroll_action_silent } else { self.settings.scroll_action }
    }

    /// The keys: in or out by a step around the middle of what shows.
    pub(super) fn zoom_step(&mut self, by: f32, cx: &mut Context<Self>) {
        let target = self.zoom_target();
        let zoom = self.zoom_of(target);
        let scale = (zoom.scale * by).clamp(LEAST, MOST);
        let next = if (scale - 1.0).abs() < 0.02 { Zoom { scale: 1.0, ..NONE } } else { Zoom { scale, ..zoom } };
        self.set_zoom_of(target, next, cx);
        self.osd(format!("Zoom {:.0}%", next.scale * 100.0), cx);
    }

    /// Zoomed to `scale` (the View menu), around what shows.
    pub(super) fn zoom_to(&mut self, scale: f32, cx: &mut Context<Self>) {
        let target = self.zoom_target();
        let zoom = self.zoom_of(target);
        let next = if (scale - 1.0).abs() < 0.001 { NONE } else { Zoom { scale, ..zoom } };
        self.set_zoom_of(target, next, cx);
    }

    pub(super) fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.zoom_step(STEP, cx);
    }

    pub(super) fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.zoom_step(1.0 / STEP, cx);
    }

    /// The whole picture again (the one the keys zoom).
    pub(super) fn zoom_reset(&mut self, cx: &mut Context<Self>) {
        let target = self.zoom_target();
        self.set_zoom_of(target, NONE, cx);
    }

    /// A left press on the picture: held when it is zoomed (it is dragged,
    /// or its overview points where to look). `true`: taken.
    pub(super) fn zoom_press(&mut self, p: Point<Pixels>, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some((target, area, r)) = self.zoom_under(p, window) else { return false };
        let zoom = self.zoom_of(target);
        if !zoom.zoomed() {
            return false;
        }
        let shape = f32::from(r.size.width) as f64 / f32::from(r.size.height).max(1.0) as f64;
        let overview = overview_rect(area, shape).is_some_and(|o| o.contains(&p));
        self.zoom_hold = Some(Hold { target, overview, last: p, moved: overview });
        if overview {
            self.zoom_overview_to(target, area, r, p, cx);
        }
        true
    }

    fn zoom_overview_to(
        &mut self,
        target: Target,
        area: Bounds<Pixels>,
        r: Bounds<Pixels>,
        p: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let shape = f32::from(r.size.width) as f64 / f32::from(r.size.height).max(1.0) as f64;
        let Some(o) = overview_rect(area, shape) else { return };
        let f = (
            ((f32::from(p.x) - f32::from(o.origin.x)) / f32::from(o.size.width).max(1.0)).clamp(0.0, 1.0),
            ((f32::from(p.y) - f32::from(o.origin.y)) / f32::from(o.size.height).max(1.0)).clamp(0.0, 1.0),
        );
        let next = self.zoom_of(target).centred_on(area, r, f);
        self.set_zoom_of(target, next, cx);
    }

    /// The pointer moved: a held zoomed picture follows it. `true`: taken.
    pub(super) fn zoom_drag(
        &mut self,
        p: Point<Pixels>,
        pressed: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(hold) = self.zoom_hold.as_mut() else { return false };
        if !pressed {
            self.zoom_hold = None;
            return false;
        }
        let (dx, dy) = (f32::from(p.x - hold.last.x), f32::from(p.y - hold.last.y));
        if !hold.moved && dx * dx + dy * dy < 16.0 {
            return true;
        }
        hold.moved = true;
        hold.last = p;
        let (target, overview) = (hold.target, hold.overview);
        let area_and_rect = match target {
            Target::Camera(camera) if self.sequence.as_ref().is_some_and(|s| s.grid) => {
                self.sequence_cell_of(camera, window.is_fullscreen()).map(|(cell, shape)| {
                    (cell, super::render::video_rect(cell, shape, Aspect::Auto, self.zoom_of(target)))
                })
            }
            _ => {
                let area = self.video_bounds.get();
                Some((area, super::render::video_rect(area, self.frame_shape, self.aspect, self.zoom_of(target))))
            }
        };
        let Some((area, r)) = area_and_rect else { return true };
        if overview {
            self.zoom_overview_to(target, area, r, p, cx);
        } else {
            let next = self.zoom_of(target).pan(area, r, dx, dy);
            self.set_zoom_of(target, next, cx);
        }
        true
    }

    /// The press ends: whether it was a drag (no click then).
    pub(super) fn zoom_release(&mut self) -> bool {
        self.zoom_hold.take().is_some_and(|h| h.moved)
    }

    /// Every picture on screen: the grid's cameras, or the main picture.
    fn zoom_shown(&self) -> Vec<Target> {
        match self.sequence.as_ref() {
            Some(seq) if seq.grid => seq.grid_cameras().into_iter().map(Target::Camera).collect(),
            _ => vec![self.main_zoom_target()],
        }
    }

    /// The zoom button's label: the chosen picture's zoom, shown while any
    /// picture on screen is zoomed (none while all are whole), and always
    /// in a multicam sequence.
    pub(super) fn zoom_label(&self) -> Option<String> {
        let any = self.sequence.is_some()
            || self.zoom_shown().into_iter().any(|t| (self.zoom_of(t).scale - 1.0).abs() > 0.001);
        let own = self.zoom_of(self.zoom_target()).scale;
        any.then(|| format!("{:.0}%", own * 100.0))
    }

    /// The zoom button's menu (right-click): sizes for the chosen picture
    /// (below 100% not for surveillance cameras), and in a sequence the
    /// cameras zoomed together.
    pub(super) fn zoom_menu(&self) -> Vec<super::menu::MenuItem> {
        use super::menu::MenuItem as M;
        let surveillance = self.sequence.as_ref().is_some_and(|s| s.surveillance());
        let now = self.zoom_of(self.zoom_target()).scale;
        let sizes: &[f32] = if surveillance { &[1.0, 1.5, 2.0, 3.0, 4.0] } else { &[0.25, 0.5, 1.0, 1.5, 2.0, 4.0] };
        let mut items: Vec<M> = sizes
            .iter()
            .map(|&z| {
                M::action(format!("{:.0}%", z * 100.0), move |this, _, cx| this.zoom_to(z, cx))
                    .selected((now - z).abs() < 0.005)
            })
            .collect();
        if self.sequence.is_some() {
            let linked = self.settings.link_camera_zoom;
            items.push(M::Separator);
            items.push(M::action("Link cameras", move |this, _, cx| this.toggle_zoom_link(cx)).checked(linked));
        }
        items
    }

    /// Cameras zoomed together, or each on its own again; linking gives
    /// every camera the chosen one's zoom.
    fn toggle_zoom_link(&mut self, cx: &mut Context<Self>) {
        self.settings.link_camera_zoom = !self.settings.link_camera_zoom;
        self.settings.save();
        if self.settings.link_camera_zoom {
            let target = self.zoom_target();
            let zoom = self.zoom_of(target);
            self.set_zoom_of(target, zoom, cx);
        }
        cx.notify();
    }

    /// The zoom button: the chosen picture whole again; when it is, every
    /// picture on screen.
    pub(super) fn zoom_button(&mut self, cx: &mut Context<Self>) {
        let target = self.zoom_target();
        if (self.zoom_of(target).scale - 1.0).abs() > 0.001 {
            return self.set_zoom_of(target, NONE, cx);
        }
        for target in self.zoom_shown() {
            self.set_zoom_of(target, NONE, cx);
        }
    }

    /// How much larger than its area a picture zoomed by `scale` is
    /// prepared: up to its own size (or twice the area), beyond that
    /// enlarged as it is drawn.
    pub(super) fn zoom_prepared(scale: f32, source_w: u32, area_w: f32) -> f32 {
        let own = if area_w > 0.0 { source_w as f32 / area_w } else { 1.0 };
        scale.min(own.max(2.0)).max(scale.min(1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(500.)))
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer() {
        let a = area();
        let r = super::super::render::video_rect(a, 2.0, Aspect::Auto, NONE);
        let p = point(px(800.), px(100.));
        let z = NONE.around(a, r, p, 3.0);
        let r2 = super::super::render::video_rect(a, 2.0, Aspect::Auto, z);
        let f = |r: Bounds<Pixels>| {
            (
                (f32::from(p.x) - f32::from(r.origin.x)) / f32::from(r.size.width),
                (f32::from(p.y) - f32::from(r.origin.y)) / f32::from(r.size.height),
            )
        };
        let (a0, a1) = (f(r), f(r2));
        assert!((a0.0 - a1.0).abs() < 0.002 && (a0.1 - a1.1).abs() < 0.002, "{a0:?} {a1:?}");
    }

    #[test]
    fn a_zoomed_picture_never_leaves_the_area_empty() {
        let a = area();
        let z = Zoom { scale: 2.0, at: (0.0, 1.0) };
        let r = super::super::render::video_rect(a, 2.0, Aspect::Auto, z);
        assert_eq!(f32::from(r.left()), 0.0);
        assert_eq!(f32::from(r.bottom()), 500.0);
        let moved = z.pan(a, r, -5000.0, 0.0);
        let r = super::super::render::video_rect(a, 2.0, Aspect::Auto, moved);
        assert_eq!(f32::from(r.right()), 1000.0);
        let v = visible(a, r);
        assert!((v.size.width - 0.5).abs() < 0.01);
    }
}
