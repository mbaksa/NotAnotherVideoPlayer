//! The heights of the strips between the visualization and the seek track
//! (keyframes, normalization), set by hand: right-click a strip › Adjust
//! Strip Heights turns their top edges into handles (the pointer turns
//! into an up-down arrow over one, the edge shows in the accent) until Done
//! (a button over the strips, or the menu again). Only while adjusting, so
//! the strips stay easy to click and scrub otherwise. Kept in the settings.

use super::menu::MenuItem as M;
use super::player::PlayerView;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Strip {
    Keyframes,
    Normalization,
}

/// The heights allowed (logical px).
const KEYFRAMES: (f32, f32) = (4.0, 30.0);
const NORMALIZATION: (f32, f32) = (10.0, 90.0);
/// How near an edge the pointer takes it (px).
const GRAB: f32 = 4.0;

#[derive(Default)]
pub(super) struct StripAdjust {
    pub on: bool,
    pub hover: Option<Strip>,
    /// The strip held: its height and the pointer's y when pressed.
    held: Option<(Strip, f32, f32)>,
    /// The overlay's bounds (the strips' area).
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

/// Where the strips' top edges are, up from the track's top (px), as laid
/// out in the seek bar: keyframes right above the track, normalization
/// above them.
fn edges(keyframes: Option<f32>, normalization: Option<f32>) -> Vec<(Strip, f32)> {
    let mut out = Vec::new();
    let mut below = 0.0;
    if let Some(k) = keyframes {
        out.push((Strip::Keyframes, k));
        below = k + 2.0;
    }
    if let Some(n) = normalization {
        out.push((Strip::Normalization, below + 1.0 + n));
    }
    out
}

impl PlayerView {
    pub(super) fn keyframe_strip_height(&self) -> f32 {
        self.settings.keyframe_strip_height.clamp(KEYFRAMES.0, KEYFRAMES.1)
    }

    pub(super) fn normalization_strip_height(&self) -> f32 {
        self.settings.normalization_strip_height.clamp(NORMALIZATION.0, NORMALIZATION.1)
    }

    fn shown_strips(&self) -> (Option<f32>, Option<f32>) {
        (
            self.keyframe_strip_shown().then(|| self.keyframe_strip_height()),
            self.normalization_strip_shown().then(|| self.normalization_strip_height()),
        )
    }

    /// Whether any strip shows (something to adjust).
    pub(super) fn any_strip_shown(&self) -> bool {
        let (k, n) = self.shown_strips();
        k.is_some() || n.is_some()
    }

    pub(super) fn toggle_strip_adjust(&mut self, cx: &mut Context<Self>) {
        self.strips.on = !self.strips.on;
        self.strips.hover = None;
        self.strips.held = None;
        cx.notify();
    }

    /// The right-click menu of the strips.
    pub(super) fn strip_menu(&self) -> Vec<M> {
        vec![
            M::action(
                if self.strips.on { "Done Adjusting Strip Heights" } else { "Adjust Strip Heights" },
                |this, _, cx| this.toggle_strip_adjust(cx),
            ),
            M::Separator,
            // Top to bottom, as they lie above the track.
            M::action("Normalization", |this, _, cx| {
                this.settings.show_normalization_strip = !this.settings.show_normalization_strip;
                this.apply_settings(cx);
            })
            .checked(self.settings.show_normalization_strip),
            M::action("Keyframes", |this, _, cx| this.toggle_show_keyframes(cx)).checked(self.settings.show_keyframes),
        ]
    }

    /// The strip whose top edge is at `y` (window px), if any.
    fn strip_edge_at(&self, y: Pixels) -> Option<Strip> {
        let b = self.strips.bounds.get();
        let up = f32::from(b.bottom() - y);
        let (k, n) = self.shown_strips();
        // The upper one wins where they are close.
        edges(k, n).into_iter().rev().find(|(_, e)| (up - e).abs() <= GRAB).map(|(s, _)| s)
    }

    fn set_strip_height(&mut self, strip: Strip, h: f32) {
        match strip {
            Strip::Keyframes => self.settings.keyframe_strip_height = h.clamp(KEYFRAMES.0, KEYFRAMES.1).round(),
            Strip::Normalization => {
                self.settings.normalization_strip_height = h.clamp(NORMALIZATION.0, NORMALIZATION.1).round()
            }
        }
    }

    /// While adjusting: over the strips (from the track's top up `height`
    /// px), the handles, the edge shown and the Done button.
    pub(super) fn strip_adjust_overlay(&self, height: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.strips.on || !self.any_strip_shown() {
            return None;
        }
        let t = self.theme;
        let bounds = self.strips.bounds.clone();
        let (k, n) = self.shown_strips();
        let lit = self.strips.held.map(|(s, _, _)| s).or(self.strips.hover);
        let line = lit.and_then(|s| edges(k, n).into_iter().find(|(e, _)| *e == s)).map(|(_, up)| up);
        let held = self.strips.held.is_some();
        let view = cx.entity().downgrade();
        Some(
            div()
                .id("strip-adjust")
                .absolute()
                .left_0()
                .bottom(px(18.))
                .w_full()
                .h(px(height))
                .when(lit.is_some(), |d| d.cursor(CursorStyle::ResizeUpDown))
                .child(
                    canvas(
                        move |b, _, _| bounds.set(b),
                        move |_, _, window, _| {
                            if !held {
                                return;
                            }
                            let (moved, up) = (view.clone(), view.clone());
                            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                                if phase != DispatchPhase::Bubble {
                                    return;
                                }
                                let _ = moved.update(cx, |this, cx| {
                                    let Some((strip, y0, h0)) = this.strips.held else { return };
                                    if ev.pressed_button != Some(MouseButton::Left) {
                                        this.strips.held = None;
                                        this.apply_settings(cx);
                                        return cx.notify();
                                    }
                                    this.set_strip_height(strip, h0 + (y0 - f32::from(ev.position.y)));
                                    cx.notify();
                                });
                            });
                            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                                if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
                                    return;
                                }
                                let _ = up.update(cx, |this, cx| {
                                    if this.strips.held.take().is_some() {
                                        this.apply_settings(cx);
                                        cx.notify();
                                    }
                                });
                            });
                        },
                    )
                    .absolute()
                    .size_full(),
                )
                .children(line.map(|up| div().absolute().left_0().w_full().h(px(2.)).bottom(px(up - 1.0)).bg(t.accent)))
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                    if this.strips.held.is_some() {
                        return;
                    }
                    let hover = this.strip_edge_at(ev.position.y);
                    if hover != this.strips.hover {
                        this.strips.hover = hover;
                        cx.notify();
                    }
                }))
                .on_hover(cx.listener(|this, h: &bool, _, cx| {
                    if !*h && this.strips.held.is_none() && this.strips.hover.take().is_some() {
                        cx.notify();
                    }
                }))
                // No seeking on the strips while adjusting.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        if let Some(strip) = this.strip_edge_at(ev.position.y) {
                            let h = match strip {
                                Strip::Keyframes => this.keyframe_strip_height(),
                                Strip::Normalization => this.normalization_strip_height(),
                            };
                            this.strips.held = Some((strip, f32::from(ev.position.y), h));
                            this.strips.hover = Some(strip);
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div().absolute().right(px(8.)).bottom(px(height + 4.)).child(
                        self.text_button(
                            "strip-adjust-done",
                            "Done Adjusting Strip Heights",
                            true,
                            |this, _, _, cx| this.toggle_strip_adjust(cx),
                            cx,
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                    ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Strip, edges};

    #[test]
    fn edges_stack_up_from_the_track() {
        assert_eq!(edges(Some(7.0), Some(22.0)), vec![(Strip::Keyframes, 7.0), (Strip::Normalization, 32.0)]);
        assert_eq!(edges(None, Some(22.0)), vec![(Strip::Normalization, 23.0)]);
        assert!(edges(None, None).is_empty());
    }
}
