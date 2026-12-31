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
    /// Where a copy cut at an Out really ends (file, Out, end), and the one
    /// being found.
    end: Option<(PathBuf, f64, f64)>,
    finding_end: Option<(PathBuf, f64, EndSlot)>,
}

impl Drop for KeyframeMarks {
    fn drop(&mut self) {
        if let Some((_, stop)) = &self.reading {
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
            || matches!(self.dialog, Some(Dialog::LosslessCut))
    }

    /// From `tick`: starts reading the playing file's keyframes when they
    /// are wanted, and takes them when read.
    pub(super) fn keyframes_tick(&mut self, cx: &mut Context<Self>) {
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
        if std::mem::take(&mut self.keyframe_marks.snap_pending) && self.settings.limit_in_out_to_keyframes {
            self.snap_in_out_to_keyframes();
        }
        cx.notify();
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

    /// Marks for the keyframes, `at` placing a time across the bar (0..1),
    /// in a strip `height` high: a short line each, lines closer than a
    /// pixel drawn once.
    pub(super) fn keyframe_ticks(&self, at: &dyn Fn(f64) -> f32, height: f32, color: Rgba) -> Option<AnyElement> {
        if !self.settings.show_keyframes {
            return None;
        }
        let k = self.keyframes_here()?;
        let fractions: Vec<f32> = k.times.iter().map(|&t| at(t)).collect();
        Some(
            canvas(
                |_, _, _| (),
                move |bounds: Bounds<Pixels>, _, window, _| {
                    let scale = window.scale_factor();
                    let width = f32::from(bounds.size.width);
                    let mut last = i64::MIN;
                    let shade = gpui::rgba(0x00000070);
                    for f in &fractions {
                        let column = (f.clamp(0.0, 1.0) * width * scale).round() as i64;
                        if column == last {
                            continue;
                        }
                        last = column;
                        let x = bounds.origin.x + px(column as f32 / scale);
                        // A dark edge each side, so it shows on light pictures too.
                        let one = px(1.0 / scale);
                        let h = bounds.size.height;
                        window
                            .paint_quad(fill(Bounds::new(point(x - one, bounds.origin.y), size(one * 3.0, h)), shade));
                        window.paint_quad(fill(Bounds::new(point(x, bounds.origin.y), size(one, h)), color));
                    }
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
        if let Err(why) = lossless::can_copy(&file) {
            self.osd(format!("Can't be cut without recompression: {why}"), cx);
            return;
        }
        self.show_dialog(Dialog::LosslessCut, window, cx);
        self.keyframes_tick(cx);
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
        let mut body = div().p_4().flex().flex_col().gap_2();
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
                body = body.child(note(
                    "Every picture and sound is copied as it is: a file of the same kind, no loss.".to_owned(),
                ));
            }
            (None, Some(err)) => body = body.child(note(format!("Its keyframes can't be read: {err}"))),
            (None, None) => body = body.child(note("Finding the keyframes…".to_owned())),
        }
        if self.export_queue.busy() {
            body = body.child(note("An export is running: this one waits for it (Background Tasks).".to_owned()));
        }
        let ready = range.is_some();
        let footer = self
            .text_button("lossless-go", "Export…", ready, |this, _, w, cx| this.lossless_cut_choose_file(w, cx), cx)
            .into_any_element();
        self.modal("Export without recompression", 520., body.into_any_element(), Some(footer), cx)
    }

    fn lossless_cut_choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(file), Some((from, to, end))) = (self.cut_file(), self.lossless_range()) else { return };
        let directory = self
            .settings
            .export_dir
            .clone()
            .filter(|d| d.is_dir())
            .or_else(|| file.parent().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        let name = lossless::suggested_name(&file, from, end);
        let picker = cx.prompt_for_new_path(&directory, name.to_str());
        self.close_dialog(window, cx);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut out))) = picker.await else { return };
            // The same kind of file as the source, whatever was typed.
            let ext = file.extension().map(|e| e.to_owned()).unwrap_or_default();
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
                let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                view.queue_export_spec(ExportSpec::lossless(file, out, from, to));
                view.osd(format!("Export queued: {name}"), cx);
                view.export_tick(cx);
            });
        })
        .detach();
    }
}

/// A time to the hundredth: `mm:ss.hh` (`h:mm:ss.hh` from an hour).
fn cut_time(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as u64;
    let (h, m, s, c) = (cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100);
    if h > 0 { format!("{h}:{m:02}:{s:02}.{c:02}") } else { format!("{m:02}:{s:02}.{c:02}") }
}
