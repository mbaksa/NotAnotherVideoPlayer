//! The rough multicam cut: cutting the show while watching it, as a vision
//! mixer does. With recording on (Alt+R), every camera chosen while it plays
//! is a cut (a moment earlier, for the reaction time); recording again over
//! a stretch replaces the cuts in it. Paused, a camera key cuts at the
//! playhead. Ctrl+1…9 gives the part under the playhead another camera,
//! Ctrl+Backspace takes its cut away, Alt+Z / Alt+Shift+Z undo and redo, a
//! cut on the program lane can be dragged. Alt+P plays the program (the
//! cameras follow the cuts).
//!
//! The program is saved with every change into the sequence's file (NAVP's
//! own, or its copy of someone else's): the cuts, and a "Program" video
//! track above the cameras made of their clips, which editors import.

use super::player::PlayerView;
use gpui::Context;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cut {
    /// Timeline seconds.
    pub at: f64,
    /// An index into the sequence's cameras, or [`NONE`].
    pub camera: usize,
}

/// A cut to nothing: the program ends there (until a later cut), as it
/// does where a recorded stretch ended with nothing cut after it.
pub(super) const NONE: usize = usize::MAX;

/// A stretch recorded live: from where it started, with the camera then.
#[derive(Clone, Debug)]
struct Pass {
    from: f64,
    camera: usize,
    cuts: Vec<Cut>,
}

#[derive(Default)]
pub(super) struct Program {
    pub cuts: Vec<Cut>,
    undo: Vec<Vec<Cut>>,
    redo: Vec<Vec<Cut>>,
    pub recording: bool,
    pass: Option<Pass>,
    /// The cameras follow the cuts.
    pub follow: bool,
    /// A cut being dragged on the program lane: its index.
    pub dragging: Option<usize>,
}

/// The camera of the part at `t` (`None`: no program there).
pub(super) fn camera_at(cuts: &[Cut], t: f64) -> Option<usize> {
    let i = cuts.partition_point(|c| c.at <= t + 1e-6);
    i.checked_sub(1).map(|i| cuts[i].camera).filter(|&c| c != NONE)
}

/// In time order, one cut per moment, none that changes nothing.
fn normalize(mut cuts: Vec<Cut>) -> Vec<Cut> {
    cuts.sort_by(|a, b| a.at.total_cmp(&b.at));
    let mut out: Vec<Cut> = Vec::with_capacity(cuts.len());
    for cut in cuts {
        if let Some(last) = out.last_mut()
            && (cut.at - last.at).abs() < 1e-6
        {
            *last = cut;
            continue;
        }
        out.push(cut);
    }
    out.dedup_by(|b, a| a.camera == b.camera);
    // Nothing before the first part.
    let first = out.iter().position(|c| c.camera != NONE).unwrap_or(out.len());
    out.drain(..first);
    out
}

/// `cuts` with the stretch `pass.from..to` recorded over: what was there
/// goes, what was after it carries on after it.
fn commit(cuts: &[Cut], pass: &Pass, to: f64) -> Vec<Cut> {
    let after = camera_at(cuts, to).unwrap_or(NONE);
    let mut out: Vec<Cut> = cuts.iter().copied().filter(|c| c.at < pass.from || c.at > to).collect();
    out.push(Cut { at: pass.from, camera: pass.camera });
    out.extend(pass.cuts.iter().copied().filter(|c| c.at > pass.from && c.at <= to));
    if to > pass.from {
        out.push(Cut { at: to, camera: after });
    }
    normalize(out)
}

impl Program {
    /// The cuts as they would be if the stretch being recorded ended at `now`.
    pub(super) fn preview(&self, now: f64) -> Vec<Cut> {
        match &self.pass {
            Some(pass) if now > pass.from => commit(&self.cuts, pass, now),
            _ => self.cuts.clone(),
        }
    }

    /// A stretch is being recorded.
    pub(super) fn pass_open(&self) -> bool {
        self.pass.is_some()
    }

    fn change(&mut self, cuts: Vec<Cut>) {
        let cuts = normalize(cuts);
        if cuts != self.cuts {
            self.undo.push(std::mem::replace(&mut self.cuts, cuts));
            self.redo.clear();
        }
    }
}

/// Seconds on the sequence's frames.
fn snap(t: f64, fps: f64) -> f64 {
    let fps = if fps > 1.0 { fps } else { 25.0 };
    (t * fps).round() / fps
}

impl PlayerView {
    /// Alt+R: recording cuts on or off.
    pub(super) fn program_toggle_record(&mut self, cx: &mut Context<Self>) {
        let now = self.sequence_position();
        let Some(seq) = self.sequence.as_mut() else { return };
        if seq.source.is_none() {
            return self.osd("A rough cut is made of a sequence from a timeline file (.otio)", cx);
        }
        seq.program.recording = !seq.program.recording;
        if seq.program.recording {
            seq.program.follow = false;
            self.osd("Recording cuts · choose cameras while it plays (1–9, or click)", cx);
        } else {
            if let Some(t) = now {
                self.program_end_pass(t, cx);
            }
            self.osd("Recording cuts off", cx);
        }
        cx.notify();
    }

    /// Alt+P: the cameras follow the cuts, or not.
    pub(super) fn program_toggle_follow(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        if seq.program.cuts.is_empty() {
            return self.osd("No cuts yet · Alt+R records them", cx);
        }
        seq.program.follow = !seq.program.follow;
        if seq.program.follow {
            seq.program.recording = false;
        }
        let on = seq.program.follow;
        self.osd(if on { "Playing the program" } else { "Program off · cameras by hand" }, cx);
        self.program_follow(cx);
        cx.notify();
    }

    /// A camera chosen (key or click) at timeline time `t`.
    pub(super) fn program_camera_chosen(&mut self, camera: usize, t: f64, cx: &mut Context<Self>) {
        let delay = self.settings.program_cut_delay;
        let paused = self.sequence_paused();
        let Some(seq) = self.sequence.as_mut() else { return };
        let fps = seq.model.fps;
        if seq.program.follow && !seq.program.recording {
            seq.program.follow = false;
            self.osd("Program off · cameras by hand", cx);
            return;
        }
        if !seq.program.recording {
            return;
        }
        if paused {
            // Paused: a cut right here, as in an editor.
            let mut cuts = seq.program.cuts.clone();
            cuts.push(Cut { at: snap(t, fps), camera });
            seq.program.change(cuts);
            self.program_save(cx);
        } else if let Some(pass) = seq.program.pass.as_mut() {
            let at = snap((t - delay).max(pass.from), fps);
            pass.cuts.push(Cut { at, camera });
        }
    }

    /// From the tick: a stretch starts when recording plays, and ends when it
    /// pauses; with the program played, the cameras follow it.
    pub(super) fn program_tick(&mut self, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let paused = self.sequence_paused();
        let Some(seq) = self.sequence.as_mut() else { return };
        if seq.program.recording {
            match (&seq.program.pass, paused) {
                (None, false) => {
                    let fps = seq.model.fps;
                    seq.program.pass = Some(Pass { from: snap(t, fps), camera: seq.active, cuts: Vec::new() });
                }
                (Some(_), true) => self.program_end_pass(t, cx),
                _ => {}
            }
            cx.notify();
        } else if seq.program.follow {
            self.program_follow(cx);
        }
    }

    /// Before a jump (or a pause): the stretch recorded so far is kept.
    pub(super) fn program_end_pass(&mut self, t: f64, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some(pass) = seq.program.pass.take() else { return };
        let to = snap(t, seq.model.fps);
        if to > pass.from {
            let cuts = commit(&seq.program.cuts, &pass, to);
            seq.program.change(cuts);
            self.program_save(cx);
        }
    }

    fn program_follow(&mut self, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_ref() else { return };
        if !seq.program.follow {
            return;
        }
        if let Some(camera) = camera_at(&seq.program.cuts, t)
            && camera != seq.active
        {
            self.program_switching = true;
            self.sequence_set_camera(camera, cx);
            self.program_switching = false;
        }
    }

    /// Ctrl+1…9: the part under the playhead from camera `camera`.
    pub(super) fn program_switch_part(&mut self, camera: usize, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_mut() else { return };
        if camera >= seq.cameras.len() || seq.cameras[camera].video.is_none() {
            return;
        }
        let mut cuts = seq.program.cuts.clone();
        let i = cuts.partition_point(|c| c.at <= t + 1e-6);
        match i.checked_sub(1) {
            Some(i) => cuts[i].camera = camera,
            None => cuts.insert(0, Cut { at: snap(t, seq.model.fps), camera }),
        }
        seq.program.change(cuts);
        let name = seq.cameras[camera].name.clone();
        self.program_save(cx);
        self.osd(format!("This part: camera {} · {name}", camera + 1), cx);
    }

    /// Ctrl+Backspace: the cut that starts the part under the playhead goes
    /// (the part before carries on).
    pub(super) fn program_remove_cut(&mut self, cx: &mut Context<Self>) {
        let Some(t) = self.sequence_position() else { return };
        let Some(seq) = self.sequence.as_mut() else { return };
        let mut cuts = seq.program.cuts.clone();
        let i = cuts.partition_point(|c| c.at <= t + 1e-6);
        let Some(i) = i.checked_sub(1) else { return self.osd("No cut here", cx) };
        cuts.remove(i);
        seq.program.change(cuts);
        self.program_save(cx);
        self.osd("Cut removed", cx);
    }

    pub(super) fn program_undo(&mut self, redo: bool, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let p = &mut seq.program;
        let (from, to) = if redo { (&mut p.redo, &mut p.undo) } else { (&mut p.undo, &mut p.redo) };
        let Some(cuts) = from.pop() else {
            return self.osd(if redo { "Nothing to redo" } else { "Nothing to undo" }, cx);
        };
        to.push(std::mem::replace(&mut p.cuts, cuts));
        self.program_save(cx);
        self.osd(if redo { "Redone" } else { "Undone" }, cx);
    }

    /// Dragging cut `index` on the program lane to `t` (between its neighbours).
    pub(super) fn program_drag(&mut self, index: usize, t: f64, done: bool, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let fps = if seq.model.fps > 1.0 { seq.model.fps } else { 25.0 };
        let cuts = &seq.program.cuts;
        if index >= cuts.len() {
            return;
        }
        let lo = if index > 0 { cuts[index - 1].at + 1.0 / fps } else { f64::MIN };
        let hi = cuts.get(index + 1).map_or(f64::MAX, |c| c.at - 1.0 / fps);
        let at = snap(t.clamp(lo, hi), fps);
        if seq.program.dragging.is_none() {
            // One undo step for the whole drag.
            seq.program.undo.push(seq.program.cuts.clone());
            seq.program.redo.clear();
            seq.program.dragging = Some(index);
        }
        seq.program.cuts[index].at = at;
        if done {
            seq.program.dragging = None;
            seq.program.cuts = normalize(std::mem::take(&mut seq.program.cuts));
            self.program_save(cx);
        }
        cx.notify();
    }

    /// Writes the program into the sequence's file.
    fn program_save(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.sequence.as_mut() else { return };
        let Some(source) = seq.source.clone() else { return };
        // A part with no camera (`NONE`, or one without pictures): a gap.
        let cuts: Vec<(f64, Option<usize>, String)> = seq
            .program
            .cuts
            .iter()
            .map(|c| match seq.cameras.get(c.camera) {
                Some(camera) => (c.at, camera.video, camera.name.clone()),
                None => (c.at, None, String::new()),
            })
            .collect();
        match crate::sequence::write_program(&source, &cuts, seq.model.duration()) {
            Ok(path) if path != source => {
                // Someone else's timeline: NAVP's copy holds the program from now on.
                let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                seq.source = Some(path);
                self.osd(format!("The program is kept in NAVP's copy “{file}” (the original is left as it is)"), cx);
            }
            Ok(_) => {}
            Err(err) => self.osd(format!("⚠ Could not save the program · {err:#}"), cx),
        }
        cx.notify();
    }
}

/// The program's cuts from the sequence's file, by camera name.
pub(super) fn load(program: &[(f64, String)], cameras: &[crate::sequence::Camera]) -> Vec<Cut> {
    normalize(
        program
            .iter()
            .map(|(at, name)| Cut { at: *at, camera: cameras.iter().position(|c| c.name == *name).unwrap_or(NONE) })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(at: f64, camera: usize) -> Cut {
        Cut { at, camera }
    }

    #[test]
    fn recording_over_a_stretch_replaces_it() {
        let cuts = vec![cut(0.0, 0), cut(10.0, 1), cut(20.0, 2), cut(30.0, 0)];
        let pass = Pass { from: 5.0, camera: 2, cuts: vec![cut(12.0, 1)] };
        // 5..25 recorded again: 2 from 5, 1 from 12, and at 25 what was there (2) goes on.
        let out = commit(&cuts, &pass, 25.0);
        assert_eq!(out, vec![cut(0.0, 0), cut(5.0, 2), cut(12.0, 1), cut(25.0, 2), cut(30.0, 0)]);
        assert_eq!(camera_at(&out, 26.0), Some(2));
        assert_eq!(camera_at(&[], 3.0), None);
        // Recorded where there was nothing: the program ends where the recording did.
        let out = commit(&[], &Pass { from: 5.0, camera: 1, cuts: vec![cut(7.0, 0)] }, 9.0);
        assert_eq!(out, vec![cut(5.0, 1), cut(7.0, 0), cut(9.0, NONE)]);
        assert_eq!(camera_at(&out, 10.0), None);
    }

    #[test]
    fn cuts_that_change_nothing_go() {
        assert_eq!(normalize(vec![cut(0.0, 1), cut(3.0, 1), cut(5.0, 2), cut(5.0, 0)]), vec![cut(0.0, 1), cut(5.0, 0)]);
    }
}
