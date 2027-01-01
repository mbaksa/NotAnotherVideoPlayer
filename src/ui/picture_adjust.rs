//! Effects & Filters › Picture: the picture's color and enhancement, set
//! per file, folder, camera, sequence, playlist, collection or for
//! everything, inherited down the chain like the creative look
//! (`levels`). The engine takes each file's own (`media_settings`), so
//! gapless items and a sequence's cameras get theirs too.

use super::levels::{At, Chosen, Inherited};
use super::player::PlayerView;
use crate::engine::PictureAdjust;
use gpui::*;
use std::rc::Rc;

fn own(o: &crate::media_overrides::Overrides) -> Option<PictureAdjust> {
    o.picture.clone()
}
fn global(s: &crate::settings::Settings) -> PictureAdjust {
    s.picture_adjust.clone()
}
fn set_own(o: &mut crate::media_overrides::Overrides, v: Option<PictureAdjust>) {
    o.picture = v;
}
fn set_global(s: &mut crate::settings::Settings, v: Option<PictureAdjust>) {
    s.picture_adjust = v.unwrap_or_default();
}

/// What the picture settings change, in a few words.
fn describe(_: &PlayerView, p: &PictureAdjust) -> String {
    let n = PictureAdjust::default();
    let mut parts = Vec::new();
    let mut num = |name: &str, v: f32, neutral: f32| {
        if (v - neutral).abs() > 0.004 {
            parts.push(format!("{name} {v:.2}"));
        }
    };
    num("Brightness", p.brightness, n.brightness);
    num("Contrast", p.contrast, n.contrast);
    num("Saturation", p.saturation, n.saturation);
    num("Gamma", p.gamma, n.gamma);
    num("Hue", p.hue, n.hue);
    num("Sharpen", p.sharpen, n.sharpen);
    for (on, name) in [(p.denoise, "Reduce noise"), (p.grayscale, "Grayscale"), (p.negate, "Inverted")] {
        if on {
            parts.push(name.to_owned());
        }
    }
    if parts.is_empty() { "unchanged".to_owned() } else { parts.join(", ") }
}

const PICTURE: Inherited<PictureAdjust> =
    Inherited { a: "picture settings", the: "the picture settings", own, global, describe };

impl PlayerView {
    fn picture_levels(&self) -> Vec<(String, At)> {
        self.chain_levels(self.looks_file().as_deref())
    }

    fn picture_at(&self) -> At {
        self.chain_at(&self.picture_levels(), &self.picture_level, self.looks_file().as_deref(), &PICTURE)
    }

    /// The level edited and the settings that apply there.
    fn picture_values(&self) -> (At, PictureAdjust) {
        let levels = self.picture_levels();
        let at = self.picture_at();
        let value = self.chain_effective(&levels, &at, &PICTURE);
        (at, value)
    }

    /// Sets the settings at the level edited (it gets settings of its own)
    /// and shows them: playing at the next picture, paused at once.
    fn picture_set(&mut self, value: Option<PictureAdjust>, save: bool, cx: &mut Context<Self>) {
        let at = self.picture_at();
        self.chain_set(&at, value, set_own, set_global, save, cx);
        if self.sequence.is_some() {
            self.media_settings_changed(cx);
        } else if self.player.is_active() && self.player.paused() {
            let t = self.player.position();
            self.player.seek(t, false, true);
        }
        cx.notify();
    }

    fn picture_change(&mut self, change: impl FnOnce(&mut PictureAdjust), save: bool, cx: &mut Context<Self>) {
        let (_, mut value) = self.picture_values();
        change(&mut value);
        self.picture_set(Some(value), save, cx);
    }

    /// The Picture tab.
    pub(super) fn picture_pane(&self, cx: &mut Context<Self>) -> Div {
        let levels = self.picture_levels();
        let (at, a) = self.picture_values();
        let choose: super::levels::ChooseFn = Rc::new(|this, at, cx| {
            this.picture_level = Chosen { at: Some(at), file: this.looks_file() };
            cx.notify();
        });
        let switch: super::levels::SwitchFn = Rc::new(|this, cx| {
            let levels = this.picture_levels();
            let at = this.picture_at();
            let value = if this.chain_own(&at, &PICTURE).is_some() {
                None
            } else {
                Some(this.chain_from_above(&levels, &at, &PICTURE).1)
            };
            this.picture_set(value, true, cx);
        });
        let chain = self.chain_row("picture", &levels, &at, &PICTURE, choose, switch, cx);
        let status = self.chain_status(&levels, &at, &PICTURE);
        let t = self.theme;
        let slider = |this: &Self,
                      id: &'static str,
                      label: &str,
                      value: f32,
                      (lo, hi): (f32, f32),
                      set: fn(&mut PictureAdjust, f32),
                      cx: &mut Context<Self>| {
            let release: super::player::SliderFn = Rc::new(move |this, v, _, cx| {
                this.picture_change(|p| set(p, ((lo + v * (hi - lo)) * 100.0).round() / 100.0), true, cx);
            });
            this.row(
                &format!("{label}  {value:.2}"),
                None,
                div()
                    .w(px(260.))
                    .child(this.slider_with_release(
                        id,
                        (value - lo) / (hi - lo),
                        false,
                        this.theme,
                        move |this, v, _, cx| {
                            this.picture_change(|p| set(p, ((lo + v * (hi - lo)) * 100.0).round() / 100.0), false, cx);
                        },
                        Some(release),
                        cx,
                    ))
                    .into_any_element(),
            )
        };
        let toggle = |this: &Self,
                      id: &'static str,
                      label: &str,
                      on: bool,
                      flip: fn(&mut PictureAdjust),
                      cx: &mut Context<Self>| {
            this.toggle_row(id, label, None, on, move |this, cx| this.picture_change(flip, true, cx), cx)
        };
        div()
            .flex()
            .flex_col()
            .child(div().pt_2().flex().items_center().child(chain))
            .child(div().pt_1().text_size(px(12.)).text_color(t.text_dim).child(status))
            .child(self.section("Color"))
            .child(slider(self, "brightness", "Brightness", a.brightness, (-1.0, 1.0), |a, v| a.brightness = v, cx))
            .child(slider(self, "contrast", "Contrast", a.contrast, (0.0, 2.0), |a, v| a.contrast = v, cx))
            .child(slider(self, "saturation", "Saturation", a.saturation, (0.0, 3.0), |a, v| a.saturation = v, cx))
            .child(slider(self, "gamma", "Gamma", a.gamma, (0.1, 3.0), |a, v| a.gamma = v, cx))
            .child(slider(self, "hue", "Hue (°)", a.hue, (-180.0, 180.0), |a, v| a.hue = v, cx))
            .child(self.section("Enhancement"))
            .child(slider(self, "sharpen", "Sharpen", a.sharpen, (0.0, 2.0), |a, v| a.sharpen = v, cx))
            .child(toggle(self, "denoise", "Reduce noise", a.denoise, |a| a.denoise = !a.denoise, cx))
            .child(toggle(self, "gray", "Grayscale", a.grayscale, |a| a.grayscale = !a.grayscale, cx))
            .child(toggle(self, "negate", "Invert colors", a.negate, |a| a.negate = !a.negate, cx))
            .child(div().pt_3().child(self.text_button(
                "adj-reset",
                "Reset picture",
                false,
                |this, _, _, cx| {
                    // Unchanged here: inherited when what is above is
                    // unchanged too, else unchanged of its own.
                    let levels = this.picture_levels();
                    let at = this.picture_at();
                    let above = this.chain_from_above(&levels, &at, &PICTURE).1;
                    let value = (!above.is_neutral() || at == At::Everything).then(PictureAdjust::default);
                    this.picture_set(value, true, cx);
                },
                cx,
            )))
    }
}
