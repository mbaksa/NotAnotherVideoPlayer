//! Cutting In–Out out of a file without recompression (Edit › Export
//! without Recompression…), "Limit In and Out to Keyframes" and "Show
//! Keyframes" (marks on the filmstrip, or on the seek bar without one).
//! The playing file's keyframes are read in the background while any of
//! them needs them.

use super::dialogs::Dialog;
use super::player::PlayerView;
use crate::engine::MediaSource;
use crate::engine::export::ExportSpec;
use crate::engine::lossless::{self, Keyframes};
use gpui::{
    AnyElement, Bounds, Context, IntoElement, ParentElement, Pixels, Rgba, Styled, Window, canvas, div, fill, point,
    px, size,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

type Found = Arc<parking_lot::Mutex<Option<Result<Keyframes, String>>>>;
type EndSlot = Arc<parking_lot::Mutex<Option<f64>>>;
type FramesSlot = Arc<parking_lot::Mutex<Option<Result<lossless::FrameMarks, String>>>>;

/// The playing file's keyframes: being read, read, or not to be had.
#[derive(Default)]
pub(super) struct KeyframeMarks {
    /// The file they are of (or being read for).
    path: Option<PathBuf>,
    reading: Option<(Found, Arc<AtomicBool>)>,
    pub(super) ready: Option<Arc<Keyframes>>,
    /// Why there are none (no video, unreadable).
    failed: Option<String>,
    /// In–Out to put on keyframes once they come.
    snap_pending: bool,
    /// A jump to the next (true) or previous keyframe asked before they
    /// were read; and where the last jump went (the player may not show
    /// it yet when the key repeats).
    jump_pending: Option<bool>,
    /// The seek bar was dragged with Alt before the keyframes were read.
    scrub_wants: bool,
    last_jump: Option<(PathBuf, f64)>,
    /// Where a copy cut at an Out really ends (file, Out, end), and the one
    /// being found.
    end: Option<(PathBuf, f64, f64)>,
    finding_end: Option<(PathBuf, f64, EndSlot)>,
    /// The dialog's choices.
    pub(super) draft: Option<CutDraft>,
    /// Open-GOP I-frames and damaged packets of a file, read only while
    /// the keyframes' strip shows, and the reading.
    frames: Option<(PathBuf, Arc<lossless::FrameMarks>)>,
    frames_reading: Option<(PathBuf, FramesSlot, Arc<AtomicBool>)>,
}

/// Export without Recompression's choices.
pub(super) struct CutDraft {
    /// The output's extension, and those the file can go into.
    ext: String,
    kinds: Vec<String>,
    /// Subtitle files added.
    subtitles: Vec<PathBuf>,
    /// What the copy holds, for `ext` and `subtitles`.
    plan: Result<Vec<lossless::Planned>, String>,
    /// Sony's XML goes along.
    camera_xml: bool,
}

impl Drop for KeyframeMarks {
    fn drop(&mut self) {
        if let Some((_, stop)) = &self.reading {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some((_, _, stop)) = &self.frames_reading {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl PlayerView {
    /// The file playing, when it is a file of its own (no sequence).
    fn cut_file(&self) -> Option<PathBuf> {
        if self.sequence.is_some() {
            return None;
        }
        self.player.with_state(|s| match &s.source {
            Some(MediaSource::File(path)) if s.media.as_ref().is_some_and(|m| m.has_video() && m.seekable) => {
                Some(path.clone())
            }
            _ => None,
        })
    }

    fn keyframes_wanted(&self) -> bool {
        self.settings.show_keyframes
            || self.settings.limit_in_out_to_keyframes
            || self.keyframe_marks.jump_pending.is_some()
            || self.keyframe_marks.scrub_wants
            || matches!(self.dialog, Some(Dialog::LosslessCut))
    }

    /// From `tick`: starts reading the playing file's keyframes when they
    /// are wanted, and takes them when read.
    pub(super) fn keyframes_tick(&mut self, cx: &mut Context<Self>) {
        self.frame_marks_tick(cx);
        let file = if self.keyframes_wanted() { self.cut_file() } else { None };
        let marks = &mut self.keyframe_marks;
        if file.is_none() && marks.reading.is_none() {
            // Kept for the same file coming back (a menu closed and opened).
            return;
        }
        if let Some(path) = file.clone()
            && marks.path != file
        {
            if let Some((_, stop)) = marks.reading.take() {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            marks.path = file;
            marks.ready = None;
            marks.failed = None;
            let found: Found = Default::default();
            let stop = Arc::new(AtomicBool::new(false));
            let (f, s) = (found.clone(), stop.clone());
            let cache = self.settings.thumbnail_cache_dir();
            let spawned = std::thread::Builder::new().name("keyframes".into()).spawn(move || {
                let result = lossless::keyframes(&path, &cache, &s).map_err(|e| format!("{e:#}"));
                *f.lock() = Some(result);
            });
            if spawned.is_ok() {
                marks.reading = Some((found, stop));
            }
            return;
        }
        self.cut_end_tick(cx);
        let marks = &mut self.keyframe_marks;
        let Some((found, _)) = &marks.reading else { return };
        let Some(result) = found.lock().take() else { return };
        marks.reading = None;
        match result {
            Ok(k) if !k.times.is_empty() => marks.ready = Some(Arc::new(k)),
            Ok(_) => marks.failed = Some("no keyframes found".into()),
            Err(e) => {
                log::info!("keyframes: {e}");
                marks.failed = Some(e);
            }
        }
        // Read for an Alt drag: kept, not asked for again.
        self.keyframe_marks.scrub_wants = false;
        if let Some(forward) = self.keyframe_marks.jump_pending.take() {
            self.jump_to_keyframe(forward, cx);
        }
        if std::mem::take(&mut self.keyframe_marks.snap_pending) && self.settings.limit_in_out_to_keyframes {
            self.snap_in_out_to_keyframes();
        }
        cx.notify();
    }

    /// Reads the open-GOP I-frames and damaged packets of the file playing
    /// while the keyframes' strip shows (and only then: every packet is
    /// read); stops when it hides.
    fn frame_marks_tick(&mut self, cx: &mut Context<Self>) {
        let wanted =
            if self.keyframe_strip_shown() && self.keyframes_here().is_some() { self.cut_file() } else { None };
        let marks = &mut self.keyframe_marks;
        let Some(file) = wanted else {
            if let Some((_, _, stop)) = marks.frames_reading.take() {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            return;
        };
        if marks.frames.as_ref().is_some_and(|(p, _)| *p == file) {
            return;
        }
        if let Some((path, slot, stop)) = &marks.frames_reading {
            if *path != file {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                marks.frames_reading = None;
            } else {
                let Some(result) = slot.lock().take() else { return };
                let path = path.clone();
                marks.frames_reading = None;
                match result {
                    Ok(found) => marks.frames = Some((path, Arc::new(found))),
                    Err(e) => {
                        log::info!("frame marks: {e}");
                        // Nothing more to show: don't read it again.
                        marks.frames = Some((path, Default::default()));
                    }
                }
                cx.notify();
                return;
            }
        }
        let cut = marks.ready.as_ref().map(|k| k.times.clone()).unwrap_or_default();
        let slot: FramesSlot = Default::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (sl, st, path) = (slot.clone(), stop.clone(), file.clone());
        let cache = self.settings.thumbnail_cache_dir();
        let spawned = std::thread::Builder::new().name("frame-marks".into()).spawn(move || {
            let result = lossless::frame_marks(&path, &cut, &cache, &st).map_err(|e| format!("{e:#}"));
            *sl.lock() = Some(result);
        });
        if spawned.is_ok() {
            log::info!("frame marks: reading {}", file.display());
            marks.frames_reading = Some((file, slot, stop));
        }
    }

    /// While the dialog is open: where its copy ends, found off the UI
    /// thread for the file's pictures being reordered.
    fn cut_end_tick(&mut self, cx: &mut Context<Self>) {
        let marks = &mut self.keyframe_marks;
        let found = marks.finding_end.as_ref().and_then(|(path, out, slot)| {
            let end = slot.lock().take()?;
            Some((path.clone(), *out, end))
        });
        if found.is_some() {
            marks.end = found;
            marks.finding_end = None;
            cx.notify();
        }
        if !matches!(self.dialog, Some(Dialog::LosslessCut)) || self.keyframe_marks.finding_end.is_some() {
            return;
        }
        let (Some(file), Some(out)) = (self.cut_file(), self.in_out.1) else { return };
        let marks = &mut self.keyframe_marks;
        if marks.end.as_ref().is_some_and(|(p, o, _)| *p == file && *o == out) {
            return;
        }
        let slot: EndSlot = Default::default();
        let (s, path) = (slot.clone(), file.clone());
        let spawned = std::thread::Builder::new().name("cut-end".into()).spawn(move || {
            let end = lossless::end_at(&path, out).unwrap_or(out);
            *s.lock() = Some(end);
        });
        if spawned.is_ok() {
            marks.finding_end = Some((file, out, slot));
        }
    }

    /// The playing file's keyframes, if read.
    pub(super) fn keyframes_here(&self) -> Option<Arc<Keyframes>> {
        let marks = &self.keyframe_marks;
        marks.ready.clone().filter(|_| marks.path.is_some() && marks.path == self.cut_file())
    }

    /// With "Limit In and Out to Keyframes": `t` on the nearest keyframe.
    /// Keyframes not read yet: as it is, put on one when they come.
    pub(super) fn limit_to_keyframe(&mut self, t: f64) -> f64 {
        if !self.settings.limit_in_out_to_keyframes || self.cut_file().is_none() {
            return t;
        }
        match self.keyframes_here() {
            Some(k) => k.nearest(t).unwrap_or(t),
            None => {
                self.keyframe_marks.snap_pending = true;
                t
            }
        }
    }

    /// In and Out each on its nearest keyframe (Out kept after In).
    fn snap_in_out_to_keyframes(&mut self) {
        let Some(k) = self.keyframes_here() else { return };
        let (a, b) = self.in_out;
        let a = a.map(|a| k.nearest(a).unwrap_or(a));
        let b = b.map(|b| {
            let n = k.nearest(b).unwrap_or(b);
            match a {
                Some(a) if n <= a => k.times.iter().copied().find(|&t| t > a).unwrap_or(b),
                _ => n,
            }
        });
        self.in_out = (a, b);
    }

    pub(super) fn toggle_limit_in_out_to_keyframes(&mut self, cx: &mut Context<Self>) {
        self.settings.limit_in_out_to_keyframes = !self.settings.limit_in_out_to_keyframes;
        self.settings.save();
        if self.settings.limit_in_out_to_keyframes && (self.in_out.0.is_some() || self.in_out.1.is_some()) {
            if self.keyframes_here().is_some() {
                self.snap_in_out_to_keyframes();
            } else {
                self.keyframe_marks.snap_pending = true;
            }
        }
        self.osd(
            if self.settings.limit_in_out_to_keyframes { "In and Out on keyframes" } else { "In and Out anywhere" },
            cx,
        );
        self.keyframes_tick(cx);
        cx.notify();
    }

    pub(super) fn toggle_show_keyframes(&mut self, cx: &mut Context<Self>) {
        self.settings.show_keyframes = !self.settings.show_keyframes;
        self.settings.save();
        self.keyframes_tick(cx);
        cx.notify();
    }

    /// Whether the seek bar has the keyframes' strip: Show Keyframes, and a
    /// video file playing that can be sought.
    pub(super) fn keyframe_strip_shown(&self) -> bool {
        self.settings.show_keyframes && self.cut_file().is_some()
    }

    /// Alt+. / Alt+,: to the next or previous keyframe (a place a cut
    /// without recompression can start), reading them first if need be.
    pub(super) fn jump_to_keyframe(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(file) = self.cut_file() else { return };
        let Some(k) = self.keyframes_here() else {
            if self.keyframe_marks.failed.is_some() && self.keyframe_marks.path.as_ref() == Some(&file) {
                return self.osd("This file's keyframes can't be read", cx);
            }
            self.keyframe_marks.jump_pending = Some(forward);
            self.keyframes_tick(cx);
            return;
        };
        let mut now = self.player.position();
        if let Some((p, t)) = &self.keyframe_marks.last_jump
            && *p == file
            && (now - t).abs() < 0.25
        {
            now = *t;
        }
        let target = if forward {
            k.times.iter().copied().find(|&t| t > now + 1e-3)
        } else {
            k.times.iter().rev().copied().find(|&t| t < now - 1e-3)
        };
        let Some(target) = target else {
            return self.osd(if forward { "No keyframe after this" } else { "No keyframe before this" }, cx);
        };
        self.shuttle_reset();
        // To the keyframe nearest the target, which is the target: only that
        // picture is decoded (an exact seek starts further back, for open
        // GOPs and subtitles, and decodes up to it).
        self.player.seek(target, false, false);
        self.keyframe_marks.last_jump = Some((file, target));
        cx.notify();
    }

    /// Where the seek bar held at `f` goes: with Alt, the keyframe nearest
    /// it (read first if need be; the bar acts as usual until then), and
    /// the drag's seeks become keyframe seeks.
    pub(super) fn keyframe_snapped(&mut self, f: f32, alt: bool) -> Option<f32> {
        let on = alt && self.cut_file().is_some();
        let snapped = on
            .then(|| self.keyframes_here())
            .flatten()
            .and_then(|k| k.nearest(self.bar_time(f64::from(f))))
            .map(|t| self.bar_fraction(t));
        if on && snapped.is_none() && !self.keyframe_marks.scrub_wants {
            self.keyframe_marks.scrub_wants = true;
        }
        if let Some(s) = self.scrub.as_mut() {
            s.set_on_keyframe(snapped.is_some());
        }
        snapped
    }

    /// The room the keyframes' strip takes above the seek bar.
    pub(super) fn keyframe_strip_h(&self) -> f32 {
        if self.keyframe_strip_shown() { super::render::KEYFRAME_STRIP + 2.0 } else { 0.0 }
    }

    /// Marks for the keyframes, `at` placing a time across the bar (0..1),
    /// in a strip `height` high: a short line each, lines closer than a
    /// pixel drawn once.
    pub(super) fn keyframe_ticks(&self, at: &dyn Fn(f64) -> f32, height: f32, color: Rgba) -> Option<AnyElement> {
        if !self.settings.show_keyframes {
            return None;
        }
        let k = self.keyframes_here()?;
        let file = self.cut_file();
        let frames =
            self.keyframe_marks.frames.as_ref().filter(|(p, _)| Some(p) == file.as_ref()).map(|(_, f)| f.clone());
        let near = |list: &[f64], t: f64| {
            let i = list.partition_point(|&x| x < t - 1e-3);
            list.get(i).is_some_and(|&x| (x - t).abs() < 1e-3)
        };
        // Clean starts full height; open-GOP I-frames (also when the
        // container counts them among its keyframes) dimmer and shorter;
        // damaged packets red, drawn last.
        let mut clean = Vec::new();
        let mut open = Vec::new();
        for &t in &k.times {
            if frames.as_ref().is_some_and(|f| near(&f.open, t)) { open.push(at(t)) } else { clean.push(at(t)) }
        }
        if let Some(f) = &frames {
            open.extend(f.open.iter().filter(|&&t| !near(&k.times, t)).map(|&t| at(t)));
        }
        let damaged: Vec<f32> = frames.as_ref().map_or_else(Vec::new, |f| f.damaged.iter().map(|&t| at(t)).collect());
        let dim = gpui::rgba(0xffffff60);
        let red = gpui::rgba(0xff4a3dff);
        Some(
            canvas(
                |_, _, _| (),
                move |bounds: Bounds<Pixels>, _, window, _| {
                    let scale = window.scale_factor();
                    let width = f32::from(bounds.size.width);
                    let one = px(1.0 / scale);
                    let full = bounds.size.height;
                    let mut draw = |fractions: &[f32], color: Rgba, h: Pixels, w: Pixels| {
                        let mut last = i64::MIN;
                        for f in fractions {
                            let column = (f.clamp(0.0, 1.0) * width * scale).round() as i64;
                            if column == last {
                                continue;
                            }
                            last = column;
                            let x = bounds.origin.x + px(column as f32 / scale);
                            let y = bounds.origin.y + (full - h);
                            window.paint_quad(fill(Bounds::new(point(x, y), size(w, h)), color));
                        }
                    };
                    draw(&open, dim, full * 0.6, one);
                    draw(&clean, color, full, one);
                    draw(&damaged, red, full, one * 2.0);
                },
            )
            .absolute()
            .left_0()
            .bottom_0()
            .w_full()
            .h(px(height))
            .into_any_element(),
        )
    }

    /// Edit › Export without Recompression…: In–Out of the file playing.
    pub(super) fn open_lossless_cut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.cut_file() else {
            self.osd("Export without Recompression works on a video file", cx);
            return;
        };
        if !matches!(self.in_out, (Some(a), Some(b)) if b > a) {
            self.osd("Set In and Out first", cx);
            return;
        }
        let own = file.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
        // Its own kind first, then the others its video can go into.
        let mut kinds = vec![own.clone()];
        for k in ["mkv", "mp4", "mov"] {
            if !kinds.iter().any(|e| e.eq_ignore_ascii_case(k)) {
                kinds.push(k.to_owned());
            }
        }
        kinds.retain(|k| lossless::plan(&file, k, &[]).is_ok());
        let Some(ext) = kinds.first().cloned() else {
            let why = lossless::plan(&file, &own, &[]).err().unwrap_or_default();
            self.osd(format!("Can't be cut without recompression: {why}"), cx);
            return;
        };
        // Subtitle files the player has loaded for it go along.
        let subtitles: Vec<PathBuf> = self.player.with_state(|s| {
            s.media.as_ref().map_or_else(Vec::new, |m| {
                m.tracks_of(crate::engine::TrackKind::Subtitle).filter_map(|t| t.external_path.clone()).collect()
            })
        });
        let camera_xml = lossless::has_camera_xml(&file);
        let plan = lossless::plan(&file, &ext, &subtitles);
        self.keyframe_marks.draft = Some(CutDraft { ext, kinds, subtitles, plan, camera_xml });
        self.show_dialog(Dialog::LosslessCut, window, cx);
        self.keyframes_tick(cx);
    }

    fn refresh_cut_plan(&mut self) {
        let Some(file) = self.cut_file() else { return };
        if let Some(d) = self.keyframe_marks.draft.as_mut() {
            d.plan = lossless::plan(&file, &d.ext, &d.subtitles);
        }
    }

    fn add_cut_subtitles(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add subtitles (SRT, ASS, WebVTT)".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let _ = this.update(cx, |v, cx| {
                if let Some(d) = v.keyframe_marks.draft.as_mut() {
                    for p in paths {
                        if !d.subtitles.contains(&p) {
                            d.subtitles.push(p);
                        }
                    }
                }
                v.refresh_cut_plan();
                cx.notify();
            });
        })
        .detach();
    }

    /// Where the copy starts and ends (In and Out snapped, and where it
    /// really ends), once known.
    fn lossless_range(&self) -> Option<(f64, f64, f64)> {
        let (Some(a), Some(b)) = self.in_out else { return None };
        let k = self.keyframes_here()?;
        let (from, to) = k.snap(a, b);
        let file = self.cut_file()?;
        let end = match &self.keyframe_marks.end {
            Some((p, o, end)) if *p == file && *o == b => *end,
            _ => return None,
        };
        Some((from, to, end.max(to)))
    }

    pub(super) fn lossless_cut_dialog(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let line = |text: String| div().text_size(px(13.)).child(text);
        let note = |text: String| div().text_size(px(12.)).text_color(t.text_dim).child(text);
        let label =
            |text: &str| div().w(px(90.)).flex_none().text_size(px(13.)).text_color(t.text_dim).child(text.to_owned());
        let row = || div().flex().items_center().gap_2();
        let mut body = div().p_4().flex().flex_col().gap_2().w(px(560.));
        let file = self.cut_file();
        let name =
            file.as_ref().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        body = body.child(line(name));
        let range = self.lossless_range();
        match (range, &self.keyframe_marks.failed) {
            (Some((from, to, end)), _) => {
                let (a, _) = self.in_out;
                let a = a.unwrap_or(from);
                body = body.child(line(format!(
                    "From {}{}",
                    cut_time(from),
                    if (a - from).abs() < 1e-3 {
                        " (In, a keyframe)".to_owned()
                    } else {
                        format!(" (the keyframe nearest In, {})", cut_time(a))
                    }
                )));
                if end - to < 1e-3 {
                    body = body.child(line(format!("To {} (Out)", cut_time(to))));
                } else {
                    body = body.child(line(format!("To {} (Out is {})", cut_time(end), cut_time(to))));
                    body = body.child(note(
                        "Its pictures are reordered (B-frames): the copy ends at the first place after Out where \
                         every picture before it is whole."
                            .to_owned(),
                    ));
                }
            }
            (None, Some(err)) => body = body.child(note(format!("Its keyframes can't be read: {err}"))),
            (None, None) => body = body.child(note("Finding the keyframes…".to_owned())),
        }
        let Some(draft) = self.keyframe_marks.draft.as_ref() else {
            return self.modal("Export without recompression", 600., body.into_any_element(), None, cx);
        };
        // The container.
        let mut kinds = row().pt_2().child(label("Container"));
        for (i, kind) in draft.kinds.iter().enumerate() {
            let k = kind.clone();
            let mut text = kind.to_ascii_uppercase();
            if i == 0 {
                text.push_str(" (as it is)");
            }
            kinds = kinds.child(self.text_button(
                ("cut-kind", i),
                &text,
                draft.ext == *kind,
                move |this, _, _, cx| {
                    if let Some(d) = this.keyframe_marks.draft.as_mut() {
                        d.ext = k.clone();
                    }
                    this.refresh_cut_plan();
                    cx.notify();
                },
                cx,
            ));
        }
        body = body.child(kinds);
        // What goes in.
        let sources = draft.plan.as_ref().map_or(0, |p| p.len() - draft.subtitles.len());
        match &draft.plan {
            Ok(plan) => {
                let mut list = div().flex().flex_col().gap_1();
                for (i, p) in plan.iter().enumerate() {
                    let (fate, dim) = match &p.fate {
                        lossless::Fate::Copied => ("copied".to_owned(), false),
                        lossless::Fate::Converted(to) => (format!("rewritten as {to}"), false),
                        lossless::Fate::LeftOut => ("left out: this kind of file can't take it".to_owned(), true),
                    };
                    let mut r = row()
                        .text_size(px(12.))
                        .child(div().flex_1().text_color(if dim { t.text_dim } else { t.text }).child(p.label.clone()));
                    r = r.child(div().text_color(t.text_dim).child(fate));
                    if let Some(k) = i.checked_sub(sources) {
                        r = r.child(
                            self.icon_button(
                                ("cut-sub-remove", k),
                                crate::icons::Icon::Delete,
                                "Leave these subtitles out",
                                t,
                                move |this, _, _, cx| {
                                    if let Some(d) = this.keyframe_marks.draft.as_mut()
                                        && k < d.subtitles.len()
                                    {
                                        d.subtitles.remove(k);
                                    }
                                    this.refresh_cut_plan();
                                    cx.notify();
                                },
                                cx,
                            )
                            .size(px(22.)),
                        );
                    }
                    list = list.child(r);
                }
                body = body.child(row().items_start().child(label("Streams")).child(list.flex_1()));
            }
            Err(e) => body = body.child(note(format!("Can't be cut into this kind of file: {e}"))),
        }
        body = body.child(row().child(label("")).child(self.text_button(
            "cut-add-subs",
            "Add subtitles…",
            false,
            |this, _, w, cx| this.add_cut_subtitles(w, cx),
            cx,
        )));
        let mut notes = vec![
            "Pictures and sound are copied as they are: no loss.".to_owned(),
            "Times of day (creation time) move to the copy's start; chapters, tags and markers inside it go along, \
             as do this file's settings in NAVP (color transform, deinterlacing)."
                .to_owned(),
        ];
        if draft.camera_xml {
            notes.push(if matches!(draft.ext.to_ascii_lowercase().as_str(), "mp4" | "mov") {
                "The camera's metadata (gamma, color space, timecode) goes in, made true of the copy.".to_owned()
            } else {
                "The camera's metadata (gamma, color space, timecode) goes beside it, as <name>M01.XML.".to_owned()
            });
        }
        for n in notes {
            body = body.child(note(n));
        }
        if self.export_queue.busy() {
            body = body.child(note("An export is running: this one waits for it (Background Tasks).".to_owned()));
        }
        let ready = range.is_some() && draft.plan.is_ok();
        let footer = self
            .text_button("lossless-go", "Export…", ready, |this, _, w, cx| this.lossless_cut_choose_file(w, cx), cx)
            .into_any_element();
        self.modal("Export without recompression", 600., body.into_any_element(), Some(footer), cx)
    }

    fn lossless_cut_choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(file), Some((from, to, end))) = (self.cut_file(), self.lossless_range()) else { return };
        let Some(draft) = self.keyframe_marks.draft.as_ref() else { return };
        let (ext, subtitles) = (draft.ext.clone(), draft.subtitles.clone());
        let directory = self
            .settings
            .export_dir
            .clone()
            .filter(|d| d.is_dir())
            .or_else(|| file.parent().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        let name = lossless::suggested_name(&file, from, end).with_extension(&ext);
        let picker = cx.prompt_for_new_path(&directory, name.to_str());
        self.close_dialog(window, cx);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut out))) = picker.await else { return };
            // The kind chosen, whatever was typed.
            if out.extension().is_none_or(|e| !e.eq_ignore_ascii_case(&ext)) {
                let mut name = out.into_os_string();
                name.push(".");
                name.push(&ext);
                out = PathBuf::from(name);
            }
            let _ = this.update(cx, |view, cx| {
                if out == file {
                    view.osd("The copy can't replace the file itself", cx);
                    return;
                }
                view.settings.export_dir = out.parent().map(PathBuf::from);
                view.settings.save();
                view.carry_over_to_cut(&file, &out, from, end);
                let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                view.queue_export_spec(ExportSpec::lossless(file, out, from, to, subtitles));
                view.osd(format!("Export queued: {name}"), cx);
                view.export_tick(cx);
            });
        })
        .detach();
    }

    /// What NAVP keeps about `file` (its settings, its markers within
    /// `from`–`end`, moved to the copy's start) for the copy `out`.
    fn carry_over_to_cut(&mut self, file: &std::path::Path, out: &std::path::Path, from: f64, end: f64) {
        {
            let mut store = self.media_overrides.write();
            store.carry_over(file, out);
            store.save();
        }
        let markers: Vec<_> = self
            .marker_store
            .get(file)
            .iter()
            .filter(|m| m.start + m.duration >= from && m.start < end)
            .map(|m| {
                let mut m = m.clone();
                let start = m.start.max(from);
                m.duration = ((m.start + m.duration).min(end) - start).max(0.0);
                m.start = start - from;
                m
            })
            .collect();
        if !markers.is_empty() {
            self.marker_store.set(out, markers);
        }
    }
}

/// A time to the hundredth: `mm:ss.hh` (`h:mm:ss.hh` from an hour).
fn cut_time(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as u64;
    let (h, m, s, c) = (cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100);
    if h > 0 { format!("{h}:{m:02}:{s:02}.{c:02}") } else { format!("{m:02}:{s:02}.{c:02}") }
}
