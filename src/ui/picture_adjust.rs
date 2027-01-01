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

    /// The Picture tab of the looks window: the levels, then each setting
    /// on a line (name, slider, value); and the height it wants.
    pub(super) fn picture_panel(&self, cx: &mut Context<Self>) -> (AnyElement, f32) {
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
        let line = || div().h(px(LINE)).flex().items_center().gap_2().text_size(px(12.));
        let heading = |title: &str| {
            div()
                .pt_2()
                .pb_1()
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.accent)
                .child(title.to_uppercase())
        };
        let slider = |this: &Self,
                      id: &'static str,
                      label: &str,
                      value: f32,
                      (lo, hi): (f32, f32),
                      set: fn(&mut PictureAdjust, f32),
                      cx: &mut Context<Self>| {
            let at = move |v: f32| ((lo + v * (hi - lo)) * 100.0).round() / 100.0;
            let release: super::player::SliderFn =
                Rc::new(move |this, v, _, cx| this.picture_change(|p| set(p, at(v)), true, cx));
            line()
                .child(div().w(px(LABEL_W)).flex_none().child(label.to_owned()))
                .child(div().flex_1().child(this.slider_with_release(
                    id,
                    (value - lo) / (hi - lo),
                    false,
                    this.theme,
                    move |this, v, _, cx| this.picture_change(|p| set(p, at(v)), false, cx),
                    Some(release),
                    cx,
                )))
                .child(div().w(px(40.)).flex_none().text_right().text_color(t.text_dim).child(format!("{value:.2}")))
        };
        let toggle = |this: &Self,
                      id: &'static str,
                      label: &str,
                      on: bool,
                      flip: fn(&mut PictureAdjust),
                      cx: &mut Context<Self>| {
            line().child(div().flex_1().child(label.to_owned())).child(this.toggle(
                format!("picture-{id}"),
                on,
                move |this, cx| this.picture_change(flip, true, cx),
                cx,
            ))
        };
        let body = div()
            .id("picture-panel")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .pb_3()
            .flex()
            .flex_col()
            .child(div().pt_2().child(chain))
            .child(div().pt_1().text_size(px(11.)).text_color(t.text_dim).child(status))
            .child(heading("Color"))
            .child(slider(
                self,
                "picture-brightness",
                "Brightness",
                a.brightness,
                (-1.0, 1.0),
                |a, v| a.brightness = v,
                cx,
            ))
            .child(slider(self, "picture-contrast", "Contrast", a.contrast, (0.0, 2.0), |a, v| a.contrast = v, cx))
            .child(slider(
                self,
                "picture-saturation",
                "Saturation",
                a.saturation,
                (0.0, 3.0),
                |a, v| a.saturation = v,
                cx,
            ))
            .child(slider(self, "picture-gamma", "Gamma", a.gamma, (0.1, 3.0), |a, v| a.gamma = v, cx))
            .child(slider(self, "picture-hue", "Hue (°)", a.hue, (-180.0, 180.0), |a, v| a.hue = v, cx))
            .child(heading("Enhancement"))
            .child(slider(self, "picture-sharpen", "Sharpen", a.sharpen, (0.0, 2.0), |a, v| a.sharpen = v, cx))
            .child(toggle(self, "denoise", "Reduce noise", a.denoise, |a| a.denoise = !a.denoise, cx))
            .child(toggle(self, "gray", "Grayscale", a.grayscale, |a| a.grayscale = !a.grayscale, cx))
            .child(toggle(self, "negate", "Invert colors", a.negate, |a| a.negate = !a.negate, cx))
            .child(div().pt_2().child(self.text_button(
                "picture-reset",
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
            )));
        // Tabs, levels, status, two headings, nine lines, the button.
        let wanted = 40. + 32. + 20. + 2. * 30. + 9. * LINE + 50.;
        (body.into_any_element(), wanted)
    }
}

/// A setting's line, and its name's width.
const LINE: f32 = 30.;
const LABEL_W: f32 = 78.;
