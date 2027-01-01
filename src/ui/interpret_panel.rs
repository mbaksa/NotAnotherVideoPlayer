//! The looks window's Interpret Footage tab: how the file is read, before
//! any look: the color transform of log footage, its exposure
//! compensation, deinterlacing, and how loud its sound plays. Each is set per file,
//! folder, camera, sequence, playlist, collection or Global and inherited
//! like the look, with the same chain of levels (`levels`), each its own.

use super::levels::{At, Chosen, Inherited};
use super::menu::MenuItem as M;
use super::player::PlayerView;
use crate::engine::Deinterlace;
use crate::engine::color::ColorTransform;
use crate::engine::loudness::Leveling;
use crate::media_overrides::Overrides;
use crate::settings::Settings;
use gpui::*;
use std::rc::Rc;

/// The levels chosen for each setting of the tab.
#[derive(Clone, Default)]
pub(super) struct InterpretLevels {
    transform: Chosen,
    exposure: Chosen,
    deinterlace: Chosen,
    leveling: Chosen,
}

fn transform_own(o: &Overrides) -> Option<ColorTransform> {
    o.color.clone()
}
fn transform_global(s: &Settings) -> ColorTransform {
    s.color_transform.clone()
}
fn transform_set_own(o: &mut Overrides, v: Option<ColorTransform>) {
    o.color = v;
}
fn transform_set_global(s: &mut Settings, v: Option<ColorTransform>) {
    s.color_transform = v.unwrap_or_default();
}
/// A transform as it applies to the file playing (Automatic says what
/// the camera's metadata gives).
fn transform_describe(v: &PlayerView, t: &ColorTransform) -> String {
    if *t != ColorTransform::Auto {
        return t.label();
    }
    let detected = v.player.state().media.and_then(|m| {
        let c = m.camera.as_ref()?;
        crate::engine::color::from_camera(c.capture_gamma.as_deref(), c.capture_gamut.as_deref())
    });
    match detected {
        Some((curve, gamut)) => format!("Automatic: {}", ColorTransform::Log { curve, gamut }.label()),
        None => "Automatic: not log".to_owned(),
    }
}
const TRANSFORM: Inherited<ColorTransform> = Inherited {
    a: "a color transform",
    the: "the color transform",
    own: transform_own,
    global: transform_global,
    describe: transform_describe,
};

fn exposure_own(o: &Overrides) -> Option<f32> {
    o.exposure
}
fn exposure_global(s: &Settings) -> f32 {
    s.log_exposure
}
fn exposure_set_own(o: &mut Overrides, v: Option<f32>) {
    o.exposure = v;
}
fn exposure_set_global(s: &mut Settings, v: Option<f32>) {
    s.log_exposure = v.unwrap_or(0.0);
}
fn exposure_describe(_: &PlayerView, ev: &f32) -> String {
    format!("{} EV", crate::engine::color::format_stops(*ev))
}
const EXPOSURE: Inherited<f32> = Inherited {
    a: "an exposure",
    the: "the exposure",
    own: exposure_own,
    global: exposure_global,
    describe: exposure_describe,
};

fn deinterlace_own(o: &Overrides) -> Option<Deinterlace> {
    o.deinterlace
}
fn deinterlace_global(s: &Settings) -> Deinterlace {
    s.deinterlace
}
fn deinterlace_set_own(o: &mut Overrides, v: Option<Deinterlace>) {
    o.deinterlace = v;
}
fn deinterlace_set_global(s: &mut Settings, v: Option<Deinterlace>) {
    s.deinterlace = v.unwrap_or(Deinterlace::Auto);
}
fn deinterlace_name(d: Deinterlace) -> &'static str {
    match d {
        Deinterlace::Auto => "Automatic",
        Deinterlace::On => "Always",
        Deinterlace::Off => "Off",
    }
}
fn deinterlace_describe(_: &PlayerView, d: &Deinterlace) -> String {
    deinterlace_name(*d).to_owned()
}
const DEINTERLACE: Inherited<Deinterlace> = Inherited {
    a: "a deinterlacing choice",
    the: "the deinterlacing",
    own: deinterlace_own,
    global: deinterlace_global,
    describe: deinterlace_describe,
};

/// Gives the level chosen a value of its own.
type Pick<T> = Rc<dyn Fn(&mut PlayerView, T, &mut Context<PlayerView>)>;

fn leveling_own(o: &Overrides) -> Option<Leveling> {
    o.leveling
}
fn leveling_global(s: &Settings) -> Leveling {
    s.leveling
}
fn leveling_set_own(o: &mut Overrides, v: Option<Leveling>) {
    o.leveling = v;
}
fn leveling_set_global(s: &mut Settings, v: Option<Leveling>) {
    s.leveling = v.unwrap_or_default();
}
fn leveling_describe(v: &PlayerView, l: &Leveling) -> String {
    match l {
        Leveling::Normalized => format!("Normalized ({} LUFS)", fmt_db(v.settings.loudness_target)),
        Leveling::AsRecorded => "As recorded".to_owned(),
        Leveling::Gain { db } => format!("{} dB", fmt_db(*db)),
    }
}
/// A number of decibels with its sign, a minus sign proper.
fn fmt_db(db: f32) -> String {
    let rounded = (db * 10.0).round() / 10.0;
    let text = if rounded.fract() == 0.0 { format!("{:.0}", rounded.abs()) } else { format!("{:.1}", rounded.abs()) };
    match rounded {
        r if r > 0.0 => format!("+{text}"),
        r if r < 0.0 => format!("\u{2212}{text}"),
        _ => text,
    }
}
const LEVELING: Inherited<Leveling> = Inherited {
    a: "a sound level",
    the: "the sound level",
    own: leveling_own,
    global: leveling_global,
    describe: leveling_describe,
};

/// Gains offered to set by hand (dB).
const GAINS: [f32; 15] = [12.0, 9.0, 6.0, 4.0, 3.0, 2.0, 1.0, -1.0, -2.0, -3.0, -4.0, -6.0, -9.0, -12.0, -18.0];

/// Which of the tab's settings.
#[derive(Clone, Copy)]
enum Which {
    Transform,
    Exposure,
    Deinterlace,
    Leveling,
}

impl PlayerView {
    /// The file the tab sets things for: the one playing, sound files too.
    fn interpret_file(&self) -> Option<std::path::PathBuf> {
        self.sequence_chosen_player().with_state(|s| match &s.source {
            Some(crate::engine::MediaSource::File(p)) => Some(p.clone()),
            _ => None,
        })
    }

    /// The playing file's measured loudness and the gain normalizing gives
    /// it, once measured.
    fn playing_loudness(&self) -> Option<(crate::engine::loudness::Loudness, f32)> {
        let (file, stream) = self.sequence_chosen_player().with_state(|s| {
            let Some(crate::engine::MediaSource::File(p)) = &s.source else { return None };
            let Some(crate::engine::TrackId::Stream(i)) = s.selected.audio else { return None };
            Some((p.clone(), i))
        })?;
        let l = crate::engine::loudness::cached(&file, stream, &self.settings.thumbnail_cache_dir())?;
        Some((
            l,
            crate::engine::loudness::gain_db(l, self.settings.loudness_target, self.settings.loudness_most_limiting()),
        ))
    }

    fn interpret_chosen(&self, which: Which) -> &Chosen {
        match which {
            Which::Transform => &self.interpret_levels.transform,
            Which::Exposure => &self.interpret_levels.exposure,
            Which::Deinterlace => &self.interpret_levels.deinterlace,
            Which::Leveling => &self.interpret_levels.leveling,
        }
    }

    fn interpret_choose(&mut self, which: Which, at: At) {
        let chosen = Chosen { at: Some(at), file: self.interpret_file() };
        match which {
            Which::Transform => self.interpret_levels.transform = chosen,
            Which::Exposure => self.interpret_levels.exposure = chosen,
            Which::Deinterlace => self.interpret_levels.deinterlace = chosen,
            Which::Leveling => self.interpret_levels.leveling = chosen,
        }
    }

    /// A setting changed: shown at once (a paused picture made again),
    /// sequences' lanes and cameras recolored.
    fn interpret_changed(&mut self, cx: &mut Context<Self>) {
        self.media_settings_changed(cx);
        self.sequence_colors_changed(cx);
        cx.notify();
    }

    /// One setting's section: its heading, chain of levels, where its value
    /// comes from, and a list of its choices for the level chosen.
    #[allow(clippy::too_many_arguments)]
    fn interpret_section<T: Clone + PartialEq + 'static>(
        &self,
        which: Which,
        id: &'static str,
        title: &str,
        f: &'static Inherited<T>,
        set_own: fn(&mut Overrides, Option<T>),
        set_global: fn(&mut Settings, Option<T>),
        choices: impl Fn(&Self, Option<&T>, Pick<T>) -> Vec<M> + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = self.theme;
        let file = self.interpret_file();
        let levels = self.chain_levels(file.as_deref());
        let at = self.chain_at(&levels, self.interpret_chosen(which), file.as_deref(), f);
        let choose: super::levels::ChooseFn = Rc::new(move |this, at, cx| {
            this.interpret_choose(which, at);
            cx.notify();
        });
        let switch: super::levels::SwitchFn = Rc::new(move |this, cx| {
            let file = this.interpret_file();
            let levels = this.chain_levels(file.as_deref());
            let at = this.chain_at(&levels, this.interpret_chosen(which), file.as_deref(), f);
            let value =
                if this.chain_own(&at, f).is_some() { None } else { Some(this.chain_from_above(&levels, &at, f).1) };
            this.chain_set(&at, value, set_own, set_global, true, cx);
            this.interpret_changed(cx);
        });
        let chain = self.chain_row(id, &levels, &at, f, choose, switch, cx);
        let status = self.chain_status(&levels, &at, f);
        let value = self.chain_effective(&levels, &at, f);
        // Picking a choice gives the level chosen a value of its own.
        let pick: Pick<T> = Rc::new(move |this, v, cx| {
            let file = this.interpret_file();
            let levels = this.chain_levels(file.as_deref());
            let at = this.chain_at(&levels, this.interpret_chosen(which), file.as_deref(), f);
            this.chain_set(&at, Some(v), set_own, set_global, true, cx);
            this.interpret_changed(cx);
        });
        let own = self.chain_own(&at, f);
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .pt_3()
                    .pb_1()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.accent)
                    .child(title.to_uppercase()),
            )
            .child(chain)
            .child(div().pt_1().pb_1().text_size(px(11.)).text_color(t.text_dim).child(status))
            .child(self.menu_choice(
                &format!("{id}-choice"),
                (f.describe)(self, &value),
                None,
                move |this| choices(this, own.as_ref(), pick.clone()),
                cx,
            ))
    }

    /// The Interpret Footage tab, and the height it wants.
    pub(super) fn interpret_panel(&self, cx: &mut Context<Self>) -> (AnyElement, f32) {
        let transform = self.interpret_section(
            Which::Transform,
            "interpret-transform",
            "Color transform",
            &TRANSFORM,
            transform_set_own,
            transform_set_global,
            |this, own, pick| {
                let action = |t: ColorTransform| {
                    let pick = pick.clone();
                    move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| pick(this, t.clone(), cx)
                };
                let mut items = vec![
                    M::action(transform_describe(this, &ColorTransform::Auto), action(ColorTransform::Auto))
                        .selected(own == Some(&ColorTransform::Auto)),
                    M::action("Off", action(ColorTransform::Off)).selected(own == Some(&ColorTransform::Off)),
                    M::Separator,
                ];
                items.extend(super::menus::log_choices(own, &|t| action(t)));
                items.push(M::Separator);
                if let Some(ColorTransform::Lut { path }) = own {
                    items.push(
                        M::action(ColorTransform::Lut { path: path.clone() }.label(), |_, _, _| {}).selected(true),
                    );
                }
                let pick = pick.clone();
                items.push(M::action("LUT File (.cube)…", move |_, w, cx| {
                    let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                        files: true,
                        directories: false,
                        multiple: false,
                        prompt: Some("Use LUT".into()),
                    });
                    let pick = pick.clone();
                    cx.spawn_in(w, async move |this, cx| {
                        if let Ok(Ok(Some(p))) = rx.await
                            && let Some(path) = p.into_iter().next()
                        {
                            let _ = this.update(cx, |v, cx| pick(v, ColorTransform::Lut { path }, cx));
                        }
                    })
                    .detach();
                }));
                items
            },
            cx,
        );
        let exposure = self.interpret_section(
            Which::Exposure,
            "interpret-exposure",
            "Exposure (log footage)",
            &EXPOSURE,
            exposure_set_own,
            exposure_set_global,
            |this, own, pick| {
                (-9..=9)
                    .rev()
                    .map(|thirds| {
                        let ev = crate::engine::color::stops(thirds as f32 / 3.0);
                        let on = own.is_some_and(|o| crate::engine::color::stops(*o) == ev);
                        let pick = pick.clone();
                        M::action(exposure_describe(this, &ev), move |this, _, cx| pick(this, ev, cx)).selected(on)
                    })
                    .collect()
            },
            cx,
        );
        let deinterlace = self.interpret_section(
            Which::Deinterlace,
            "interpret-deinterlace",
            "Deinterlacing",
            &DEINTERLACE,
            deinterlace_set_own,
            deinterlace_set_global,
            |_, own, pick| {
                [Deinterlace::Auto, Deinterlace::On, Deinterlace::Off]
                    .into_iter()
                    .map(|d| {
                        let pick = pick.clone();
                        M::action(deinterlace_name(d), move |this, _, cx| pick(this, d, cx)).selected(own == Some(&d))
                    })
                    .collect()
            },
            cx,
        );
        let leveling = self.interpret_section(
            Which::Leveling,
            "interpret-leveling",
            "Sound level",
            &LEVELING,
            leveling_set_own,
            leveling_set_global,
            |this, own, pick| {
                let action = |l: Leveling| {
                    let pick = pick.clone();
                    move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| pick(this, l, cx)
                };
                let mut items = vec![
                    M::action(leveling_describe(this, &Leveling::Normalized), action(Leveling::Normalized))
                        .selected(own == Some(&Leveling::Normalized)),
                    M::action("As recorded", action(Leveling::AsRecorded)).selected(own == Some(&Leveling::AsRecorded)),
                    M::Separator,
                ];
                for db in GAINS {
                    let l = Leveling::Gain { db };
                    items.push(M::action(leveling_describe(this, &l), action(l)).selected(own == Some(&l)));
                }
                items
            },
            cx,
        );
        let measured = self.playing_loudness().map(|(l, gain)| {
            let text = if l.lufs <= -70.0 {
                "This file: silent".to_owned()
            } else {
                // Peaks the gain lifts over −1 dBTP are pressed by the limiter.
                let pressed = l.peak_db + gain + 1.0;
                format!(
                    "This file: {} LUFS, true peak {} dBTP; normalized it plays {} dB{}",
                    fmt_db(l.lufs),
                    fmt_db(l.peak_db),
                    fmt_db(gain),
                    if pressed > 0.05 {
                        format!(", its peaks limited by up to {pressed:.1} dB")
                    } else {
                        String::new()
                    }
                )
            };
            div().pt_1().text_size(px(11.)).text_color(self.theme.text_dim).child(text)
        });
        // A sound file: its sound alone (nothing to do with pictures).
        let pictures = self.sequence_chosen_player().with_state(|s| s.source.is_none() || s.video.is_some());
        let sections = if pictures { 4. } else { 1. };
        let body = div()
            .id("interpret-panel")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .pb_3()
            .flex()
            .flex_col()
            .children(pictures.then_some(transform))
            .children(pictures.then_some(exposure))
            .children(pictures.then_some(deinterlace))
            .child(leveling)
            .children(measured)
            .children(self.normalization_summary());
        // Tabs, then the sections (heading, levels, status, list), the measurement.
        (body.into_any_element(), 40. + sections * 122. + 36. + 90.)
    }
}
