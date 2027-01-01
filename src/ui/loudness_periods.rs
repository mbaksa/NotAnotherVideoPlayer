//! The day's periods of loudness (`engine::dynamics`) as the user sets them:
//! Preferences › Audio › Loudness lists them (name, start, loudness, range),
//! and Audio › Sound by Time of Day picks one by hand until the next starts.

use super::menu::MenuItem as M;
use super::player::PlayerView;
use crate::engine::dynamics::{self, Period};
use gpui::*;

/// At most this many periods (each has two text fields of its own).
const MOST: usize = 6;
const NAME_KEYS: [&str; MOST] =
    ["period_name_0", "period_name_1", "period_name_2", "period_name_3", "period_name_4", "period_name_5"];
const START_KEYS: [&str; MOST] =
    ["period_start_0", "period_start_1", "period_start_2", "period_start_3", "period_start_4", "period_start_5"];

/// Loudness targets offered (LUFS).
const TARGETS: [i32; 12] = [-10, -12, -14, -16, -18, -20, -22, -23, -24, -26, -28, -31];
/// Ranges offered (LU; none: full).
const RANGES: [Option<i32>; 8] = [None, Some(20), Some(16), Some(12), Some(10), Some(8), Some(6), Some(4)];

/// `7:00` for 420 minutes.
fn hhmm(minutes: u16) -> String {
    format!("{}:{:02}", minutes / 60, minutes % 60)
}

/// Minutes after midnight from `22:30`, `22.30`, `22` or `2230`.
fn parse_hhmm(text: &str) -> Option<u16> {
    let t = text.trim();
    let (h, m) = match t.split_once([':', '.']) {
        Some((h, m)) => (h.trim().parse::<u16>().ok()?, m.trim().parse::<u16>().ok()?),
        None if t.len() > 2 => (t[..t.len() - 2].parse().ok()?, t[t.len() - 2..].parse().ok()?),
        None => (t.parse().ok()?, 0),
    };
    (h < 24 && m < 60).then_some(h * 60 + m)
}

impl PlayerView {
    /// The periods as edited (the defaults written out the first time).
    fn edited_periods(&mut self) -> &mut Vec<Period> {
        if self.settings.loudness_periods.is_empty() {
            self.settings.loudness_periods = self.settings.loudness_periods();
        }
        &mut self.settings.loudness_periods
    }

    /// Fills the periods' text fields (the Preferences opened, a period
    /// added or removed).
    pub(super) fn seed_period_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let periods = self.edited_periods().clone();
        for (i, p) in periods.iter().take(MOST).enumerate() {
            let name = self.input(NAME_KEYS[i], "Name", window, cx);
            name.update(cx, |input, cx| input.set_text(p.name.clone(), cx));
            let start = self.input(START_KEYS[i], "hh:mm", window, cx);
            start.update(cx, |input, cx| input.set_text(hhmm(p.start), cx));
        }
    }

    /// A period's field typed in: true when `key` is one.
    pub(super) fn period_input_changed(&mut self, key: &str, text: &str, cx: &mut Context<Self>) -> bool {
        if let Some(i) = NAME_KEYS.iter().position(|k| *k == key) {
            let name = text.trim();
            if !name.is_empty() && self.edited_periods().get(i).is_some_and(|p| p.name != name) {
                self.edited_periods()[i].name = name.to_owned();
                self.periods_changed(cx);
            }
            return true;
        }
        if let Some(i) = START_KEYS.iter().position(|k| *k == key) {
            if let Some(m) = parse_hhmm(text)
                && self.edited_periods().get(i).is_some_and(|p| p.start != m)
            {
                self.edited_periods()[i].start = m;
                self.periods_changed(cx);
            }
            return true;
        }
        false
    }

    fn periods_changed(&mut self, cx: &mut Context<Self>) {
        self.apply_settings(cx);
        self.media_settings_changed(cx);
        cx.notify();
    }

    /// Preferences › Audio › Loudness: whether the clock picks the period,
    /// the periods, and which one plays now.
    pub(super) fn periods_editor(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = self.theme;
        let periods = if self.settings.loudness_periods.is_empty() {
            self.settings.loudness_periods()
        } else {
            self.settings.loudness_periods.clone()
        };
        let mut out = vec![self.toggle_row(
            "loudness-by-time",
            "Follow the time of day",
            Some(
                "Normalized files play at the loudness and range of the period the clock is in; off, the first \
                 period's always. Audio › Sound by Time of Day picks one by hand until the next one starts.",
            ),
            self.settings.loudness_by_time,
            |this, cx| {
                this.settings.loudness_by_time = !this.settings.loudness_by_time;
                this.periods_changed(cx);
            },
            cx,
        )];
        let now = self.loudness_period_now().map(|p| p.name);
        for (i, p) in periods.iter().take(MOST).enumerate() {
            let heading = div()
                .pt_2()
                .flex()
                .items_center()
                .gap_2()
                .child(self.input_box_sized(NAME_KEYS[i], 150.))
                .child(div().text_size(px(12.)).text_color(t.text_dim).child("from"))
                .child(self.input_box_sized(START_KEYS[i], 70.))
                .children(
                    (now.as_deref() == Some(p.name.as_str()))
                        .then(|| div().text_size(px(11.)).text_color(t.accent).child("now")),
                )
                .child(div().flex_1())
                .children((periods.len() > 1).then(|| {
                    self.icon_button(
                        SharedString::from(format!("period-remove-{i}")),
                        crate::icons::Icon::Remove,
                        "Remove this period",
                        t,
                        move |this, _, window, cx| {
                            if this.edited_periods().len() > 1 {
                                this.edited_periods().remove(i);
                                this.seed_period_inputs(window, cx);
                                this.periods_changed(cx);
                            }
                        },
                        cx,
                    )
                }));
            out.push(heading.into_any_element());
            out.push(self.row(
                "Plays at",
                None,
                self.choice(
                    &format!("period-target-{i}"),
                    TARGETS.iter().map(|&v| (format!("{} LUFS", super::normalization::fmt_db(v as f32)), v)).collect(),
                    p.target.round() as i32,
                    move |this, v, cx| {
                        if let Some(p) = this.edited_periods().get_mut(i) {
                            p.target = v as f32;
                        }
                        this.periods_changed(cx);
                    },
                    cx,
                ),
            ));
            out.push(self.row(
                "Loudness range at most",
                (i == 0).then_some(
                    "How far apart quiet and loud passages may be: a file with a wider range has its quiet \
                     passages raised and its loud ones lowered, gradually, planned from its measurement",
                ),
                self.choice(
                    &format!("period-range-{i}"),
                    RANGES.iter().map(|&r| (r.map_or("Full (as made)".to_owned(), |r| format!("{r} LU")), r)).collect(),
                    p.range.map(|r| r.round() as i32),
                    move |this, v, cx| {
                        if let Some(p) = this.edited_periods().get_mut(i) {
                            p.range = v.map(|r| r as f32);
                        }
                        this.periods_changed(cx);
                    },
                    cx,
                ),
            ));
        }
        if periods.len() < MOST {
            out.push(
                div()
                    .pt_2()
                    .child(self.text_button(
                        "period-add",
                        "Add a period",
                        false,
                        |this, _, window, cx| {
                            let periods = this.edited_periods();
                            let last = periods.iter().max_by_key(|p| p.start).cloned().unwrap_or_default();
                            periods.push(Period {
                                name: format!("Period {}", periods.len() + 1),
                                start: (last.start + 60) % (24 * 60),
                                ..last
                            });
                            this.seed_period_inputs(window, cx);
                            this.periods_changed(cx);
                        },
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        out
    }

    /// Audio › Sound by Time of Day: the clock's period, or one by hand
    /// until the next period starts.
    pub(super) fn sound_period_menu(&self) -> M {
        let periods = self.settings.loudness_periods();
        let chosen = self
            .settings
            .loudness_period_chosen
            .as_ref()
            .filter(|(_, until)| dynamics::unix_now() < *until)
            .map(|(name, _)| name.clone());
        let clock = dynamics::period_for(&periods, self.settings.loudness_by_time, None, dynamics::unix_now());
        let mut items = vec![
            M::action(
                format!("By the clock{}", clock.map(|p| format!(" ({})", p.name)).unwrap_or_default()),
                |this, _, cx| {
                    this.settings.loudness_period_chosen = None;
                    this.periods_changed(cx);
                },
            )
            .selected(chosen.is_none()),
            M::Separator,
        ];
        for p in periods.iter() {
            let name = p.name.clone();
            let label = format!("{} ({} LUFS)", p.name, super::normalization::fmt_db(p.target));
            items.push(
                M::action(label, move |this, _, cx| {
                    let now = dynamics::unix_now();
                    let until =
                        dynamics::next_change(&this.settings.loudness_periods(), now).unwrap_or(now + 12 * 3600);
                    this.settings.loudness_period_chosen = Some((name.clone(), until));
                    this.periods_changed(cx);
                })
                .selected(chosen.as_deref() == Some(p.name.as_str())),
            );
        }
        M::submenu("Sound by Time of Day", items)
    }
}

#[cfg(test)]
mod tests {
    use super::{hhmm, parse_hhmm};

    #[test]
    fn times_are_read_as_people_type_them() {
        assert_eq!(parse_hhmm("22:30"), Some(22 * 60 + 30));
        assert_eq!(parse_hhmm("7.05"), Some(7 * 60 + 5));
        assert_eq!(parse_hhmm("22"), Some(22 * 60));
        assert_eq!(parse_hhmm("2230"), Some(22 * 60 + 30));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("x"), None);
        assert_eq!(hhmm(7 * 60), "7:00");
    }
}
