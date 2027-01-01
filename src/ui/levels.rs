//! The levels a setting is inherited through, for any setting set per
//! file, folder, camera, sequence, playlist, collection or everywhere
//! (`media_overrides`): one chain of level chips and one switch to take
//! the setting from above, the same for every such setting (Creative
//! Looks, Effects & Filters › Picture). The user's rule: a new file starts
//! at its own level ("This file"); the chips beyond the level whose value
//! reaches the picture can't be chosen (changing them would show nothing).

use super::player::PlayerView;
use crate::media_overrides::{Level, Overrides};
use crate::settings::Settings;
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::path::PathBuf;
use std::rc::Rc;

/// A level of the chain, Global (Preferences) last.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum At {
    Level(Level),
    Everything,
}

/// A setting inherited through the levels.
pub(super) struct Inherited<T: 'static> {
    /// Its name with an article, and with "the", for hints: "a look", "the look".
    pub a: &'static str,
    pub the: &'static str,
    /// A level's own value (None: inherited).
    pub own: fn(&Overrides) -> Option<T>,
    /// Global's.
    pub global: fn(&Settings) -> T,
    /// A value in a few words.
    pub describe: fn(&PlayerView, &T) -> String,
}

/// A level chosen in the chain.
pub(super) type ChooseFn = Rc<dyn Fn(&mut PlayerView, At, &mut Context<PlayerView>)>;
/// The switch clicked.
pub(super) type SwitchFn = Rc<dyn Fn(&mut PlayerView, &mut Context<PlayerView>)>;

/// The level chosen for a setting, and the file it was chosen for.
#[derive(Clone, Default)]
pub(super) struct Chosen {
    pub at: Option<At>,
    pub file: Option<PathBuf>,
}

impl PlayerView {
    /// The levels of `file` (the media's, then Global).
    pub(super) fn chain_levels(&self, file: Option<&std::path::Path>) -> Vec<(String, At)> {
        let mut out: Vec<(String, At)> = match file {
            Some(file) => self.override_levels(file).into_iter().map(|(l, level)| (l, At::Level(level))).collect(),
            None => Vec::new(),
        };
        out.push(("Global".into(), At::Everything));
        out
    }

    /// A level's own value (Global always has one).
    pub(super) fn chain_own<T>(&self, at: &At, f: &Inherited<T>) -> Option<T> {
        match at {
            At::Level(l) => (f.own)(&self.media_overrides.read().get(l)),
            At::Everything => Some((f.global)(&self.settings)),
        }
    }

    /// Where the value that reaches the picture is set: the first level
    /// (file first, Global last) with one of its own.
    pub(super) fn chain_source<T>(&self, levels: &[(String, At)], f: &Inherited<T>) -> usize {
        levels.iter().position(|(_, a)| self.chain_own(a, f).is_some()).unwrap_or(levels.len().saturating_sub(1))
    }

    /// Where a level without a value of its own takes it from: the nearest
    /// level above it with one, else Global; its name and the value.
    pub(super) fn chain_from_above<T>(&self, levels: &[(String, At)], at: &At, f: &Inherited<T>) -> (String, T) {
        let below = levels.iter().position(|(_, a)| a == at).map_or(levels.len(), |i| i + 1);
        for (label, a) in &levels[below.min(levels.len())..] {
            if let Some(v) = self.chain_own(a, f) {
                return (label.clone(), v);
            }
        }
        ("Global".into(), (f.global)(&self.settings))
    }

    /// The value that applies at `at`.
    pub(super) fn chain_effective<T>(&self, levels: &[(String, At)], at: &At, f: &Inherited<T>) -> T {
        self.chain_own(at, f).unwrap_or_else(|| self.chain_from_above(levels, at, f).1)
    }

    /// The level edited: the one chosen for this file while it is in the
    /// chain that reaches the picture, else the file's own.
    pub(super) fn chain_at<T>(
        &self,
        levels: &[(String, At)],
        chosen: &Chosen,
        file: Option<&std::path::Path>,
        f: &Inherited<T>,
    ) -> At {
        let source = self.chain_source(levels, f);
        if chosen.file.as_deref() == file
            && let Some(i) = chosen.at.as_ref().and_then(|at| levels.iter().position(|(_, a)| a == at))
            && i <= source
        {
            return levels[i].1.clone();
        }
        levels.first().map_or(At::Everything, |(_, a)| a.clone())
    }

    /// The switch (take it from above / its own) and the chain of levels,
    /// `at` chosen. `choose`: a level clicked; `switch`: the switch clicked.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn chain_row<T>(
        &self,
        id: &str,
        levels: &[(String, At)],
        at: &At,
        f: &Inherited<T>,
        choose: ChooseFn,
        switch: SwitchFn,
        cx: &mut Context<Self>,
    ) -> Div {
        let source = self.chain_source(levels, f);
        let source_label = levels.get(source).map(|(l, _)| l.clone()).unwrap_or_default();
        let mut chips = Vec::new();
        let mut at_label = String::new();
        for (i, (label, a)) in levels.iter().enumerate() {
            let on = a == at;
            let reaches = i <= source;
            let icon = Self::level_icon(match a {
                At::Level(l) => Some(l),
                At::Everything => None,
            });
            if on {
                at_label = label.clone();
            }
            let tip = if !reaches {
                format!("{label} · not in effect here: {source_label} has {} of its own", f.a)
            } else if i == source {
                format!("{label} · {} seen is set here", f.the)
            } else {
                format!("{label} · takes {} from {source_label}", f.the)
            };
            let mut chip = level_chip(SharedString::from(format!("{id}-level-{i}")), self, on, reaches, icon, tip);
            if reaches {
                let (a, choose) = (a.clone(), choose.clone());
                chip = chip.on_click(cx.listener(move |this, _, _, cx| choose(this, a.clone(), cx)));
            } else {
                chip = chip.cursor_default().opacity(0.35);
            }
            chips.push(chip.into_any_element());
        }
        let own = self.chain_own(at, f);
        let (from_label, from) = self.chain_from_above(levels, at, f);
        let takes = own.is_none();
        let switch = if matches!(at, At::Level(_)) {
            let shown = (f.describe)(self, &from);
            let tip = if takes {
                format!(
                    "{at_label} takes {} from {from_label} ({shown}) · click to give it {} of its own, starting from that",
                    f.the, f.a
                )
            } else {
                format!(
                    "{at_label} has {} of its own · click to take {} from {from_label} ({shown}) instead",
                    f.a, f.the
                )
            };
            level_chip(
                SharedString::from(format!("{id}-from-above")),
                self,
                takes,
                true,
                crate::icons::Icon::Inherit,
                tip,
            )
            .on_click(cx.listener(move |this, _, _, cx| switch(this, cx)))
        } else {
            level_chip(
                SharedString::from(format!("{id}-from-above")),
                self,
                false,
                false,
                crate::icons::Icon::Inherit,
                format!("Global has nothing above it to take {} from", f.the),
            )
            .cursor_default()
            .opacity(0.35)
        };
        div().flex().items_center().gap(px(6.)).child(switch).child(self.scope_group(chips))
    }

    /// A line saying what the level chosen has: its own, or from where.
    pub(super) fn chain_status<T>(&self, levels: &[(String, At)], at: &At, f: &Inherited<T>) -> String {
        let label = levels.iter().find(|(_, a)| a == at).map(|(l, _)| l.clone()).unwrap_or_default();
        match self.chain_own(at, f) {
            Some(v) => format!("{label}: {}", (f.describe)(self, &v)),
            None => {
                let (from_label, v) = self.chain_from_above(levels, at, f);
                format!("{label}: {} (from {from_label})", (f.describe)(self, &v))
            }
        }
    }

    /// Sets a level's own value (None: it inherits) and saves the levels
    /// (Global: Preferences). `save`: written to disk now (else only in
    /// memory, e.g. while a slider is held).
    pub(super) fn chain_set<T>(
        &mut self,
        at: &At,
        value: Option<T>,
        set_own: fn(&mut Overrides, Option<T>),
        set_global: fn(&mut Settings, Option<T>),
        save: bool,
        cx: &mut Context<Self>,
    ) {
        match at {
            At::Level(level) => {
                let mut store = self.media_overrides.write();
                let mut o = store.get(level);
                set_own(&mut o, value);
                store.set(level, o);
                if save {
                    store.save();
                }
            }
            At::Everything => {
                set_global(&mut self.settings, value);
                if save {
                    self.apply_settings(cx);
                } else {
                    self.player.set_config(self.settings.engine_config());
                }
                crate::engine::media_settings::changed();
            }
        }
    }
}

/// A chip of the chain (and the switch): `on` chosen, `set_here` the
/// value seen comes from it or from below.
fn level_chip(
    id: impl Into<ElementId>,
    view: &PlayerView,
    on: bool,
    set_here: bool,
    icon: crate::icons::Icon,
    tip: String,
) -> Stateful<Div> {
    let t = view.theme;
    div()
        .id(id)
        .flex_none()
        .size(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .cursor_pointer()
        .when(on, |d| d.bg(t.accent_soft))
        .when(!on, |d| d.hover(|s| s.bg(t.hover)))
        .child(super::widgets::icon(icon, px(15.), if on || set_here { t.text } else { t.text_dim }))
        .tooltip(super::widgets::tooltip(tip, t))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}
