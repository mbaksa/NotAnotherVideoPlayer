//! J/K/L as in editing programs: L plays forward, J backward, each press
//! again faster (1×, 2×, 4×); K stops. With K held, a press of J or L steps
//! one frame, and holding it plays slowly that way (`SLOW`) until J, L or K
//! is let go. Works for files and for whole sequences (every camera
//! together).
//!
//! Backward play is silent. A file plays backward in the engine
//! (`Player::set_reverse`): it decodes stretches ahead and shows their
//! pictures in reverse at an even pace. A sequence still goes back by a run
//! of exact seeks while paused, as smooth as decoding allows.

use super::player::PlayerView;
use gpui::{Context, KeyUpEvent, Task, Window};
use std::time::{Duration, Instant};

/// The speeds each further press of J or L moves to.
const RATES: [f64; 3] = [1.0, 2.0, 4.0];
/// Forward in a surveillance sequence: on to 8×.
const RATES_FAST: [f64; 4] = [1.0, 2.0, 4.0, 8.0];
/// How long K counts as held without a sign of it (its press, its key
/// repeating, a frame step with it), should its key-up never come (the
/// window lost focus meanwhile and missed it).
const K_HELD_SIGN: Duration = Duration::from_secs(4);
/// The speeds Shift+J and Shift+L step through (below zero: backward).
const FINE: [f64; 13] = [-4.0, -2.0, -1.0, -0.75, -0.5, -0.25, 0.0, 0.25, 0.5, 0.75, 1.0, 2.0, 4.0];

/// `FINE` on to 8× forward, for surveillance sequences.
const FINE_FAST: [f64; 15] = [-4.0, -2.0, -1.0, -0.75, -0.5, -0.25, 0.0, 0.25, 0.5, 0.75, 1.0, 2.0, 4.0, 6.0, 8.0];

/// The next speed of `fine` (`FINE` or `FINE_FAST`) above `now` (`up`) or below it.
fn fine_step(fine: &[f64], now: f64, up: bool) -> f64 {
    if up {
        fine.iter().copied().find(|s| *s > now + 1e-6).unwrap_or(fine[fine.len() - 1])
    } else {
        fine.iter().rev().copied().find(|s| *s < now - 1e-6).unwrap_or(fine[0])
    }
}

/// K held with J or L held: slow motion that way.
const SLOW: f64 = 0.25;

/// K is taken as held for J and L only after this long: typed quickly,
/// the next key goes down before K is up.
const K_ROLLOVER: Duration = Duration::from_millis(250);
/// How often backward play asks for the next picture.
const BACK_TICK: Duration = Duration::from_millis(40);

#[derive(Default)]
pub(super) struct Shuttle {
    /// 1 forward, −1 backward, 0 not shuttling.
    dir: i8,
    /// Index into `RATES`.
    rate: usize,
    /// K is held (until its key goes up).
    k_held: bool,
    /// The last sign of K being held: its press, its key repeating, or a
    /// frame step with it. A key-up that never came (the window lost
    /// focus meanwhile) must not leave J and L stepping frames for ever.
    k_last: Option<Instant>,
    /// When K went down (its repeats aside).
    k_down: Option<Instant>,
    /// The speed of backward play (the shuttle's rate, or set on the
    /// speed slider meanwhile).
    back_speed: f64,
    /// When backward play last asked for a picture.
    back_asked: Option<Instant>,
    /// The keys K's command is on (to see them go up).
    k_keys: Vec<String>,
    /// The key going down now is its key repeating (held), not a press.
    repeating: bool,
    /// Keys down (no key-up seen yet), and when each last went down.
    down: Vec<(String, Instant)>,
    /// K and J or L held: playing slowly, forward (`true`) or backward.
    slow: Option<bool>,
    /// Slow motion ended while J or L was still held: its repeats are no
    /// presses (they would start fast play).
    ignore_repeats: bool,
    /// Backward play: where it started (timeline or file time) and when.
    back_from: Option<(f64, Instant)>,
    /// The last place backward play went to.
    back_last: f64,
    back_task: Option<Task<()>>,
    /// Backward play reached the start of a file that loops: the speed to
    /// go on at once the seek to its end has shown the last picture.
    back_loop: Option<f64>,
}

impl PlayerView {
    fn shuttle_position(&self) -> Option<f64> {
        if self.sequence.is_some() {
            return self.sequence_position();
        }
        self.player.is_active().then(|| self.player.position())
    }

    fn shuttle_paused(&self) -> bool {
        if self.sequence.is_some() { self.sequence_paused() } else { self.player.paused() }
    }

    fn shuttle_set_paused(&mut self, paused: bool) {
        if self.sequence.is_some() {
            self.sequence_set_paused(paused);
        } else {
            self.player.set_paused(paused);
        }
    }

    /// The speed to show: below zero while playing backward.
    pub(super) fn shown_speed(&self) -> f64 {
        if self.shuttle.dir < 0 { -self.shuttle.back_speed } else { self.player.speed() }
    }

    /// The speed slider while playing backward: it sets how fast. Returns
    /// whether it did.
    pub(super) fn shuttle_set_back_speed(&mut self, speed: f64) -> bool {
        if self.shuttle.dir >= 0 || !speed.is_finite() || speed <= 0.0 {
            return false;
        }
        self.shuttle.back_speed = speed;
        if self.sequence.is_none() {
            self.player.set_reverse(Some(speed));
        } else {
            self.shuttle.back_from = Some((self.shuttle.back_last, Instant::now()));
        }
        true
    }

    /// One frame on or back: the file's, or the whole sequence's.
    pub(super) fn step_frame(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.shuttle_stop_back();
        if self.sequence.is_some() {
            self.sequence_frame_step(forward, cx);
        } else {
            self.player.frame_step(forward);
        }
    }

    /// Ends backward play (any other control takes over).
    pub(super) fn shuttle_stop_back(&mut self) {
        self.sequence_end_backward();
        if self.player.reversing() {
            self.player.set_reverse(None);
        }
        if self.shuttle.dir < 0 {
            self.shuttle.dir = 0;
            self.shuttle.rate = 0;
        }
        self.shuttle.back_from = None;
        self.shuttle.back_task = None;
    }

    /// Space and the like: no shuttle speed is kept.
    pub(super) fn shuttle_reset(&mut self) {
        self.shuttle.back_loop = None;
        self.shuttle_stop_back();
        self.shuttle.dir = 0;
        self.shuttle.rate = 0;
    }

    /// L (`forward`) or J.
    pub(super) fn shuttle(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.shuttle_position().is_none() {
            return;
        }
        let _ = window;
        // Typed quickly, L goes down before K is up: that is no frame step.
        let held = self.shuttle.k_held
            && self.shuttle.k_last.is_some_and(|t| t.elapsed() < K_HELD_SIGN)
            && self.shuttle.k_down.is_some_and(|t| t.elapsed() >= K_ROLLOVER);
        if self.shuttle.k_held {
            log::debug!(
                "shuttle: {} with K down ({:.2} s since K went down, {:.2} s since its last sign): {}",
                if forward { "L" } else { "J" },
                self.shuttle.k_down.map_or(f64::NAN, |t| t.elapsed().as_secs_f64()),
                self.shuttle.k_last.map_or(f64::NAN, |t| t.elapsed().as_secs_f64()),
                if held { "a frame step" } else { "plays" }
            );
        }
        if held {
            self.shuttle.k_last = Some(Instant::now());
            if !self.shuttle.repeating {
                return self.step_frame(forward, cx);
            }
            // Held: slow motion that way, until a key goes up.
            if self.shuttle.slow != Some(forward) {
                log::debug!("shuttle: K with {} held: slow motion", if forward { "L" } else { "J" });
                self.shuttle.slow = Some(forward);
                self.shuttle_go(if forward { SLOW } else { -SLOW }, cx);
            }
            return;
        }
        if self.shuttle.repeating && (self.shuttle.ignore_repeats || self.shuttle.slow.is_some()) {
            return;
        }
        // Already going that way (forward also when started by Space or
        // Play): the next rate above the speed it goes at, the fine ones
        // of Shift+J/L included.
        let going = if forward { self.shuttle.dir >= 0 && !self.shuttle_paused() } else { self.shuttle.dir < 0 };
        let rates = self.shuttle_rates(forward);
        self.shuttle.rate = if going {
            let now = if forward { self.player.speed() } else { self.shuttle.back_speed };
            rates.iter().position(|&r| r > now + 1e-6).unwrap_or(rates.len() - 1)
        } else {
            0
        };
        let rate = rates[self.shuttle.rate];
        self.shuttle_go(if forward { rate } else { -rate }, cx);
    }

    /// The speeds each press of L (`forward`) or J moves to: on to 8×
    /// forward in a surveillance sequence.
    fn shuttle_rates(&self, forward: bool) -> &'static [f64] {
        if forward && self.sequence_is_surveillance() { &RATES_FAST } else { &RATES }
    }

    /// Shift+Space, Shift+click on Play: plays backward at 1×, or pauses
    /// while playing backward.
    pub(super) fn play_backward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown_speed() < 0.0 {
            return self.toggle_play(false, window, cx);
        }
        if self.shuttle_position().is_none() {
            return;
        }
        self.shuttle.rate = 0;
        self.shuttle_go(-RATES[0], cx);
    }

    /// Plays at `speed`: forward above zero, backward below, and stops at
    /// zero (Shift+J/L step down to it and through it).
    fn shuttle_go(&mut self, speed: f64, cx: &mut Context<Self>) {
        let forward = speed > 0.0;
        let rate = speed.abs();
        if speed == 0.0 {
            let sped = self.shuttle.dir > 0 && (self.player.speed() - 1.0).abs() > 1e-6;
            self.shuttle_reset();
            if !self.shuttle_paused() {
                self.shuttle_set_paused(true);
            }
            if sped {
                self.player.set_speed(1.0);
                self.flush_sound_now(cx);
            }
            self.osd("■", cx);
            cx.notify();
            return;
        }
        if !forward {
            self.shuttle.back_speed = rate;
        }
        if forward {
            self.shuttle_stop_back();
            self.shuttle.dir = 1;
            self.player.set_speed(rate);
            self.shuttle_set_paused(false);
            self.osd(format!("▶ {}", super::widgets::format_speed(rate)), cx);
        } else if self.sequence.is_none() {
            // A file plays backward in the engine, which decodes stretches
            // ahead and shows their pictures in reverse at an even pace.
            self.player.set_speed(1.0);
            self.player.set_reverse(Some(rate));
            self.shuttle.dir = -1;
            {
                self.shuttle.back_task = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_millis(100)).await;
                        let Ok(go_on) = this.update(cx, |v, cx| {
                            if v.shuttle_loop_back() {
                                return true;
                            }
                            // It ends by itself at the start of the file.
                            let on = v.player.reversing() && v.shuttle.dir < 0;
                            if !on {
                                if v.shuttle.dir < 0 {
                                    v.shuttle.dir = 0;
                                    v.shuttle.rate = 0;
                                }
                                cx.notify();
                            }
                            on
                        }) else {
                            return;
                        };
                        if !go_on {
                            return;
                        }
                    }
                }));
            }
            self.osd(format!("◀ {}", super::widgets::format_speed(rate)), cx);
        } else {
            let at = self.shuttle_position().unwrap_or(0.0);
            self.shuttle_set_paused(true);
            self.player.set_speed(1.0);
            self.shuttle.dir = -1;
            if self.shuttle.back_from.is_none() {
                self.shuttle.back_last = at;
            }
            // Each press goes on from where it is, at the new speed.
            self.shuttle.back_from = Some((self.shuttle.back_last, Instant::now()));
            if self.shuttle.back_task.is_none() {
                self.shuttle.back_task = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(BACK_TICK).await;
                        let Ok(go_on) = this.update(cx, |v, cx| v.shuttle_back_tick(cx)) else { return };
                        if !go_on {
                            return;
                        }
                    }
                }));
            }
            self.osd(format!("◀ {}", super::widgets::format_speed(rate)), cx);
        }
        cx.notify();
    }

    /// The sound already made at another speed would play first when
    /// playback goes on: start it afresh from here.
    fn flush_sound_now(&mut self, cx: &mut Context<Self>) {
        let _ = cx;
        // A sequence: only the player the sound comes from goes back to
        // where it is (the cameras' pictures stay; sending the whole
        // sequence there dimmed them, "Seeking…", at every K after L).
        if self.sequence.is_some() {
            self.sequence_flush_sound();
        } else if let Some(t) = self.shuttle_position() {
            self.player.seek(t, false, true);
        }
    }

    /// Shift+L (`faster`) or Shift+J: one step along −4× … −0.25×, stop,
    /// 0.25× … 4×.
    pub(super) fn shuttle_fine(&mut self, faster: bool, cx: &mut Context<Self>) {
        if self.shuttle_position().is_none() {
            return;
        }
        let now = if self.shuttle.dir < 0 {
            -self.shuttle.back_speed
        } else if self.shuttle_paused() {
            0.0
        } else {
            self.player.speed()
        };
        let fine: &[f64] = if self.sequence_is_surveillance() { &FINE_FAST } else { &FINE };
        let to = fine_step(fine, now, faster);
        // L and J go on faster from the shuttle rate nearest below.
        self.shuttle.rate = self.shuttle_rates(to > 0.0).iter().rposition(|r| *r <= to.abs() + 1e-6).unwrap_or(0);
        if (to - now).abs() < 1e-9 {
            return;
        }
        // Forward at another speed: the sound made for the old one goes.
        let resume = to > 0.0 && now > 0.0;
        self.shuttle_go(to, cx);
        if resume {
            self.flush_sound_now(cx);
        }
    }

    /// K: stop. Held, J and L step frames.
    pub(super) fn shuttle_pause(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        let keys = super::keymap::keys_of(&super::actions::ShuttlePause);
        if !self.shuttle.k_held {
            log::debug!("shuttle: K down (keys {keys:?})");
        }
        self.shuttle.k_keys = keys;
        if !self.shuttle.k_held {
            self.shuttle.k_down = Some(Instant::now());
        }
        self.shuttle.k_held = true;
        self.shuttle.k_last = Some(Instant::now());
        let sped = self.shuttle.dir > 0 && self.shuttle.rate > 0;
        self.shuttle_reset();
        if !self.shuttle_paused() {
            self.shuttle_set_paused(true);
        }
        if sped {
            self.player.set_speed(1.0);
            self.flush_sound_now(cx);
        }
        cx.notify();
    }

    pub(super) fn shuttle_k_released(&mut self) {
        self.shuttle.k_held = false;
        self.shuttle.k_last = None;
        self.shuttle.k_down = None;
    }

    /// Every key going down, before its command: whether it repeats (it
    /// went down before and its key-up hasn't come), and K itself (held is
    /// known from its key, whatever its command does).
    pub(super) fn shuttle_key_down(&mut self, k: &gpui::Keystroke) {
        let now = Instant::now();
        let down = &mut self.shuttle.down;
        // A key-up missed (let go in another program) mustn't make the next
        // press a repeat: repeats come well within a second.
        down.retain(|(_, at)| at.elapsed() < Duration::from_secs(1));
        let repeating = match down.iter_mut().find(|(key, _)| *key == k.key) {
            Some((_, at)) => {
                *at = now;
                true
            }
            None => {
                down.push((k.key.clone(), now));
                false
            }
        };
        if matches!(k.key.as_str(), "j" | "k" | "l") || self.shuttle.k_held {
            log::debug!(
                "shuttle: {:?} down{} (K held: {})",
                k.key,
                if repeating { " again" } else { "" },
                self.shuttle.k_held
            );
        }
        self.shuttle.repeating = repeating;
        if !repeating {
            self.shuttle.ignore_repeats = false;
        }
        let plain = !(k.modifiers.control || k.modifiers.alt || k.modifiers.platform || k.modifiers.shift);
        if plain && super::keymap::keys_of(&super::actions::ShuttlePause).contains(&k.key) {
            if !self.shuttle.k_held {
                self.shuttle.k_down = Some(Instant::now());
            }
            self.shuttle.k_held = true;
            self.shuttle.k_last = Some(Instant::now());
        }
    }

    /// The window lost the keyboard: the keys held may go up elsewhere.
    pub(super) fn shuttle_keys_forgotten(&mut self) {
        self.shuttle.down.clear();
    }

    pub(super) fn shuttle_key_up(&mut self, ev: &KeyUpEvent, cx: &mut Context<Self>) {
        self.shuttle.down.retain(|(key, _)| *key != ev.keystroke.key);
        if self.shuttle.k_held {
            log::debug!("shuttle: key up {:?} (K held on {:?})", ev.keystroke.key, self.shuttle.k_keys);
        }
        let key = &ev.keystroke.key;
        let k = self.shuttle.k_keys.contains(key);
        if k {
            self.shuttle_k_released();
        }
        // Slow motion lasts while K and J or L are held.
        if self.shuttle.slow.is_some()
            && (k
                || super::keymap::keys_of(&super::actions::ShuttleForward).contains(key)
                || super::keymap::keys_of(&super::actions::ShuttleBackward).contains(key))
        {
            self.shuttle.slow = None;
            self.shuttle.ignore_repeats = true;
            self.shuttle_go(0.0, cx);
        }
    }

    /// Backward play of a file that loops (Loop file, an image sequence's
    /// loop) goes on from its last picture when it reaches the start, as
    /// forward play goes on from the first. `true` while that is under way.
    fn shuttle_loop_back(&mut self) -> bool {
        if self.shuttle.dir >= 0 {
            self.shuttle.back_loop = None;
            return false;
        }
        if let Some(rate) = self.shuttle.back_loop {
            // The last picture shown: backward play starts from it.
            if !self.player.seeking() {
                self.shuttle.back_loop = None;
                self.player.set_reverse(Some(rate));
            }
            return true;
        }
        let ended = !self.player.reversing();
        let at_start = self.player.position() < 0.5;
        if !(ended && at_start && self.loop_file) {
            return false;
        }
        let duration = self.player.duration();
        if duration <= 0.0 {
            return false;
        }
        // A frame short of the end, which would end the file (and loop it
        // forward).
        let frame = self.video_frame_rate().filter(|f| *f > 0.0).map_or(0.04, |f| 1.0 / f);
        self.player.seek((duration - frame).max(0.0), false, true);
        self.shuttle.back_loop = Some(self.shuttle.back_speed);
        true
    }

    /// The next picture of backward play; `false` when it is over.
    fn shuttle_back_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((from, since)) = self.shuttle.back_from else { return false };
        if self.shuttle.dir >= 0 || self.shuttle_position().is_none() {
            self.shuttle.back_task = None;
            return false;
        }
        // A sequence: its cameras play backward themselves, kept at the
        // backward clock's time.
        if self.sequence.is_some() {
            let target = from - since.elapsed().as_secs_f64() * self.shuttle.back_speed;
            let floor = self.sequence_start();
            if target <= floor {
                self.shuttle_reset();
                return false;
            }
            self.shuttle.back_last = target;
            let rate = self.shuttle.back_speed;
            self.sequence_reverse_tick(target, rate, cx);
            return true;
        }
        // Wait for the last picture asked for before asking for the next:
        // a seek asked for before it shows cancels it, and where a seek takes
        // longer than a tick (4K, long GOPs) no picture would ever come.
        let busy = self.player.seeking();
        // A seek that never reports its picture must not stop backward play.
        if busy && self.shuttle.back_asked.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return true;
        }
        let now = self.shuttle_position().unwrap_or(from);
        // Moved elsewhere meanwhile (a click on the timeline): go on from there.
        if (now - self.shuttle.back_last).abs() > 2.0 {
            self.shuttle.back_from = Some((now, Instant::now()));
            self.shuttle.back_last = now;
            return true;
        }
        let target = from - since.elapsed().as_secs_f64() * self.shuttle.back_speed;
        let floor = self.sequence.as_ref().map_or(0.0, |_| self.sequence_start());
        if target <= floor {
            self.shuttle_reset();
            return false;
        }
        self.shuttle.back_last = target;
        self.shuttle.back_asked = Some(Instant::now());
        if self.sequence.is_some() {
            self.sequence_seek_exact(target, cx);
        } else {
            self.player.seek(target, false, true);
        }
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{FINE, FINE_FAST, fine_step};

    #[test]
    fn fine_steps_go_through_stop_and_slow_speeds() {
        assert_eq!(fine_step(&FINE, 2.0, false), 1.0);
        assert_eq!(fine_step(&FINE, 1.0, false), 0.75);
        assert_eq!(fine_step(&FINE, 0.25, false), 0.0);
        assert_eq!(fine_step(&FINE, 0.0, false), -0.25);
        assert_eq!(fine_step(&FINE, -1.0, true), -0.75);
        assert_eq!(fine_step(&FINE, 1.3, false), 1.0);
        assert_eq!(fine_step(&FINE, 1.3, true), 2.0);
        assert_eq!(fine_step(&FINE, 4.0, true), 4.0);
        assert_eq!(fine_step(&FINE, -4.0, false), -4.0);
        assert_eq!(fine_step(&FINE_FAST, 4.0, true), 6.0);
        assert_eq!(fine_step(&FINE_FAST, 8.0, true), 8.0);
    }
}
