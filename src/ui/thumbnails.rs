//! Shared timeline previews, backed by a cancellable local-file worker.

use super::background_tasks::{
    ControlStatus, GenerationQueue, PersistedGeneration, TaskControl, TaskId, TaskInfo, TaskKind, TaskRegistry,
    TaskState,
};
use crate::engine::thumbnails::FrameSampling;
use crate::engine::thumbnails::{
    GenerationProgress, PartialSamples, Thumbnail, ThumbnailPolicy, ThumbnailSpec,
    barcode_cache::Barcode,
    cache::{
        GenerationControl, HoverCache, Policy, Stats, generate_compressed, maintain, maintain_with_sync,
        with_compatible_cache,
    },
};
use crate::engine::{MediaSource, PlaybackState, Player, Status, TrackId};
use crate::settings::{Settings, ThumbnailDisplaySettings, TimelineVisualization};
use gpui::{
    AnyElement, Bounds, ContentMask, Corners, Hsla, ImageId, RenderImage, canvas, div, point, prelude::*, px, relative,
    size,
};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};

#[derive(Clone, PartialEq, Eq)]
struct Request {
    policy: ThumbnailPolicy,
    path: PathBuf,
    spec: ThumbnailSpec,
    directory: PathBuf,
    decoded_budget: u64,
}

impl Request {
    fn from_state(st: &PlaybackState, settings: &Settings) -> Option<Self> {
        if !settings.timeline_thumbnails
            || (!settings.filmstrip_auto_playback
                && settings.playlist_thumbnails == crate::settings::PlaylistThumbnails::None
                && !settings.chapter_thumbnails
                && ![false, true].into_iter().any(|fullscreen| {
                    settings.timeline_visualization(fullscreen).uses_video()
                        || settings.timeline_hover_enabled(fullscreen)
                }))
        {
            return None;
        }
        Self::for_media(st, settings)
    }

    fn for_media(st: &PlaybackState, settings: &Settings) -> Option<Self> {
        if !settings.timeline_thumbnails || !matches!(st.status, Status::Playing | Status::Paused | Status::Ended) {
            return None;
        }
        let (Some(MediaSource::File(path)), Some(TrackId::Stream(stream)), Some(media)) =
            (&st.source, st.selected.video, &st.media)
        else {
            return None;
        };
        if !media.seekable
            || !media.duration.is_finite()
            || media.duration <= 0.0
            || !media.tracks.iter().any(|t| t.id == TrackId::Stream(stream) && !t.is_cover_art)
        {
            return None;
        }
        Some(Self {
            policy: settings.thumbnail_policy(),
            path: path.clone(),
            spec: settings.thumbnail_policy().spec(stream, media.duration).ok()?,
            directory: settings.thumbnail_cache_dir(),
            decoded_budget: settings.thumbnail_decoded_ram_bytes(),
        })
    }
}

struct Worker {
    control: Arc<TaskControl>,
    task_id: Option<TaskId>,
    request: Request,
    may_generate: bool,
    cancel: Arc<AtomicBool>,
    generating: Arc<AtomicBool>,
    progress: Arc<GenerationProgress>,
    result: Receiver<anyhow::Result<WorkerImages>>,
}

impl Worker {
    fn sync_task(&mut self, registry: &mut TaskRegistry) {
        if self.task_id.is_none() && self.generating.load(Ordering::Acquire) {
            let id = registry.insert(TaskInfo {
                kind: TaskKind::Filmstrip,
                path: self.request.path.clone(),
                stream: Some(self.request.spec.stream),
                cache_directory: self.request.directory.clone(),
                description: format!(
                    "Playback filmstrip ({} samples, {} x {})",
                    self.request.spec.count, self.request.spec.width, self.request.spec.height
                ),
            });
            registry.transition(id, TaskState::Running, None);
            self.task_id = Some(id);
            if matches!(self.control.status(), ControlStatus::Pausing | ControlStatus::Paused) {
                registry.transition(id, TaskState::Pausing, None);
            }
        }
        if let Some(id) = self.task_id {
            registry.progress(id, self.progress.snapshot().1 as u8);
            if self.cancel.load(Ordering::Relaxed) {
                registry.transition(id, TaskState::Cancelling, None);
            } else if self.control.status() == ControlStatus::Paused {
                registry.transition(id, TaskState::Paused, None);
            }
        }
    }

    fn finish_task(&mut self, registry: &mut TaskRegistry, result: &anyhow::Result<WorkerImages>) {
        // A fast extraction can finish between two UI ticks. Register it even then.
        self.sync_task(registry);
        if let Some(id) = self.task_id {
            let (state, error) = if self.cancel.load(Ordering::Relaxed) {
                (TaskState::Cancelled, None)
            } else if let Err(err) = result {
                (TaskState::Failed, Some(err.to_string()))
            } else {
                (TaskState::Completed, None)
            };
            registry.transition(id, state, error);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.control.cancel();
    }
}

enum WorkerSamples {
    /// The pictures decoded (untouched: the file's transform and look are
    /// applied as they are drawn, `TimelineThumbnails::timeline_look`).
    Decoded(Vec<Thumbnail>),
    Compressed(HoverCache),
}

struct WorkerImages {
    samples: WorkerSamples,
    generated: bool,
}

/// What timeline pictures are drawn through: the file's transform and
/// look as one table (`color::thumbnail_table_now`), none when nothing
/// applies. The pictures stay untouched in memory; the GPU draws them
/// through it (`engine::gpu_looks`), else the strip shown is colored on the
/// CPU as one picture of its size (`paint_strip`), so a change of look or
/// intensity shows with the video's picture.
pub(super) type TimelineLook = Option<Arc<crate::engine::color::LookTable>>;

/// Pictures colored on the CPU (a strip shown, a hover picture), kept while
/// they are drawn; those replaced are dropped from GPUI's atlas a moment
/// later (a frame may still draw them).
#[derive(Default)]
struct Colored {
    kept: Vec<(u64, Arc<RenderImage>, std::time::Instant)>,
    retiring: Vec<(Arc<RenderImage>, std::time::Instant)>,
}

thread_local! {
    static COLORED: RefCell<Colored> = RefCell::default();
}

/// At most this many colored pictures kept (strips, the old one fading,
/// hover and chapter pictures).
const COLORED_KEPT: usize = 24;

/// The picture kept for `key`, else the one `make` makes (kept).
fn colored(
    window: &mut gpui::Window,
    key: u64,
    make: impl FnOnce() -> Option<Arc<RenderImage>>,
) -> Option<Arc<RenderImage>> {
    COLORED.with_borrow_mut(|c| {
        let now = std::time::Instant::now();
        // Replaced a moment ago: no frame draws them any more.
        let (gone, still): (Vec<_>, Vec<_>) = std::mem::take(&mut c.retiring)
            .into_iter()
            .partition(|(_, since)| now.duration_since(*since) > std::time::Duration::from_millis(500));
        c.retiring = still;
        for (image, _) in gone {
            let _ = window.drop_image(image);
        }
        if let Some((_, image, used)) = c.kept.iter_mut().find(|(k, ..)| *k == key) {
            *used = now;
            return Some(image.clone());
        }
        let image = make()?;
        if c.kept.len() >= COLORED_KEPT
            && let Some(oldest) = c.kept.iter().enumerate().min_by_key(|(_, (.., used))| *used).map(|(i, _)| i)
        {
            let (_, old, _) = c.kept.swap_remove(oldest);
            c.retiring.push((old, now));
        }
        c.kept.push((key, image.clone(), now));
        Some(image)
    })
}

fn look_key(look: &crate::engine::color::LookTable) -> (usize, u32) {
    (Arc::as_ptr(&look.table) as usize, look.mix.to_bits())
}

thread_local! {
    /// The backdrop of the file the timeline shows (`timeline_look` keeps
    /// it), drawn beneath its transparent pictures.
    static BACKDROP: std::cell::Cell<crate::engine::Backdrop> =
        const { std::cell::Cell::new(crate::engine::Backdrop::Checkerboard) };
    /// A checkerboard texture to tile beneath them, for one square size
    /// (device pixels).
    static CHECKER: RefCell<Option<(u32, Arc<RenderImage>)>> = const { RefCell::new(None) };
}

/// The checkerboard's squares beneath a timeline picture `height` logical
/// pixels high: smaller with smaller pictures, which stay readable.
fn checker_square(height: f32) -> f32 {
    (height / 9.0).clamp(2.5, 8.0)
}
/// The checker texture's side, in squares (even, so it tiles).
const CHECKER_SQUARES: u32 = 32;

/// `pixels` (BGRA, `w` wide) within `rect` (x0, y0, x1, y1) over the
/// backdrop, its squares `square` device pixels from `origin`.
fn flatten_rect(
    pixels: &mut [u8],
    w: usize,
    (x0, y0, x1, y1): (usize, usize, usize, usize),
    origin: (f32, f32),
    square: f32,
    backdrop: crate::engine::Backdrop,
) {
    let (a, b) = crate::engine::alpha::backdrop_colors(backdrop);
    let square = square.max(1.0);
    for y in y0..y1 {
        let row = ((y as f32 - origin.1) / square).floor() as i64;
        for x in x0..x1 {
            let p = &mut pixels[(y * w + x) * 4..(y * w + x) * 4 + 4];
            let alpha = u32::from(p[3]);
            if alpha == 255 {
                continue;
            }
            let col = ((x as f32 - origin.0) / square).floor() as i64;
            let bg = if (row + col).rem_euclid(2) == 0 { a } else { b };
            // BGRA over RGB.
            for (c, k) in [(0, 2), (1, 1), (2, 0)] {
                p[c] = ((u32::from(p[c]) * alpha + u32::from(bg[k]) * (255 - alpha) + 127) / 255) as u8;
            }
            p[3] = 255;
        }
    }
}

/// The backdrop of the timeline's file beneath a transparent picture at `bounds`.
fn paint_backdrop(window: &mut gpui::Window, bounds: Bounds<gpui::Pixels>) {
    use crate::engine::{Backdrop, alpha::backdrop_colors};
    let backdrop = BACKDROP.get();
    let (a, b) = backdrop_colors(backdrop);
    let rgb = |c: [u8; 3]| gpui::rgb(((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32);
    window.paint_quad(gpui::fill(bounds, rgb(a)));
    if backdrop != Backdrop::Checkerboard {
        return;
    }
    let scale = window.scale_factor();
    let cell = ((checker_square(f32::from(bounds.size.height)) * scale).round() as u32).max(1);
    let side = cell * CHECKER_SQUARES;
    let image = CHECKER.with_borrow_mut(|checker| {
        if checker.as_ref().is_none_or(|(c, _)| *c != cell) {
            let mut buf = vec![0u8; (side * side * 4) as usize];
            for (y, row) in buf.chunks_exact_mut((side * 4) as usize).enumerate() {
                for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let c = if (x as u32 / cell + y as u32 / cell).is_multiple_of(2) { a } else { b };
                    px.copy_from_slice(&[c[2], c[1], c[0], 255]);
                }
            }
            let img = image::RgbaImage::from_raw(side, side, buf)?;
            let new = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(img)]));
            if let Some((_, old)) = checker.replace((cell, new)) {
                let _ = window.drop_image(old);
            }
        }
        checker.as_ref().map(|(_, image)| image.clone())
    });
    let Some(image) = image else { return };
    let step = px(side as f32 / scale);
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        let mut y = bounds.origin.y;
        while y < bounds.origin.y + bounds.size.height {
            let mut x = bounds.origin.x;
            while x < bounds.origin.x + bounds.size.width {
                let _ = window.paint_image(
                    Bounds::new(point(x, y), size(step, step)),
                    Corners::default(),
                    image.clone(),
                    0,
                    false,
                );
                x += step;
            }
            y += step;
        }
    });
}

/// `image` (BGRA) drawn at `bounds` through `look`, over the backdrop
/// when it is `transparent`.
fn draw_picture(
    window: &mut gpui::Window,
    bounds: Bounds<gpui::Pixels>,
    image: &Arc<RenderImage>,
    look: &TimelineLook,
    transparent: bool,
) {
    if transparent {
        paint_backdrop(window, bounds);
    }
    let Some(l) = look else {
        let _ = window.paint_image(bounds, Corners::default(), image.clone(), 0, false);
        return;
    };
    if crate::engine::gpu_looks() {
        let gpu = super::picture_luts::gpu_look(Some(l));
        let _ = window.paint_image_with_lut(bounds, Corners::default(), image.clone(), 0, false, gpu);
        return;
    }
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        ("picture", image.id, look_key(l)).hash(&mut h);
        h.finish()
    };
    let shown = colored(window, key, || {
        let size = image.size(0);
        let mut bytes = image.as_bytes(0)?.to_vec();
        l.apply_bgra(&mut bytes);
        let buffer = image::RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, bytes)?;
        Some(Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buffer)])))
    });
    let _ = window.paint_image(bounds, Corners::default(), shown.unwrap_or_else(|| image.clone()), 0, false);
}

#[derive(Clone)]
pub(super) struct Preview {
    pub(super) time: f64,
    pub(super) image: Arc<RenderImage>,
    pub(super) width: u32,
    pub(super) height: u32,
    /// Transparent somewhere: the backdrop is drawn beneath it.
    pub(super) transparent: bool,
}

impl Preview {
    /// A picture of the timeline (seek bar), drawn over the file's
    /// backdrop where it is transparent.
    pub(super) fn picture(t: Thumbnail) -> Self {
        let transparent = crate::engine::alpha::any_transparent(t.image.as_raw());
        Self { transparent, ..Self::from_bgra(t) }
    }

    /// Anything else (rows' pictures, already over their backdrop;
    /// waveforms and cover art, drawn over what is beneath them).
    pub(super) fn from_bgra(t: Thumbnail) -> Self {
        let (width, height) = t.image.dimensions();
        let transparent = false;
        Self {
            time: t.time,
            image: Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(t.image)])),
            width,
            height,
            transparent,
        }
    }

    /// A copy of the picture (BGRA, as extracted) for analysis.
    pub(super) fn sample(&self) -> Option<Thumbnail> {
        let bytes = self.image.as_bytes(0)?.to_vec();
        Some(Thumbnail { time: self.time, image: image::RgbaImage::from_raw(self.width, self.height, bytes)? })
    }

    pub(super) fn element(&self, width: f32, height: f32) -> AnyElement {
        self.element_with_look(width, height, None)
    }

    /// Drawn through `look` (a timeline picture: `TimelineThumbnails::timeline_look`).
    pub(super) fn element_with_look(&self, width: f32, height: f32, look: TimelineLook) -> AnyElement {
        let image = self.image.clone();
        let transparent = self.transparent;
        let aspect = self.width as f32 / self.height as f32;
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let tw = w.min(h * aspect);
                let th = h.min(w / aspect);
                let target = Bounds::new(
                    point(bounds.origin.x + px((w - tw) * 0.5), bounds.origin.y + px((h - th) * 0.5)),
                    size(px(tw), px(th)),
                );
                draw_picture(window, target, &image, &look, transparent);
            },
        )
        .w(px(width))
        .h(px(height))
        .flex_none()
        .into_any_element()
    }
}

/// The timeline cache publishes samples in strictly increasing time order.
/// Keep the earlier sample on an exact tie, as the previous linear scan did.
fn nearest_sorted_index<T>(samples: &[T], target: f64, time: impl Fn(&T) -> f64) -> Option<usize> {
    if samples.is_empty() || !target.is_finite() {
        return None;
    }
    let next = samples.partition_point(|sample| time(sample) < target);
    if next == 0 {
        return Some(0);
    }
    if next == samples.len() || target - time(&samples[next - 1]) <= time(&samples[next]) - target {
        Some(next - 1)
    } else {
        Some(next)
    }
}

fn chapter_sample_index<T>(samples: &[T], start: f64, end: f64, time: impl Fn(&T) -> f64) -> Option<usize> {
    if !start.is_finite() || !end.is_finite() || end <= start {
        return None;
    }
    let first = samples.partition_point(|sample| time(sample) < start);
    let last = samples.partition_point(|sample| time(sample) < end);
    let target = start + (end - start) * 0.25;
    nearest_sorted_index(&samples[first..last], target, time).map(|i| first + i)
}

type FilmstripSelection = Rc<RefCell<Option<(usize, f64, Vec<usize>)>>>;

/// Which picture made so far goes in each of `count` places along `duration`
/// (`(from the earlier pass, index)`), where it is already the one the
/// finished filmstrip will have there: up to the time of this pass's last
/// picture (no later picture is earlier, so none can be nearer), and beyond
/// it, an earlier finished pass's.
fn partial_cells(samples: &PartialSamples, count: usize, duration: f64) -> Vec<Option<(bool, usize)>> {
    let last = samples.current.last().map(|(t, _)| *t);
    (0..count)
        .map(|i| {
            let time = (i as f64 + 0.5) / count as f64 * duration;
            if last.is_some_and(|last| time <= last) {
                nearest_sorted_index(&samples.current, time, |s| s.0).map(|n| (false, n))
            } else {
                nearest_sorted_index(&samples.previous, time, |s| s.0).map(|n| (true, n))
            }
        })
        .collect()
}

/// The filmstrip while its pictures are being made: each place shows the
/// picture the finished filmstrip will have there once that is certain
/// (`partial_cells`), and stays empty before, so the strip never changes a
/// picture it shows.
#[derive(Default)]
struct PartialFilmstrip {
    samples: PartialSamples,
    decoded: std::collections::HashMap<(bool, usize), Preview>,
    display: Rc<RefCell<PartialDisplay>>,
}

#[derive(Default)]
struct PartialDisplay {
    /// Width over height of a place's picture, as the finished filmstrip
    /// will count its places.
    aspect: Option<f32>,
    /// Places along the strip and the media's length, as last painted.
    layout: Option<(usize, f64)>,
    cells: Vec<Option<Preview>>,
    /// When each picture shown first showed, for its fade.
    appeared: std::collections::HashMap<ImageId, std::time::Instant>,
}

/// The filmstrip's opacity while its pictures are being made, as a share
/// of the one set for it; the finished strip fades up from it.
const GENERATING_OPACITY: f32 = 0.45;
const PICTURE_FADE_IN: std::time::Duration = std::time::Duration::from_millis(300);
/// After the wheel goes, before the finished strip fades up.
const FINISHED_PAUSE: std::time::Duration = std::time::Duration::from_millis(150);
const FINISHED_FADE: std::time::Duration = std::time::Duration::from_millis(500);

impl PartialFilmstrip {
    /// `decoded_final`: the finished set will be decoded whole (its places
    /// counted by its pictures' shape), not read from JPEGs (by `spec`'s).
    fn update(
        &mut self,
        progress: &GenerationProgress,
        spec: ThumbnailSpec,
        decoded_final: bool,
        path: &std::path::Path,
        retired: &mut Vec<ImageId>,
    ) -> bool {
        let mut changed = false;
        if let Some(samples) = progress.partial(self.samples.version) {
            if samples.current.len() < self.samples.current.len() {
                // Another pass: this one's pictures are now the earlier pass's.
                let old: Vec<_> = self.decoded.drain().collect();
                for ((previous, i), preview) in old {
                    if previous {
                        retired.push(preview.image.id);
                    } else {
                        self.decoded.insert((true, i), preview);
                    }
                }
            }
            self.samples = samples;
            changed = true;
        }
        let mut display = self.display.borrow_mut();
        if display.aspect.is_none() {
            display.aspect = if decoded_final {
                self.samples.current.first().and_then(|(time, jpeg)| {
                    let t = crate::engine::thumbnails::cache::decode_partial(jpeg, spec, *time).ok()?;
                    let (w, h) = t.image.dimensions();
                    (h > 0).then_some(w as f32 / h as f32)
                })
            } else {
                (spec.height > 0).then_some(spec.width as f32 / spec.height as f32)
            };
        }
        let Some((count, duration)) = display.layout else { return changed };
        let keys = partial_cells(&self.samples, count, duration);
        // A few at a time: they are decoded here, on the UI's thread.
        let mut budget = 48;
        for key in keys.iter().flatten() {
            if self.decoded.contains_key(key) || budget == 0 {
                continue;
            }
            let list = if key.0 { &self.samples.previous } else { &self.samples.current };
            let Some((time, jpeg)) = list.get(key.1) else { continue };
            budget -= 1;
            if let Ok(mut t) = crate::engine::thumbnails::cache::decode_partial(jpeg, spec, *time) {
                // Each fades in on its own while they are made: on the CPU
                // they are colored here (the finished strip is colored as
                // one picture as it is drawn).
                if crate::engine::gpu_looks() {
                    crate::engine::color::thumbnail_plain_bgra(t.image.as_mut());
                } else {
                    crate::engine::color::thumbnail_to_bgra(path, &mut t.image);
                }
                self.decoded.insert(*key, Preview::picture(t));
            }
        }
        let cells: Vec<_> = keys.iter().map(|k| k.and_then(|k| self.decoded.get(&k).cloned())).collect();
        let shown = |c: &Option<Preview>| c.as_ref().map(|p| p.image.id);
        if cells.len() != display.cells.len() || cells.iter().zip(&display.cells).any(|(a, b)| shown(a) != shown(b)) {
            display.cells = cells;
            changed = true;
        }
        // Pictures no place shows any more go.
        let used: std::collections::HashSet<_> = keys.into_iter().flatten().collect();
        self.decoded.retain(|key, preview| {
            let keep = used.contains(key);
            if !keep {
                retired.push(preview.image.id);
            }
            keep
        });
        changed
    }

    fn clear(&mut self) -> Vec<ImageId> {
        let retired = self.decoded.drain().map(|(_, p)| p.image.id).collect();
        *self = Self::default();
        retired
    }

    /// Each picture fades in on its own, to `opacity` lowered while the
    /// pictures are being made (`GENERATING_OPACITY`).
    fn element(
        &self,
        duration: f64,
        filmstrip_height: f32,
        opacity: f32,
        strip: &SharedStripCount,
        window: &gpui::Window,
        look: TimelineLook,
    ) -> AnyElement {
        let mut display = self.display.borrow_mut();
        // The places as the finished strip will count them.
        if let Some(count) = display.aspect.and_then(|aspect| strip.borrow_mut().places(aspect)) {
            display.layout = Some((count, duration));
        }
        let now = std::time::Instant::now();
        let shown: Vec<_> = display.cells.iter().enumerate().filter_map(|(i, c)| Some((i, c.clone()?))).collect();
        display.appeared.retain(|id, _| shown.iter().any(|(_, p)| p.image.id == *id));
        let n = display.cells.len().max(1) as f32;
        let mut fading = false;
        let cells: Vec<_> = shown
            .into_iter()
            .map(|(i, preview)| {
                let since = *display.appeared.entry(preview.image.id).or_insert(now);
                let t = (now - since).as_secs_f32() / PICTURE_FADE_IN.as_secs_f32();
                fading |= t < 1.0;
                div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .left(relative(i as f32 / n))
                    .w(relative(1.0 / n))
                    .opacity(opacity * GENERATING_OPACITY * t.clamp(0.0, 1.0))
                    .child(
                        canvas(|_, _, _| (), {
                            let look = look.clone();
                            move |b, _, window, _| paint_place(window, b, &preview, &look)
                        })
                        .size_full(),
                    )
            })
            .collect();
        if fading {
            window.request_animation_frame();
        }
        let measure = strip.clone();
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(filmstrip_height))
            .overflow_hidden()
            .child(
                // The places the strip has room for, as the finished one
                // counts them.
                canvas(
                    |_, _, _| (),
                    move |b, _, window, _| {
                        if measure.borrow_mut().measure(f32::from(b.size.width), f32::from(b.size.height)) {
                            window.request_animation_frame();
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(cells)
            .into_any_element()
    }
}

/// Between the starts of neighbouring columns' fades in a barcode being made.
const COLUMN_STAGGER: std::time::Duration = std::time::Duration::from_millis(4);

/// Two barcodes fading into each other (another one chosen, or found).
const MODE_FADE: std::time::Duration = std::time::Duration::from_millis(250);

/// A visualization fading out: which, a barcode's picture, since when.
type ModeFade = (TimelineVisualization, Option<Arc<Barcode>>, std::time::Instant);

/// Visualizations that draw the same thing (the filmstrip, the waveform)
/// with the state of one: drawn twice at two sizes in one frame, it would be
/// laid out again each frame. They change into each other without a fade.
fn share_parts(a: TimelineVisualization, b: TimelineVisualization) -> bool {
    use TimelineVisualization as V;
    matches!(
        (a, b),
        (V::Filmstrip | V::Waveform, V::FilmstripWaveform) | (V::FilmstripWaveform, V::Filmstrip | V::Waveform)
    )
}

/// A barcode at `height`: bars for one-row barcodes when `bars` gives a
/// theme, otherwise its picture scaled to the strip (kept in `display`, made
/// again for another size, mode or `version`).
#[allow(clippy::too_many_arguments)]
fn barcode_element(
    barcode: Option<Arc<Barcode>>,
    mode: TimelineVisualization,
    height: f32,
    resizing: bool,
    bars: Option<super::theme::Theme>,
    bar_span: &super::barcode::SharedBarSpan,
    display: &Rc<RefCell<BarcodeDisplay>>,
    version: u64,
) -> AnyElement {
    if let Some(theme) = bars
        && mode.has_bars()
        && let Some(barcode) =
            barcode.as_ref().filter(|barcode| barcode.image.height() == super::barcode::bar_rows(mode))
    {
        return super::barcode::bar_graph(barcode.clone(), height, mode, theme, bar_span);
    }
    let display = display.clone();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let Some(source) = &barcode else {
                return;
            };
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let scale = window.scale_factor();
            let width = (w * scale).round().clamp(1.0, 4096.0) as u32;
            let height = (h * scale).round().clamp(1.0, 1024.0) as u32;
            let mut display = display.borrow_mut();
            // Stretch the existing texture during panel drags; rebuild at
            // the final physical size when the slider is released.
            if display.image.as_ref().is_none_or(|(m, w, h, v, _)| {
                *m != mode || *v != version || (!resizing && (*w != width || *h != height))
            }) {
                display.invalidate();
                let raster = super::barcode::display_raster(&source.image, width, height);
                display.image = Some((
                    mode,
                    width,
                    height,
                    version,
                    Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(raster)])),
                ));
            }
            if let Some((.., image)) = &display.image {
                let _ = window.paint_image(bounds, Corners::default(), image.clone(), 0, false);
                display.painted = true;
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .w_full()
    .h(px(height))
    .into_any_element()
}

/// A barcode while its samples are being made: each column shows once the
/// sample the finished barcode will have there is certain (as the filmstrip's
/// places, `partial_cells`), fading in, so the barcode grows along the
/// timeline and never changes a column it shows.
/// A sample's column (earlier pass?, index) and since when it shows.
type ShownColumn = ((bool, usize), std::time::Instant);

#[derive(Default)]
struct PartialBarcode {
    mode: Option<TimelineVisualization>,
    samples: PartialSamples,
    /// Columns of `samples.previous` and `samples.current`, as far as made.
    columns: [Vec<(f64, image::RgbaImage)>; 2],
    /// The last sample of each list, for frame difference.
    last: [Option<image::RgbaImage>; 2],
    /// What each of the barcode's columns shows, and since when.
    shown: RefCell<Vec<Option<ShownColumn>>>,
    display: Rc<RefCell<BarcodeDisplay>>,
    bar_span: super::barcode::SharedBarSpan,
    version: Cell<u64>,
}

impl PartialBarcode {
    fn update(&mut self, progress: &GenerationProgress, spec: ThumbnailSpec, mode: TimelineVisualization) -> bool {
        let mut changed = false;
        if self.mode != Some(mode) {
            self.display.borrow_mut().invalidate();
            let retired = std::mem::take(&mut self.display.borrow_mut().retired);
            *self = Self { mode: Some(mode), ..Self::default() };
            self.display.borrow_mut().retired = retired;
            changed = true;
        }
        if let Some(samples) = progress.partial(self.samples.version) {
            if samples.current.len() < self.samples.current.len() {
                // Another pass: this one's pictures are now the earlier pass's.
                self.columns[0] = std::mem::take(&mut self.columns[1]);
                self.last = [None, None];
            }
            self.samples = samples;
            changed = true;
        }
        // A few at a time: they are decoded here, on the UI's thread.
        let mut budget = 24;
        for (list, samples) in [(0, &self.samples.previous), (1, &self.samples.current)] {
            while self.columns[list].len() < samples.len() && budget > 0 {
                budget -= 1;
                let (time, jpeg) = &samples[self.columns[list].len()];
                let column = match crate::engine::thumbnails::cache::decode_partial(jpeg, spec, *time) {
                    Ok(mut t) => {
                        for pixel in t.image.pixels_mut() {
                            pixel.0.swap(0, 2); // RGBA → BGRA, as the finished barcode's samples
                        }
                        let column = super::barcode::column(mode, &t.image, self.last[list].as_ref());
                        if mode == TimelineVisualization::FrameDifference {
                            self.last[list] = Some(t.image);
                        }
                        column
                    }
                    Err(_) => image::RgbaImage::new(1, 1),
                };
                self.columns[list].push((*time, column));
                changed = true;
            }
        }
        changed
    }

    fn clear(&mut self) -> Vec<ImageId> {
        self.display.borrow_mut().invalidate();
        let retired = std::mem::take(&mut self.display.borrow_mut().retired);
        *self = Self::default();
        retired
    }

    fn take_retired(&self) -> Vec<ImageId> {
        std::mem::take(&mut self.display.borrow_mut().retired)
    }

    /// The barcode so far, each column fading in on its own, at `opacity`.
    fn element(
        &self,
        duration: f64,
        height: f32,
        opacity: f32,
        bars: Option<super::theme::Theme>,
        window: &gpui::Window,
    ) -> Option<AnyElement> {
        let mode = self.mode?;
        let rows = self.columns.iter().flatten().map(|(_, c)| c.height()).max()?;
        let width = super::barcode::WIDTH;
        let last = self.columns[1].last().map(|(t, _)| *t);
        let now = std::time::Instant::now();
        let mut shown = self.shown.borrow_mut();
        shown.resize(width as usize, None);
        let mut fading = false;
        let mut image = image::RgbaImage::new(width, rows);
        // Columns start their fade one after another (`COLUMN_STAGGER`), so the
        // barcode is uncovered as a wave from the left, not a sample's block
        // at once.
        let mut previous_start: Option<std::time::Instant> = None;
        for x in 0..width {
            let time = (f64::from(x) + 0.5) / f64::from(width) * duration;
            let key = if last.is_some_and(|last| time <= last) {
                nearest_sorted_index(&self.columns[1], time, |c| c.0).map(|n| (false, n))
            } else {
                nearest_sorted_index(&self.columns[0], time, |c| c.0).map(|n| (true, n))
            };
            let slot = &mut shown[x as usize];
            if slot.map(|(k, _)| k) != key {
                let start = previous_start.map_or(now, |p| (p + COLUMN_STAGGER).max(now));
                *slot = key.map(|k| (k, start));
            }
            let Some(((previous, n), since)) = *slot else {
                previous_start = None;
                continue;
            };
            previous_start = Some(since);
            let column = &self.columns[usize::from(!previous)][n].1;
            let t =
                (now.saturating_duration_since(since).as_secs_f32() / PICTURE_FADE_IN.as_secs_f32()).clamp(0.0, 1.0);
            fading |= t < 1.0;
            for y in 0..rows {
                let mut pixel = *column.get_pixel(0, (y * column.height() / rows).min(column.height() - 1));
                pixel.0[3] = (f32::from(pixel.0[3]) * t).round() as u8;
                image.put_pixel(x, y, pixel);
            }
        }
        drop(shown);
        if fading {
            window.request_animation_frame();
        }
        self.version.set(self.version.get() + 1);
        let barcode = Arc::new(Barcode { image, analysis: None });
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h(px(height))
                .opacity(opacity * GENERATING_OPACITY)
                .child(barcode_element(
                    Some(barcode),
                    mode,
                    height,
                    false,
                    bars,
                    &self.bar_span,
                    &self.display,
                    self.version.get(),
                ))
                .into_any_element(),
        )
    }
}

/// How many places the filmstrip has: kept while they stay near the width
/// their pictures have (`KEEP_PLACES`), so resizing the window (and the strip
/// with it) stretches them a little rather than move every picture along;
/// when the number does change, the old places fade out over the new.
/// Shared by the finished strip and the one being made, so both agree.
#[derive(Default)]
pub(super) struct StripCount {
    /// The strip's size at its last paint (the number is decided before
    /// painting, from that).
    size: Option<(f32, f32)>,
    count: Option<usize>,
    /// The places before the last change, and since when they fade out.
    fading: Option<(usize, std::time::Instant)>,
}

type SharedStripCount = Rc<RefCell<StripCount>>;

/// A place's width over its picture's, within which the number stays.
const KEEP_PLACES: std::ops::RangeInclusive<f32> = 0.9..=1.11;
/// The old places fading out over the new ones.
const STRIP_FADE: std::time::Duration = std::time::Duration::from_millis(180);

impl StripCount {
    /// Records the size painted. True when it changed (paint again).
    fn measure(&mut self, width: f32, height: f32) -> bool {
        let size = Some((width, height));
        let changed = self.size != size;
        self.size = size;
        changed
    }

    /// The places for pictures `aspect` wide over high, at the size last painted.
    fn places(&mut self, aspect: f32) -> Option<usize> {
        let (width, height) = self.size.filter(|(w, h)| *w > 0.0 && *h > 0.0)?;
        if aspect.is_nan() || aspect <= 0.0 {
            return None;
        }
        let ideal = width / (height * aspect);
        if let Some(n) = self.count
            && KEEP_PLACES.contains(&(ideal / n as f32))
        {
            return Some(n);
        }
        let n = (ideal.round() as usize).clamp(1, 1024);
        if let Some(old) = self.count
            && old != n
        {
            self.fading = Some((old, std::time::Instant::now()));
        }
        self.count = Some(n);
        Some(n)
    }

    /// The places fading out, and their opacity, while they do.
    fn fading(&mut self) -> Option<(usize, f32)> {
        let (n, since) = self.fading?;
        let t = since.elapsed().as_secs_f32() / STRIP_FADE.as_secs_f32();
        if t >= 1.0 {
            self.fading = None;
            return None;
        }
        Some((n, 1.0 - t))
    }
}

/// The pictures (indices into `previews`) for `count` places along `duration`.
fn strip_indices(previews: &[Preview], count: usize, duration: f64) -> Vec<usize> {
    (0..count)
        .filter_map(|i| {
            let time = (i as f64 + 0.5) / count as f64 * duration;
            nearest_sorted_index(previews, time, |preview| preview.time)
        })
        .collect()
}

/// Where `preview` goes in `place` of a strip: filling it, cut to it (a
/// place a little wider or narrower than the picture loses some of its
/// edges, never shows bars), with a pixel between places. The picture's
/// bounds and the place's part shown.
fn place_geometry(
    place: Bounds<gpui::Pixels>,
    preview: &Preview,
) -> Option<(Bounds<gpui::Pixels>, Bounds<gpui::Pixels>)> {
    let w = (f32::from(place.size.width) - 1.0).max(0.0);
    let h = f32::from(place.size.height);
    if w <= 0.0 || h <= 0.0 || preview.width == 0 || preview.height == 0 {
        return None;
    }
    let scale = (w / preview.width as f32).max(h / preview.height as f32);
    let (pw, ph) = (preview.width as f32 * scale, preview.height as f32 * scale);
    let target = Bounds::new(
        point(place.origin.x + px((w - pw) * 0.5), place.origin.y + px((h - ph) * 0.5)),
        size(px(pw), px(ph)),
    );
    Some((target, Bounds::new(place.origin, size(px(w), px(h)))))
}

/// One place of the strip filled with `preview`.
fn paint_place(window: &mut gpui::Window, place: Bounds<gpui::Pixels>, preview: &Preview, look: &TimelineLook) {
    let Some((target, mask)) = place_geometry(place, preview) else { return };
    window.with_content_mask(Some(ContentMask { bounds: mask }), |window| {
        draw_picture(window, target, &preview.image, look, preview.transparent);
    });
}

/// A strip of places, each with its picture. Through a look on the CPU it
/// is one picture of the strip's size, colored as a whole (far fewer
/// pixels than the pictures it is made of), made again only when the
/// pictures, the size or the look change.
fn paint_strip(
    window: &mut gpui::Window,
    clip: Bounds<gpui::Pixels>,
    places: &[(Bounds<gpui::Pixels>, &Preview)],
    look: &TimelineLook,
) {
    let cpu = look.as_ref().filter(|_| !crate::engine::gpu_looks());
    let Some(l) = cpu else {
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            for (place, preview) in places {
                paint_place(window, *place, preview, look);
            }
        });
        return;
    };
    let scale = window.scale_factor();
    let (w, h) = (
        (f32::from(clip.size.width) * scale).ceil().max(1.0) as usize,
        (f32::from(clip.size.height) * scale).ceil().max(1.0) as usize,
    );
    let key = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        ("strip", w, h, look_key(l), BACKDROP.get().to_text()).hash(&mut hasher);
        for (place, preview) in places {
            (
                f32::from(place.origin.x - clip.origin.x).to_bits(),
                f32::from(place.size.width).to_bits(),
                preview.image.id,
            )
                .hash(&mut hasher);
        }
        hasher.finish()
    };
    let strip = colored(window, key, || {
        let mut out = vec![0u8; w * h * 4];
        // Transparent pictures' rects, their squares from each picture's corner.
        let mut clear = Vec::new();
        for (place, preview) in places {
            let Some((target, mask)) = place_geometry(*place, preview) else { continue };
            let Some(src) = preview.image.as_bytes(0) else { continue };
            let (sw, sh) = (preview.width as usize, preview.height as usize);
            let dev = |v: gpui::Pixels, o: gpui::Pixels| f32::from(v - o) * scale;
            let (tx, ty) = (dev(target.origin.x, clip.origin.x), dev(target.origin.y, clip.origin.y));
            let (tw, th) = (f32::from(target.size.width) * scale, f32::from(target.size.height) * scale);
            let x0 = dev(mask.origin.x, clip.origin.x).round().max(0.0) as usize;
            let x1 = (dev(mask.origin.x + mask.size.width, clip.origin.x).round().max(0.0) as usize).min(w);
            let y0 = dev(mask.origin.y, clip.origin.y).round().max(0.0) as usize;
            let y1 = (dev(mask.origin.y + mask.size.height, clip.origin.y).round().max(0.0) as usize).min(h);
            // Each pixel the average of the picture's pixels under it.
            let span = |d: usize, t0: f32, t: f32, n: usize| {
                let a = (((d as f32 - t0) / t) * n as f32).floor().clamp(0.0, n as f32 - 1.0) as usize;
                let b = (((d as f32 + 1.0 - t0) / t) * n as f32).ceil().clamp(a as f32 + 1.0, n as f32) as usize;
                (a, b)
            };
            let cols: Vec<_> = (x0..x1).map(|x| span(x, tx, tw, sw)).collect();
            if preview.transparent {
                let square = checker_square(f32::from(target.size.height)) * scale;
                clear.push(((x0, y0, x1, y1), (tx, ty), square.round()));
            }
            for y in y0..y1 {
                let (sy0, sy1) = span(y, ty, th, sh);
                for (i, &(sx0, sx1)) in cols.iter().enumerate() {
                    let mut sum = [0u32; 4];
                    for sy in sy0..sy1 {
                        let row = &src[(sy * sw + sx0) * 4..(sy * sw + sx1) * 4];
                        for p in row.as_chunks::<4>().0 {
                            for k in 0..4 {
                                sum[k] += u32::from(p[k]);
                            }
                        }
                    }
                    let n = ((sy1 - sy0) * (sx1 - sx0)).max(1) as u32;
                    let o = (y * w + x0 + i) * 4;
                    let alpha = if preview.transparent { (sum[3] / n) as u8 } else { 255 };
                    out[o..o + 4].copy_from_slice(&[(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8, alpha]);
                }
            }
        }
        l.apply_bgra(&mut out);
        // Transparent pictures over their backdrop after the look, which
        // leaves the backdrop as it is.
        for (rect, origin, square) in clear {
            flatten_rect(&mut out, w, rect, origin, square, BACKDROP.get());
        }
        let buffer = image::RgbaImage::from_raw(w as u32, h as u32, out)?;
        Some(Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buffer)])))
    });
    if let Some(strip) = strip {
        let bounds = Bounds::new(clip.origin, size(px(w as f32 / scale), px(h as f32 / scale)));
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            let _ = window.paint_image(bounds, Corners::default(), strip, 0, false);
        });
    }
}

/// The places of a strip `indices.len()` wide.
fn strip_places(clip: Bounds<gpui::Pixels>, n: usize) -> impl Iterator<Item = Bounds<gpui::Pixels>> {
    let cell = f32::from(clip.size.width) / n.max(1) as f32;
    (0..n).map(move |i| {
        Bounds::new(point(clip.origin.x + px(i as f32 * cell), clip.origin.y), size(px(cell), clip.size.height))
    })
}

fn paint_previews(
    window: &mut gpui::Window,
    clip: Bounds<gpui::Pixels>,
    indices: &[usize],
    previews: &[Preview],
    look: &TimelineLook,
) {
    let places: Vec<_> = strip_places(clip, indices.len())
        .zip(indices)
        .filter_map(|(place, &index)| Some((place, previews.get(index)?)))
        .collect();
    paint_strip(window, clip, &places, look);
}

/// A layout decoded for the finished strip (`AdaptiveFilmstrip`).
fn paint_layout(
    window: &mut gpui::Window,
    clip: Bounds<gpui::Pixels>,
    indices: &[usize],
    decoded: &[(usize, Preview)],
    look: &TimelineLook,
) {
    let places: Vec<_> = strip_places(clip, indices.len())
        .zip(indices)
        .filter_map(|(place, index)| {
            let position = decoded.binary_search_by_key(index, |(j, _)| *j).ok()?;
            Some((place, &decoded[position].1))
        })
        .collect();
    paint_strip(window, clip, &places, look);
}

// Only used when the full decoded timeline exceeds the chosen budget.
const ADAPTIVE_HOVER_LIMIT: usize = 16;
const ADAPTIVE_HOVER_RADIUS: usize = 2;

fn hover_decode_order(target: usize, len: usize) -> Vec<usize> {
    if target >= len {
        return Vec::new();
    }
    let mut order = vec![target];
    for distance in 1..=ADAPTIVE_HOVER_RADIUS {
        if let Some(index) = target.checked_sub(distance) {
            order.push(index);
        }
        if let Some(index) = target.checked_add(distance).filter(|&i| i < len) {
            order.push(index);
        }
    }
    order
}

#[derive(Default)]
struct AdaptiveHover {
    times: Vec<f64>,
    requested: Cell<Option<usize>>,
    decoded: RefCell<VecDeque<(usize, Preview)>>,
    failed: Vec<usize>,
    worker: Option<AdaptiveHoverWorker>,
}

struct AdaptiveHoverWorker {
    stop: Arc<AtomicBool>,
    result: Receiver<Vec<(usize, Option<Thumbnail>)>>,
    indices: Vec<usize>,
}

impl Drop for AdaptiveHoverWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl AdaptiveHover {
    fn preview(&self, time: f64) -> Option<Preview> {
        let index = nearest_sorted_index(&self.times, time, |time| *time)?;
        let mut decoded = self.decoded.borrow_mut();
        if let Some(position) = decoded.iter().position(|(i, _)| *i == index) {
            if self.requested.get() == Some(index) {
                self.requested.set(None);
            }
            let entry = decoded.remove(position)?;
            let preview = entry.1.clone();
            decoded.push_back(entry);
            return Some(preview);
        }
        if !self.failed.contains(&index) {
            self.requested.set(Some(index));
        }
        None
    }

    fn update(&mut self, cache: &Arc<HoverCache>, retired: &mut Vec<ImageId>) -> bool {
        let mut changed = false;
        if let Some(worker) = &self.worker {
            match worker.result.try_recv() {
                Ok(results) => {
                    let decoded = self.decoded.get_mut();
                    for (index, image) in results {
                        if let Some(image) = image {
                            decoded.push_back((index, Preview::picture(image)));
                        } else {
                            self.failed.push(index);
                        }
                    }
                    while decoded.len() > ADAPTIVE_HOVER_LIMIT {
                        if let Some((_, preview)) = decoded.pop_front() {
                            retired.push(preview.image.id);
                        }
                    }
                    changed = true;
                }
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    self.failed.extend(worker.indices.iter().copied());
                    changed = true;
                }
            }
            self.worker = None;
        }
        if let Some(target) = self.requested.take() {
            let indices: Vec<_> = hover_decode_order(target, self.times.len())
                .into_iter()
                .filter(|i| !self.failed.contains(i) && !self.decoded.get_mut().iter().any(|(j, _)| j == i))
                .collect();
            if !indices.is_empty() {
                let cache = cache.clone();
                let stop = Arc::new(AtomicBool::new(false));
                let worker_stop = stop.clone();
                let work = indices.clone();
                let (tx, result) = std::sync::mpsc::channel();
                match std::thread::Builder::new().name("timeline-hover".into()).spawn(move || {
                    super::background_priority::lower();
                    let mut results = Vec::new();
                    for index in work {
                        if worker_stop.load(Ordering::Relaxed) {
                            return;
                        }
                        let image = cache.decode_at(index, &worker_stop).ok().map(|mut image| {
                            crate::engine::color::thumbnail_plain_bgra(image.image.as_mut());
                            image
                        });
                        results.push((index, image));
                    }
                    let _ = tx.send(results);
                }) {
                    Ok(_) => self.worker = Some(AdaptiveHoverWorker { stop, result, indices }),
                    Err(err) => {
                        log::debug!("could not start timeline hover worker: {err}");
                        self.failed.extend(indices);
                    }
                }
            }
        }
        changed
    }
}

// Filmstrip cells have a different lifetime from the transient hover preview.
// Keep their decoded images separate, so scrubbing cannot evict visible cells.
const ADAPTIVE_FILMSTRIP_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
struct FilmstripLayout {
    indices: Vec<usize>,
    width: u32,
    height: u32,
}

fn filmstrip_layout(times: &[f64], duration: f64, count: usize, width: u32, height: u32) -> FilmstripLayout {
    let indices: Vec<_> = (0..count)
        .filter_map(|i| nearest_sorted_index(times, (i as f64 + 0.5) / count as f64 * duration, |t| *t))
        .collect();
    let unique = indices.windows(2).filter(|pair| pair[0] != pair[1]).count() + usize::from(!indices.is_empty());
    let pixels = u64::from(width) * u64::from(height) * 4 * unique as u64;
    let scale =
        if pixels > ADAPTIVE_FILMSTRIP_BYTES { (ADAPTIVE_FILMSTRIP_BYTES as f64 / pixels as f64).sqrt() } else { 1.0 };
    FilmstripLayout {
        indices,
        width: ((width as f64 * scale).floor() as u32).max(1),
        height: ((height as f64 * scale).floor() as u32).max(1),
    }
}

/// A layout replaced, its pictures, and since when it fades out.
type FadingLayout = (FilmstripLayout, Vec<(usize, Preview)>, std::time::Instant);

#[derive(Default)]
struct AdaptiveFilmstripDisplay {
    requested: Option<FilmstripLayout>,
    ready: Option<FilmstripLayout>,
    decoded: Vec<(usize, Preview)>,
    /// The layout `ready` replaced, fading out over it, and since when.
    fading: Option<FadingLayout>,
}

impl AdaptiveFilmstripDisplay {
    /// The opacity of the layout fading out, while it does.
    fn fading_opacity(&self) -> Option<f32> {
        let (.., since) = self.fading.as_ref()?;
        let t = since.elapsed().as_secs_f32() / STRIP_FADE.as_secs_f32();
        (t < 1.0).then_some(1.0 - t)
    }
}

#[derive(Default)]
struct AdaptiveFilmstrip {
    display: Rc<RefCell<AdaptiveFilmstripDisplay>>,
    worker: Option<AdaptiveFilmstripWorker>,
}

struct AdaptiveFilmstripWorker {
    layout: FilmstripLayout,
    stop: Arc<AtomicBool>,
    result: Receiver<Vec<(usize, Thumbnail)>>,
}

impl Drop for AdaptiveFilmstripWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl AdaptiveFilmstrip {
    fn update(&mut self, cache: &Arc<HoverCache>, retired: &mut Vec<ImageId>) -> bool {
        let mut display = self.display.borrow_mut();
        let mut changed = false;
        if let Some(worker) = &self.worker {
            match worker.result.try_recv() {
                Ok(images) => {
                    if !worker.stop.load(Ordering::Relaxed) && display.requested.as_ref() == Some(&worker.layout) {
                        // Another number of places: the old ones fade out
                        // over the new (the same number, redone for another
                        // size, just replaces them).
                        let old = std::mem::take(&mut display.decoded);
                        if let Some((_, pictures, _)) = display.fading.take() {
                            retired.extend(pictures.into_iter().map(|(_, p)| p.image.id));
                        }
                        match display.ready.take() {
                            Some(layout) if layout.indices.len() != worker.layout.indices.len() && !old.is_empty() => {
                                display.fading = Some((layout, old, std::time::Instant::now()));
                            }
                            _ => retired.extend(old.into_iter().map(|(_, p)| p.image.id)),
                        }
                        display.decoded = images.into_iter().map(|(i, t)| (i, Preview::picture(t))).collect();
                        display.ready = Some(worker.layout.clone());
                        changed = true;
                    }
                }
                Err(TryRecvError::Empty) => {
                    if display.requested.as_ref() != Some(&worker.layout) {
                        worker.stop.store(true, Ordering::Relaxed);
                    }
                    return false;
                }
                Err(TryRecvError::Disconnected) => {
                    if !worker.stop.load(Ordering::Relaxed) && display.requested.as_ref() == Some(&worker.layout) {
                        // Avoid retrying a failed worker on every UI tick.
                        display.ready = Some(worker.layout.clone());
                        retired.extend(display.decoded.drain(..).map(|(_, p)| p.image.id));
                        changed = true;
                    }
                }
            }
            self.worker = None;
        }
        let Some(layout) = display.requested.clone().filter(|l| display.ready.as_ref() != Some(l)) else {
            return changed;
        };
        let mut indices = layout.indices.clone();
        indices.dedup();
        let (width, height) = (layout.width, layout.height);
        let cache = cache.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (tx, result) = std::sync::mpsc::channel();
        match std::thread::Builder::new().name("timeline-filmstrip".into()).spawn(move || {
            super::background_priority::lower();
            let mut images = Vec::new();
            for index in indices {
                if worker_stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Ok(mut thumbnail) = cache.decode_at(index, &worker_stop) {
                    let (w, h) = thumbnail.image.dimensions();
                    let scale = (width as f64 / w as f64).min(height as f64 / h as f64).min(1.0);
                    if scale < 1.0 {
                        thumbnail.image = image::imageops::resize(
                            &thumbnail.image,
                            ((w as f64 * scale).floor() as u32).max(1),
                            ((h as f64 * scale).floor() as u32).max(1),
                            image::imageops::FilterType::Triangle,
                        );
                    }
                    crate::engine::color::thumbnail_plain_bgra(thumbnail.image.as_mut());
                    images.push((index, thumbnail));
                }
            }
            let _ = tx.send(images);
        }) {
            Ok(_) => self.worker = Some(AdaptiveFilmstripWorker { layout, stop, result }),
            Err(err) => {
                log::debug!("could not start timeline filmstrip worker: {err}");
                display.ready = Some(layout);
                retired.extend(display.decoded.drain(..).map(|(_, p)| p.image.id));
                changed = true;
            }
        }
        changed
    }
}

#[derive(Default)]
struct BarcodeDisplay {
    image: Option<(TimelineVisualization, u32, u32, u64, Arc<RenderImage>)>,
    retired: Vec<ImageId>,
    idle_renders: u32,
    painted: bool,
}

impl BarcodeDisplay {
    fn invalidate(&mut self) {
        self.idle_renders = 0;
        self.painted = false;
        if let Some((.., image)) = self.image.take() {
            self.retired.push(image.id);
        }
    }

    // Keep the display raster through short control-bar transitions. The
    // underlying barcode analysis remains cached independently.
    // Call only from chrome renders, never from picture-only renders.
    fn age(&mut self) {
        if std::mem::take(&mut self.painted) || self.image.is_none() {
            self.idle_renders = 0;
        } else {
            self.idle_renders = self.idle_renders.saturating_add(1);
            if self.idle_renders >= 120 {
                self.invalidate();
            }
        }
    }
}

/// Source analysis has its own identity, independent of the filmstrip profile.
#[derive(Clone, PartialEq, Eq)]
struct SourceBarcodeRequest {
    path: PathBuf,
    stream: usize,
    directory: PathBuf,
    mode: TimelineVisualization,
    recipe: crate::settings::SourceBarcodeRecipe,
    frame_sampling: FrameSampling,
}

#[derive(Default)]
struct SourceBarcodeDisplay {
    request: Option<SourceBarcodeRequest>,
    receiver: Option<Receiver<Option<Barcode>>>,
    image: Option<Arc<Barcode>>,
    attempted: bool,
}

impl SourceBarcodeDisplay {
    fn update(&mut self, request: Option<SourceBarcodeRequest>) -> bool {
        let mut changed = self.request != request;
        if changed {
            *self = Self { request, ..Self::default() };
        }
        if let Some(receiver) = &self.receiver {
            match receiver.try_recv() {
                Ok(image) => {
                    self.image = image.map(Arc::new);
                    self.receiver = None;
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    self.receiver = None;
                    changed = true;
                }
                Err(TryRecvError::Empty) => return changed,
            }
        }
        if !self.attempted
            && let Some(request) = self.request.clone()
        {
            self.attempted = true;
            let (tx, rx) = std::sync::mpsc::channel();
            if std::thread::Builder::new()
                .name("source-barcode-display".into())
                .spawn(move || {
                    super::background_priority::lower();
                    use crate::engine::thumbnails::barcode_cache::{SourceKey, load_source};
                    let image = SourceKey::for_recipe(
                        &request.path,
                        request.stream,
                        request.mode,
                        request.recipe,
                        request.frame_sampling,
                    )
                    .and_then(|key| load_source(&request.directory, &key))
                    .ok()
                    .map(|mut barcode| {
                        // Source analysis is RGBA; GPUI expects BGRA.
                        for pixel in barcode.image.pixels_mut() {
                            pixel.0.swap(0, 2);
                        }
                        barcode
                    });
                    let _ = tx.send(image);
                })
                .is_ok()
            {
                self.receiver = Some(rx);
            }
        }
        changed
    }

    fn image_for(&self, mode: TimelineVisualization) -> Option<Arc<Barcode>> {
        self.request.as_ref().filter(|r| r.mode == mode)?;
        self.image.clone()
    }
}

/// `TimelineThumbnails::timeline_look`'s table, for the file and settings
/// `key`, and a transform's table being made.
#[derive(Default)]
struct StripLook {
    key: Option<(PathBuf, u64)>,
    table: TimelineLook,
    making: Option<((PathBuf, u64), Receiver<()>)>,
}

#[derive(Default)]
pub(super) struct TimelineThumbnails {
    pub(super) waveform: super::waveform::Waveform,
    pub(super) bitrate: super::bitrate_timeline::TimelineBitrate,
    request: Option<Request>,
    worker: Option<Worker>,
    attempted: bool,
    deferred_generation: bool,
    previews: Arc<Vec<Preview>>,
    compressed: Option<Arc<HoverCache>>,
    adaptive_hover: AdaptiveHover,
    adaptive_filmstrip: AdaptiveFilmstrip,
    adaptive_chapters: AdaptiveFilmstrip,
    /// What the pictures are drawn through (`timeline_look`).
    strip_look: RefCell<StripLook>,
    /// The look being set by hand (the intensity slider held), before it is
    /// written into the file's settings: the strip follows it.
    pub(super) held_look: Option<crate::engine::color::Style>,
    filmstrip_selection: FilmstripSelection,
    /// The filmstrip's number of places (see `StripCount`).
    strip_count: SharedStripCount,
    /// The bars' grouping, for one-row barcodes drawn as bars.
    bar_span: super::barcode::SharedBarSpan,
    partial: PartialFilmstrip,
    /// When pictures made while shown were finished, for the strip's fade
    /// up to its full opacity (`finished_fade`).
    generation_finished: Cell<Option<std::time::Instant>>,
    barcodes: Vec<(TimelineVisualization, Arc<Barcode>)>,
    barcode_display: Rc<RefCell<BarcodeDisplay>>,
    /// The visualization shown before, fading out (`MODE_FADE`): a barcode
    /// has its picture with it, drawn apart from the current one's.
    mode_fade: RefCell<Option<ModeFade>>,
    /// The visualization drawn last (None once none is drawn: `not_shown`).
    last_shown: Cell<Option<TimelineVisualization>>,
    fading_display: Rc<RefCell<BarcodeDisplay>>,
    fading_bar_span: super::barcode::SharedBarSpan,
    partial_barcode: PartialBarcode,
    source_barcode: SourceBarcodeDisplay,
    /// The barcode being made or read, its stop, its result, and whether it
    /// was only looked for by the samples' fingerprint (none found is no failure).
    barcode_worker: Option<(TimelineVisualization, Arc<AtomicBool>, Receiver<Barcode>, bool)>,
    barcode_fingerprint: Arc<OnceLock<u64>>,
    /// Modes whose barcode was looked for by the fingerprint alone, before
    /// the samples were there (`update_barcodes`).
    barcode_early: Vec<TimelineVisualization>,
    /// The samples' older fingerprint (of their decoded pixels), worked out
    /// at most once per sample set to find barcodes cached under it; None
    /// when the samples were just made (nothing can be cached under it).
    barcode_legacy: Arc<OnceLock<Option<u64>>>,
    /// Wakes the UI when a barcode read off the UI thread is there.
    ui_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Set with that wake: the UI is to call `update` (`take_woken`).
    woken: Arc<AtomicBool>,
    barcode_failed: Vec<TimelineVisualization>,
    barcode_requested: Option<TimelineVisualization>,
    displayed: [Cell<Option<TimelineVisualization>>; 2],
    /// Hidden only until its data is ready (`visualization_expected`).
    pending: [Cell<bool>; 2],
    policy: Option<Policy>,
    maintenance: Option<Receiver<anyhow::Result<Stats>>>,
    maintenance_pending: bool,
    /// When the cache was last looked after for the cameras' folders.
    maintained: Option<std::time::Instant>,
    clear_pending: Option<Policy>,
    sync_clear_pending: Option<Policy>,
    maintenance_error: bool,
    stats: Option<Stats>,
    completed_path: Option<(PathBuf, bool)>,
}

fn display_during_transition(
    available: TimelineVisualization,
    previous: TimelineVisualization,
    pending: bool,
) -> TimelineVisualization {
    if pending && previous != TimelineVisualization::None { previous } else { available }
}

impl TimelineThumbnails {
    pub(super) fn decoded_preview_bytes(&self) -> u64 {
        self.previews.iter().map(|p| u64::from(p.width) * u64::from(p.height) * 4).sum::<u64>()
            + self
                .adaptive_hover
                .decoded
                .borrow()
                .iter()
                .map(|(_, p)| u64::from(p.width) * u64::from(p.height) * 4)
                .sum::<u64>()
            + self
                .adaptive_filmstrip
                .display
                .borrow()
                .decoded
                .iter()
                .map(|(_, p)| u64::from(p.width) * u64::from(p.height) * 4)
                .sum::<u64>()
            + self
                .adaptive_chapters
                .display
                .borrow()
                .decoded
                .iter()
                .map(|(_, p)| u64::from(p.width) * u64::from(p.height) * 4)
                .sum::<u64>()
    }

    pub(super) fn reset(&mut self) -> Vec<ImageId> {
        if let Some(worker) = &self.worker {
            worker.cancel.store(true, Ordering::Relaxed);
            worker.control.cancel();
        }
        // Keep the worker until it acknowledges cancellation, so the playlist
        // queue cannot start a second extractor for the same file and stream.
        self.request = None;
        self.bitrate.reset();
        let partial = self.partial_barcode.clear();
        self.barcode_display.borrow_mut().retired.extend(partial);
        self.source_barcode = SourceBarcodeDisplay::default();
        self.attempted = false;
        self.deferred_generation = false;
        for mode in &self.displayed {
            mode.set(None);
        }
        self.take_images()
    }

    fn take_images(&mut self) -> Vec<ImageId> {
        let mut retired = self.take_sample_images();
        if let Some((_, stop, ..)) = self.barcode_worker.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.barcode_fingerprint = Arc::default();
        self.barcode_legacy = Arc::default();
        self.barcode_early.clear();
        self.barcodes.clear();
        self.barcode_failed.clear();
        self.barcode_requested = None;
        self.barcode_display.borrow_mut().invalidate();
        retired.extend(self.take_retired_barcode_images());
        retired
    }

    /// What the file's timeline pictures are drawn through now (made at
    /// once when its transform is made already, so it changes with the
    /// video's picture; else the old one until a thread has made it).
    pub(super) fn timeline_look(&self) -> TimelineLook {
        let Some(request) = &self.request else { return None };
        let path = &request.path;
        BACKDROP.set(crate::engine::alpha::backdrop_for(path));
        let held = self.held_look.as_ref();
        let key = (
            path.clone(),
            crate::engine::color::thumbnail_look_key(path)
                ^ held.map_or(0, |h| {
                    use std::hash::{Hash, Hasher};
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    serde_json::to_string(h).unwrap_or_default().hash(&mut hasher);
                    hasher.finish()
                }),
        );
        let mut state = self.strip_look.borrow_mut();
        if state.key.as_ref() == Some(&key) {
            return state.table.clone();
        }
        if let Some(table) = crate::engine::color::thumbnail_table_now(path, held) {
            state.key = Some(key);
            state.table = table.clone();
            state.making = None;
            return table;
        }
        if state.making.as_ref().is_none_or(|(k, _)| *k != key) {
            let (tx, result) = std::sync::mpsc::channel();
            let p = path.clone();
            let spawned = std::thread::Builder::new().name("timeline-look".into()).spawn(move || {
                // Makes (and keeps) the transform's table.
                let _ = crate::engine::color::thumbnail_lut(&p);
                let _ = tx.send(());
            });
            if spawned.is_ok() {
                state.making = Some((key, result));
            }
        }
        state.table.clone()
    }

    /// True when a transform's table was made (draw again).
    fn strip_look_made(&mut self) -> bool {
        let state = self.strip_look.get_mut();
        match state.making.as_ref().map(|(_, r)| r.try_recv()) {
            Some(Ok(())) | Some(Err(TryRecvError::Disconnected)) => {
                state.making = None;
                // Asked again at the next draw.
                state.key = None;
                true
            }
            _ => false,
        }
    }

    /// The samples' pictures, not the barcodes made of them.
    fn take_sample_images(&mut self) -> Vec<ImageId> {
        let mut retired: Vec<_> = self.previews.iter().map(|p| p.image.id).collect();
        self.previews = Arc::default();
        self.compressed = None;
        retired.extend(self.adaptive_hover.decoded.get_mut().drain(..).map(|(_, p)| p.image.id));
        self.adaptive_hover = AdaptiveHover::default();
        retired.extend(self.adaptive_filmstrip.display.borrow_mut().decoded.drain(..).map(|(_, p)| p.image.id));
        self.adaptive_filmstrip = AdaptiveFilmstrip::default();
        retired.extend(self.adaptive_chapters.display.borrow_mut().decoded.drain(..).map(|(_, p)| p.image.id));
        self.adaptive_chapters = AdaptiveFilmstrip::default();
        self.filmstrip_selection = Rc::default();
        retired.extend(self.partial.clear());
        self.generation_finished.set(None);
        retired
    }

    /// Also cover workers that have not yet registered their generation phase.
    pub(super) fn set_generation_paused(&mut self, paused: bool, registry: &mut TaskRegistry) {
        if let Some(worker) = &mut self.worker {
            worker.sync_task(registry);
        }
        let Some(worker) = &self.worker else { return };
        if worker.cancel.load(Ordering::Relaxed) {
            return;
        }
        let changed = if paused { worker.control.pause() } else { worker.control.resume() };
        if changed && let Some(id) = worker.task_id {
            registry.transition(id, if paused { TaskState::Pausing } else { TaskState::Running }, None);
        }
    }

    /// Persist only actual playback generation, never a cache-read worker.
    pub(super) fn generation_checkpoint_job(&self, directory: &std::path::Path) -> Option<PersistedGeneration> {
        let worker = self.worker.as_ref()?;
        if worker.cancel.load(Ordering::Relaxed)
            || !worker.generating.load(Ordering::Acquire)
            || worker.request.directory != directory
        {
            return None;
        }
        Some(PersistedGeneration::Thumbnail {
            path: worker.request.path.clone(),
            stream: Some(worker.request.spec.stream),
            single: false,
            missing_only: true,
            policy: worker.request.policy,
        })
    }

    pub(super) fn pause_generation_task(&self, id: TaskId, registry: &mut TaskRegistry) -> bool {
        let Some(worker) = &self.worker else { return false };
        if worker.task_id != Some(id) || worker.cancel.load(Ordering::Relaxed) {
            return false;
        }
        if !registry.transition(id, TaskState::Pausing, None) {
            return false;
        }
        worker.control.pause()
    }

    pub(super) fn resume_generation_task(&self, id: TaskId, registry: &mut TaskRegistry) -> bool {
        let Some(worker) = &self.worker else { return false };
        if worker.task_id != Some(id) || worker.cancel.load(Ordering::Relaxed) {
            return false;
        }
        if !matches!(worker.control.status(), ControlStatus::Pausing | ControlStatus::Paused) {
            return false;
        }
        if !registry.transition(id, TaskState::Running, None) {
            return false;
        }
        worker.control.resume()
    }

    /// Keep the current request attempted so the playback tick does not
    /// restart generation immediately after a user cancellation.
    pub(super) fn cancel_generation_task(&mut self, id: TaskId, registry: &mut TaskRegistry) -> bool {
        let Some(worker) = &self.worker else { return false };
        if worker.task_id != Some(id) || worker.cancel.swap(true, Ordering::Relaxed) {
            return false;
        }
        worker.control.cancel();
        if self.request.as_ref() == Some(&worker.request) {
            self.attempted = true;
            self.deferred_generation = false;
        }
        registry.transition(id, TaskState::Cancelling, None);
        true
    }

    pub(super) fn cancel_all_generation_tasks(&mut self, registry: &mut TaskRegistry) {
        // A cache lookup may not yet have reached its generation branch.
        // Suppress that branch as well as already registered generation.
        if let Some(worker) = &mut self.worker {
            worker.sync_task(registry);
            if worker.may_generate || worker.task_id.is_some() {
                worker.cancel.store(true, Ordering::Relaxed);
                worker.control.cancel();
                if let Some(id) = worker.task_id {
                    registry.transition(id, TaskState::Cancelling, None);
                }
            }
        }
        self.attempted = true;
        self.deferred_generation = false;
    }

    pub(super) fn progress(&self) -> Option<Arc<GenerationProgress>> {
        self.worker.as_ref().filter(|_| self.generating()).map(|w| w.progress.clone())
    }

    pub(super) fn cache_read_idle(&self) -> bool {
        self.worker.is_none()
    }

    pub(super) fn generating(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.generating.load(Ordering::Relaxed) && !w.cancel.load(Ordering::Relaxed))
    }

    pub(super) fn can_regenerate(&self, st: &PlaybackState, settings: &Settings) -> bool {
        Request::for_media(st, settings).is_some()
    }

    pub(super) fn busy_for(&self, path: &std::path::Path, stream: Option<usize>) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|w| w.request.path.as_path() == path && stream.is_none_or(|s| s == w.request.spec.stream))
    }

    fn retry_deferred_generation(&mut self, generation_blocked: bool) {
        if !generation_blocked
            && std::mem::take(&mut self.deferred_generation)
            && self.previews.is_empty()
            && self.compressed.is_none()
        {
            self.attempted = false;
        }
    }

    /// Called from the existing UI tick and engine events. Never blocks on extraction.
    /// Whether work off the UI thread asked for an `update`.
    pub(super) fn take_woken(&self) -> bool {
        self.woken.swap(false, Ordering::AcqRel)
    }

    pub(super) fn update(
        &mut self,
        player: &Player,
        settings: &Settings,
        fullscreen: bool,
        playlist_busy: bool,
        registry: &mut TaskRegistry,
    ) -> (bool, Vec<ImageId>) {
        if self.ui_wake.is_none() {
            let wake = player.ui_waker();
            let woken = self.woken.clone();
            self.ui_wake = Some(Arc::new(move || {
                woken.store(true, Ordering::Release);
                wake();
            }));
        }
        let mut changed = self.update_cache(settings);
        let request = player.with_state(|st| Request::from_state(st, settings));
        let request_changed = self.request != request;
        changed |= request_changed;
        if request_changed {
            log::debug!(
                "timeline visualization: samples asked for {:?}",
                request.as_ref().map(|r| (
                    &r.path,
                    r.spec.count,
                    r.spec.width,
                    r.spec.height,
                    &r.directory,
                    r.decoded_budget,
                    format!("{:?}", r.policy),
                    r.spec.frame_sampling
                ))
            );
        }
        let mut retired = if request_changed {
            // Selecting a video visualization can start a new thumbnail request
            // while the current audio waveform is already visible and valid.
            let keep_waveform = player.with_state(|st| self.waveform.ready(st, settings));
            let previous = self.displayed.each_ref().map(|mode| mode.get());
            let retired = self.reset();
            if keep_waveform {
                for (slot, old) in self.displayed.iter().zip(previous) {
                    if old.is_some_and(TimelineVisualization::uses_audio) {
                        slot.set(Some(TimelineVisualization::Waveform));
                    }
                }
            }
            self.request = request;
            retired
        } else {
            Vec::new()
        };
        changed |= if settings.timeline_visualization(fullscreen) == TimelineVisualization::Bitrate {
            player.with_state(|state| self.bitrate.update(Some((state, settings))))
        } else {
            self.bitrate.update(None)
        };
        let source_request = self.request.as_ref().and_then(|request| {
            let mode = settings.timeline_visualization(fullscreen);
            Some(SourceBarcodeRequest {
                path: request.path.clone(),
                stream: request.spec.stream,
                directory: request.directory.clone(),
                mode,
                recipe: settings.source_barcode_profiles.recipe_for(mode)?,
                frame_sampling: request.spec.frame_sampling,
            })
        });
        if self.source_barcode.update(source_request) {
            log::debug!(
                "timeline visualization: source-resolution barcode {}",
                match (&self.source_barcode.image, &self.source_barcode.receiver) {
                    (Some(_), _) => "ready",
                    (None, Some(_)) => "looked for",
                    (None, None) => "not there",
                }
            );
            self.barcode_display.borrow_mut().invalidate();
            retired.extend(self.take_retired_barcode_images());
            changed = true;
        }
        if let Some(worker) = &mut self.worker {
            worker.sync_task(registry);
            if let Some(request) = &self.request
                && worker.generating.load(Ordering::Relaxed)
                && !worker.cancel.load(Ordering::Relaxed)
            {
                let spec = request.spec;
                let decoded_final = u64::from(spec.width) * u64::from(spec.height) * 4 * u64::from(spec.count)
                    <= request.decoded_budget;
                changed |= self.partial.update(&worker.progress, spec, decoded_final, &request.path, &mut retired);
                let mode = settings.timeline_visualization(fullscreen);
                if crate::settings::BarcodeImportRules::MODES.contains(&mode) {
                    changed |= self.partial_barcode.update(&worker.progress, spec, mode);
                }
            }
            let result = match worker.result.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => {
                    // A barcode cached for these samples shows before they come.
                    if self.barcode_fingerprint.get().is_some() {
                        let duration = player.with_state(|st| st.media.as_ref().map_or(0.0, |m| m.duration));
                        changed |= self.update_barcodes(settings, duration, fullscreen);
                    }
                    return (changed || self.generating(), retired);
                }
                Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("thumbnail worker disconnected")),
            };
            worker.finish_task(registry, &result);
            if !worker.cancel.load(Ordering::Relaxed) {
                let generated = worker.generating.load(Ordering::Relaxed);
                match result {
                    Ok(images) => {
                        // The barcodes stay: one read early, by the samples'
                        // fingerprint, is of these samples.
                        retired.extend(self.take_sample_images());
                        if generated {
                            self.generation_finished.set(Some(std::time::Instant::now()));
                        }
                        match images.samples {
                            WorkerSamples::Decoded(mut thumbnails) => {
                                thumbnails.sort_by(|a, b| a.time.total_cmp(&b.time));
                                self.previews = Arc::new(thumbnails.into_iter().map(Preview::picture).collect());
                            }
                            WorkerSamples::Compressed(cache) => {
                                // Retain every JPEG for the adaptive preview consumer.
                                self.adaptive_hover.times = cache.sample_times().collect();
                                self.compressed = Some(Arc::new(cache));
                            }
                        }
                        self.maintenance_pending = true;
                        self.completed_path = self.request.as_ref().map(|r| (r.path.clone(), images.generated));
                        if images.generated {
                            let _ = self.barcode_legacy.set(None);
                        }
                    }
                    Err(err) => log::debug!("timeline thumbnails: {err}"),
                }
            }
            self.worker = None;
            retired.extend(self.partial.clear());
            // The barcode made so far stays until the finished one is there.
            changed = true;
        }
        let paused = registry.generation_pauses().is_paused(GenerationQueue::Thumbnails);
        let filmstrip_selected = matches!(
            settings.timeline_visualization(fullscreen),
            TimelineVisualization::Filmstrip | TimelineVisualization::FilmstripWaveform
        );
        let auto_generate = (settings.filmstrip_auto_playback || filmstrip_selected) && !paused && !playlist_busy;
        self.retry_deferred_generation(!auto_generate);
        if let Some(request) = &self.request
            && !self.attempted
        {
            self.attempted = true;
            let request = request.clone();
            let worker_request = request.clone();
            let config = settings.engine_config();
            let cancel = Arc::new(AtomicBool::new(false));
            let stop = cancel.clone();
            let task_control = Arc::new(TaskControl::default());
            let worker_control = task_control.clone();
            let generating = Arc::new(AtomicBool::new(false));
            let generation_flag = generating.clone();
            let progress = Arc::new(GenerationProgress::new(request.spec.count));
            progress.keep_partial();
            let generation_progress = progress.clone();
            let (tx, result) = std::sync::mpsc::channel();
            let jpeg_fingerprint = self.barcode_fingerprint.clone();
            let wake = self.ui_wake.clone();
            // A cache-only miss can be retried once the active mode requests
            // generation or a matching playlist job or pause releases it.
            self.deferred_generation = !auto_generate;
            match std::thread::Builder::new().name("timeline-thumbnails".into()).spawn(move || {
                super::background_priority::lower();
                let spec = request.spec;
                // Choose using the actual indexed count and dimensions, not
                // the requested recipe: a compatible cache may be much richer.
                let prepare = |cache: HoverCache| {
                    // The barcode's key, known before the samples are decoded,
                    // so a cached barcode can show at once.
                    let decoded = cache.fits_decoded_budget(request.decoded_budget);
                    let lut = if decoded { crate::engine::color::thumbnail_lut_file(&request.path) } else { None };
                    let _ = jpeg_fingerprint.set(crate::engine::thumbnails::barcode_cache::fingerprint_jpegs(
                        &cache,
                        decoded,
                        lut.as_deref(),
                    ));
                    // Its cached barcode can be read now, not at the next tick.
                    if let Some(wake) = &wake {
                        wake();
                    }
                    if decoded {
                        cache.into_decoded(&stop, request.decoded_budget).map(WorkerSamples::Decoded)
                    } else {
                        Ok(WorkerSamples::Compressed(cache))
                    }
                };
                let control = GenerationControl {
                    stop: &stop,
                    generating: &generation_flag,
                    progress: &generation_progress,
                    checkpoint: &|| worker_control.checkpoint(),
                };
                let samples = with_compatible_cache(&request.path, spec, &request.directory, &stop, |actual| {
                    prepare(HoverCache::load(&request.path, actual, &request.directory, &stop)?)
                })
                .or_else(|err| {
                    if !auto_generate || stop.load(Ordering::Relaxed) {
                        return Err(err);
                    }
                    generate_compressed(&request.path, &config, spec, &request.directory, control).and_then(prepare)
                })
                .and_then(|mut samples| {
                    if let WorkerSamples::Decoded(thumbnails) = &mut samples {
                        // Extracted and cached images are RGBA; GPUI's RenderImage
                        // expects BGRA. The file's color transform goes on here.
                        for thumbnail in thumbnails {
                            anyhow::ensure!(!stop.load(Ordering::Relaxed), "thumbnail loading cancelled");
                            crate::engine::color::thumbnail_plain_bgra(thumbnail.image.as_mut());
                        }
                    }
                    anyhow::ensure!(!stop.load(Ordering::Relaxed), "thumbnail loading cancelled");
                    Ok(WorkerImages { samples, generated: generation_flag.load(Ordering::Relaxed) })
                });
                let _ = tx.send(samples);
            }) {
                Ok(_) => {
                    self.worker = Some(Worker {
                        control: task_control,
                        task_id: None,
                        request: worker_request,
                        may_generate: auto_generate,
                        cancel,
                        generating,
                        progress,
                        result,
                    })
                }
                Err(err) => {
                    log::debug!("could not start thumbnail worker: {err}");
                    changed = true;
                }
            }
        }
        let duration = player.with_state(|st| st.media.as_ref().map_or(0.0, |m| m.duration));
        changed |= self.strip_look_made();
        if let Some(cache) = &self.compressed
            && self.request.is_some()
        {
            changed |= self.adaptive_hover.update(cache, &mut retired);
            changed |= self.adaptive_filmstrip.update(cache, &mut retired);
            changed |= self.adaptive_chapters.update(cache, &mut retired);
        }
        changed |= self.update_barcodes(settings, duration, fullscreen);
        (changed || self.generating(), retired)
    }

    fn update_barcodes(&mut self, settings: &Settings, duration: f64, fullscreen: bool) -> bool {
        let mut changed = false;
        let mode = settings.timeline_visualization(fullscreen);
        if self.barcode_requested != Some(mode) {
            self.barcode_requested = Some(mode);
            self.barcode_failed.retain(|m| *m != mode);
        }
        if let Some((mode, _, receiver, early)) = &self.barcode_worker {
            match receiver.try_recv() {
                Ok(image) => {
                    log::debug!("timeline visualization: {mode:?} ready from the samples");
                    if self.partial_barcode.mode == Some(*mode) {
                        // It takes over from the barcode made so far: brought
                        // up from that one's opacity from now on.
                        if self.partial_barcode.columns.iter().any(|c| !c.is_empty()) {
                            self.generation_finished.set(
                                std::time::Instant::now()
                                    .checked_sub(FINISHED_PAUSE)
                                    .or(Some(std::time::Instant::now())),
                            );
                        }
                        let retired = self.partial_barcode.clear();
                        self.barcode_display.borrow_mut().retired.extend(retired);
                    }
                    self.barcodes.push((*mode, Arc::new(image)));
                    self.barcode_worker = None;
                    self.maintenance_pending = true;
                    changed = true;
                }
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    if !*early {
                        self.barcode_failed.push(*mode);
                    }
                    self.barcode_worker = None;
                    changed = true;
                }
            }
        }
        // The samples' fingerprint is known before they are decoded: a barcode
        // made of them before shows at once, read from its cache.
        if self.previews.is_empty()
            && self.compressed.is_none()
            && self.barcode_worker.is_none()
            && crate::settings::BarcodeImportRules::MODES.contains(&mode)
            && !self.barcode_early.contains(&mode)
            && !self.barcodes.iter().any(|(existing, _)| *existing == mode)
            && self.source_barcode.receiver.is_none()
            && self.source_barcode.image_for(mode).is_none()
            && let Some(id) = self.barcode_fingerprint.get().copied()
            && let Some(key) = super::barcode::cache_key(mode, id, duration)
        {
            self.barcode_early.push(mode);
            let directory = settings.thumbnail_cache_dir();
            let stop = Arc::new(AtomicBool::new(false));
            let (tx, rx) = std::sync::mpsc::channel();
            let wake = self.ui_wake.clone();
            if std::thread::Builder::new()
                .name("timeline-barcode".into())
                .spawn(move || {
                    if let Ok(barcode) = crate::engine::thumbnails::barcode_cache::load(&directory, &key)
                        && barcode.analysis.is_some()
                    {
                        let _ = tx.send(barcode);
                    }
                    if let Some(wake) = wake {
                        wake();
                    }
                })
                .is_ok()
            {
                self.barcode_worker = Some((mode, stop, rx, true));
            }
        }
        // Analyze only the currently selected visualization, not the hidden
        // windowed/fullscreen preference. Never redo an analysis during playback.
        if (!self.previews.is_empty() || self.compressed.is_some())
            && self.source_barcode.receiver.is_none()
            && self.source_barcode.image_for(mode).is_none()
            && !self.barcode_failed.contains(&mode)
            && !matches!(
                mode,
                TimelineVisualization::None
                    | TimelineVisualization::Filmstrip
                    | TimelineVisualization::Waveform
                    | TimelineVisualization::FilmstripWaveform
                    | TimelineVisualization::Bitrate
            )
            && !self.barcodes.iter().any(|(existing, _)| *existing == mode)
        {
            let previews = self.previews.clone();
            let compressed = self.compressed.clone();
            let fingerprint = self.barcode_fingerprint.clone();
            let legacy = self.barcode_legacy.clone();
            let directory = settings.thumbnail_cache_dir();
            let stop = Arc::new(AtomicBool::new(false));
            let worker_stop = stop.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            if std::thread::Builder::new()
                .name("timeline-barcode".into())
                .spawn(move || {
                    super::background_priority::lower();
                    use crate::engine::thumbnails::barcode_cache;
                    let bytes = || {
                        previews.iter().filter_map(|p| {
                            let bytes = p.image.as_bytes(0)?;
                            (bytes.len() == p.width as usize * p.height as usize * 4)
                                .then_some((p.time, p.width, p.height, bytes))
                        })
                    };
                    // The fingerprint of the decoded pixels: what barcodes were
                    // keyed by before the JPEGs' (and still, if those are missing).
                    let pixels = || {
                        if let Some(cache) = &compressed {
                            barcode_cache::fingerprint_decoded_samples(
                                cache.sample_times().len(),
                                cache.barcode_samples(&worker_stop),
                                &worker_stop,
                            )
                        } else {
                            barcode_cache::fingerprint_bytes(bytes().count(), bytes(), &worker_stop)
                        }
                    };
                    let (id, by_jpegs) = if let Some(id) = fingerprint.get() {
                        (*id, true)
                    } else {
                        let Some(id) = pixels() else { return };
                        let _ = fingerprint.set(id);
                        (id, false)
                    };
                    let Some(key) = super::barcode::cache_key(mode, id, duration) else {
                        return;
                    };
                    let mut cached = barcode_cache::load(&directory, &key).ok();
                    if by_jpegs && cached.as_ref().is_none_or(|b| b.analysis.is_none()) {
                        // Made before the JPEGs' fingerprint: found by the
                        // pixels' once, and kept under the new key.
                        // Not kept when stopped part way (a mode change).
                        let old = match legacy.get() {
                            Some(old) => *old,
                            None => {
                                let old = pixels();
                                if old.is_some() {
                                    let _ = legacy.set(old);
                                }
                                old
                            }
                        };
                        if let Some(old) = old
                            .and_then(|old| super::barcode::cache_key(mode, old, duration))
                            .and_then(|old| barcode_cache::load(&directory, &old).ok())
                            .filter(|b| b.analysis.is_some())
                        {
                            if let Err(err) = barcode_cache::save(&directory, &key, &old, &worker_stop) {
                                log::debug!("barcode cache: {err}");
                            }
                            cached = Some(old);
                        }
                    }
                    let image = match cached {
                        Some(image) if image.analysis.is_some() => image,
                        legacy => {
                            let image = if let Some(cache) = &compressed {
                                super::barcode::build_incremental_checked(
                                    mode,
                                    cache.barcode_samples(&worker_stop),
                                    duration,
                                    &worker_stop,
                                )
                            } else {
                                super::barcode::build_incremental(
                                    mode,
                                    previews.iter().filter_map(Preview::sample),
                                    duration,
                                    &worker_stop,
                                )
                            };
                            if let Some(image) = image {
                                if !worker_stop.load(Ordering::Relaxed)
                                    && let Err(err) = barcode_cache::save(&directory, &key, &image, &worker_stop)
                                {
                                    log::debug!("barcode cache: {err}");
                                }
                                image
                            } else if let Some(legacy) = legacy {
                                legacy
                            } else {
                                return;
                            }
                        }
                    };
                    if worker_stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let _ = tx.send(image);
                })
                .is_ok()
            {
                self.barcode_worker = Some((mode, stop, rx, false));
            } else {
                self.barcode_failed.push(mode);
                changed = true;
            }
        }
        changed
    }

    fn update_cache(&mut self, settings: &Settings) -> bool {
        // Cameras' folders' rolling cache: looked at again every hour.
        if self.policy.as_ref().is_some_and(|p| p.cameras.is_some())
            && self.maintained.is_none_or(|at| at.elapsed() >= MAINTAIN_CAMERAS_EVERY)
            && self.maintenance.is_none()
        {
            self.maintained = Some(std::time::Instant::now());
            self.maintenance_pending = true;
        }
        let policy = cache_policy(settings);
        let mut changed = false;
        if self.policy.as_ref() != Some(&policy) {
            self.policy = Some(policy.clone());
            self.stats = None;
            self.maintenance_error = false;
            self.maintenance_pending = true;
            changed = true;
        }
        if let Some(receiver) = &self.maintenance {
            match receiver.try_recv() {
                Ok(result) => {
                    self.maintenance = None;
                    match result {
                        Ok(stats) if !self.maintenance_pending => {
                            self.stats = Some(stats);
                            self.maintenance_error = false;
                        }
                        Ok(_) => {}
                        Err(err) => {
                            self.maintenance_error = true;
                            log::debug!("thumbnail cache maintenance: {err}");
                        }
                    }
                    changed = true;
                }
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => {
                    self.maintenance = None;
                    self.maintenance_error = true;
                    changed = true;
                }
            }
        }
        if self.maintenance_pending {
            self.maintenance_pending = false;
            let clear = self.clear_pending.take();
            let clear_requested = clear.is_some();
            let sync_clear = self.sync_clear_pending.take();
            let sync_requested = sync_clear.is_some();
            let job_policy = clear.or(sync_clear.clone()).unwrap_or_else(|| policy.clone());
            let clear_sync = sync_requested && sync_clear.as_ref() == Some(&job_policy);
            if sync_requested && !clear_sync {
                self.sync_clear_pending = sync_clear;
                self.maintenance_pending = true;
            }
            if job_policy != policy {
                self.maintenance_pending = true;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            match std::thread::Builder::new().name("thumbnail-cache".into()).spawn(move || {
                let _ = tx.send(if clear_sync {
                    maintain_with_sync(&job_policy, clear_requested, true)
                } else {
                    maintain(&job_policy, clear_requested)
                });
            }) {
                Ok(_) => self.maintenance = Some(rx),
                Err(err) => {
                    self.maintenance_error = true;
                    log::debug!("could not start cache maintenance: {err}");
                }
            }
        }
        changed
    }

    pub(super) fn take_completed_path(&mut self) -> Option<(PathBuf, bool)> {
        self.completed_path.take()
    }

    /// Recheck a previously missing source barcode when its producer finishes.
    pub(super) fn source_barcodes_completed(
        &mut self,
        path: &std::path::Path,
        stream: usize,
        directory: &std::path::Path,
    ) {
        if self
            .source_barcode
            .request
            .as_ref()
            .is_some_and(|r| r.path.as_path() == path && r.stream == stream && r.directory.as_path() == directory)
        {
            self.source_barcode.receiver = None;
            self.source_barcode.attempted = false;
        }
        self.maintenance_pending = true;
    }

    pub(super) fn refresh_cache_stats(&mut self) {
        self.maintenance_pending = true;
    }

    pub(super) fn clear_sync_cache(&mut self, settings: &Settings) {
        self.waveform.clear_sync_pending();
        self.sync_clear_pending = Some(cache_policy(settings));
        self.stats = None;
        self.maintenance_pending = true;
        self.maintenance_error = false;
    }

    pub(super) fn sync_cache_label(&self) -> String {
        if self.maintenance_error {
            "Cache unavailable".into()
        } else if let Some(stats) = self.stats {
            format!("{:.1} MB · {} cached entries", stats.sync_bytes as f64 / (1024.0 * 1024.0), stats.sync_count)
        } else {
            "Calculating…".into()
        }
    }

    pub(super) fn clear_cache(&mut self, settings: &Settings) {
        self.waveform.clear_pending();
        if let Some((_, stop, ..)) = &self.barcode_worker {
            stop.store(true, Ordering::Relaxed);
        }
        self.clear_pending = Some(cache_policy(settings));
        // Keep already loaded images; prevent an in-flight extraction from
        // writing the entry back after the user clears the cache.
        if let Some(worker) = &self.worker {
            worker.cancel.store(true, Ordering::Relaxed);
            worker.control.cancel();
        }
        self.maintenance_error = false;
        self.maintenance_pending = true;
        self.stats = None;
    }

    pub(super) fn cache_label(&self) -> String {
        if self.maintenance_error {
            "Cache unavailable".into()
        } else if let Some(stats) = self.stats {
            format!("{:.1} MB · {} cached entries", stats.bytes as f64 / (1024.0 * 1024.0), stats.count)
        } else {
            "Calculating…".into()
        }
    }

    pub(super) fn available_visualization(
        &self,
        st: &PlaybackState,
        settings: &Settings,
        fullscreen: bool,
    ) -> TimelineVisualization {
        let mode = settings.timeline_visualization(fullscreen);
        let displayed = &self.displayed[usize::from(fullscreen)];
        self.pending[usize::from(fullscreen)].set(false);
        if mode == TimelineVisualization::Bitrate {
            displayed.set(None);
            return if self.bitrate.ready(st, settings) { mode } else { TimelineVisualization::None };
        }
        if mode == TimelineVisualization::None {
            displayed.set(None);
            return mode;
        }
        let request = Request::from_state(st, settings);
        let samples_ready =
            request.is_some() && self.request == request && (!self.previews.is_empty() || self.compressed.is_some());
        // A barcode is of this request's samples (a new request drops them),
        // and one read by their fingerprint shows before they are decoded.
        let video_ready = |mode| {
            (request.is_some()
                && self.request == request
                && (self.source_barcode.image_for(mode).is_some() || self.barcodes.iter().any(|(m, _)| *m == mode)))
                || (samples_ready
                    && matches!(mode, TimelineVisualization::Filmstrip | TimelineVisualization::FilmstripWaveform))
        };
        let audio = self.waveform.ready(st, settings);
        let video = video_ready(mode);
        let available = if mode.uses_video()
            && !video
            && audio
            && settings.waveform_on_playback(false)
            && st.media.as_ref().is_some_and(|m| !m.has_video())
        {
            TimelineVisualization::Waveform
        } else {
            mode.available(video, audio)
        };
        let video_pending = mode.uses_video()
            && !video
            && request.as_ref().is_some_and(|request| {
                if self.source_barcode.receiver.is_some() {
                    true
                } else if samples_ready {
                    !self.barcode_failed.contains(&mode)
                } else {
                    self.request.as_ref() != Some(request)
                        || !self.attempted
                        || self
                            .worker
                            .as_ref()
                            .is_some_and(|w| &w.request == request && !w.cancel.load(Ordering::Relaxed))
                }
            });
        let audio_pending = mode.uses_audio() && !audio && self.waveform.pending(st, settings, fullscreen);
        // Keep the last usable visualization while the new one is being loaded.
        // Revalidate its data against the current media and enabled settings.
        let previous =
            displayed.get().map_or(TimelineVisualization::None, |old| old.available(video_ready(old), audio));
        let visible = display_during_transition(available, previous, video_pending || audio_pending);
        if displayed.get() != (visible != TimelineVisualization::None).then_some(visible) {
            log::debug!(
                "timeline visualization: showing {visible:?}, was {:?} (data ready {video}, coming {video_pending})",
                displayed.get()
            );
        }
        displayed.set((visible != TimelineVisualization::None).then_some(visible));
        self.pending[usize::from(fullscreen)]
            .set(visible == TimelineVisualization::None && (video_pending || audio_pending));
        visible
    }

    /// Whether the timeline shows a visualization, or will once what it is
    /// made of is ready (hidden meanwhile, so no empty strip shows): the
    /// window's size counts its height from the start.
    pub(super) fn visualization_expected(&self, st: &PlaybackState, settings: &Settings, fullscreen: bool) -> bool {
        self.available_visualization(st, settings, fullscreen) != TimelineVisualization::None
            || self.pending[usize::from(fullscreen)].get()
    }

    pub(super) fn has_previews(&self, st: &PlaybackState, settings: &Settings, fullscreen: bool) -> bool {
        self.available_visualization(st, settings, fullscreen) != TimelineVisualization::None
    }

    pub(super) fn age_barcode_display(&self) {
        self.barcode_display.borrow_mut().age();
    }

    pub(super) fn take_retired_barcode_images(&self) -> Vec<ImageId> {
        let mut retired = std::mem::take(&mut self.barcode_display.borrow_mut().retired);
        retired.append(&mut self.fading_display.borrow_mut().retired);
        retired.extend(self.partial_barcode.take_retired());
        retired
    }

    fn barcode_for(&self, mode: TimelineVisualization) -> Option<(Arc<Barcode>, bool)> {
        self.source_barcode.image_for(mode).map(|barcode| (barcode, true)).or_else(|| {
            self.barcodes.iter().find(|(existing, _)| *existing == mode).map(|(_, barcode)| (barcode.clone(), false))
        })
    }

    pub(super) fn current_barcode(
        &self,
        mode: TimelineVisualization,
        state: &PlaybackState,
        settings: &Settings,
    ) -> Option<(Arc<Barcode>, bool)> {
        let request = Request::from_state(state, settings)?;
        (self.request.as_ref() == Some(&request)).then(|| self.barcode_for(mode)).flatten()
    }

    /// The timeline's visualization `mode` (`bitrate` draws that one). When
    /// it changes, whatever showed before fades out over it.
    pub(super) fn visualization(
        &self,
        mode: TimelineVisualization,
        duration: f64,
        height: f32,
        resizing: bool,
        barcode_bars: Option<super::theme::Theme>,
        bitrate: &dyn Fn() -> AnyElement,
    ) -> AnyElement {
        let fading = {
            let mut fade = self.mode_fade.borrow_mut();
            if let Some(last) = self.last_shown.replace(Some(mode))
                && last != mode
            {
                self.fading_display.borrow_mut().invalidate();
                *fade = (!share_parts(last, mode))
                    .then(|| (last, self.barcode_for(last).map(|(b, _)| b), std::time::Instant::now()));
            }
            if fade.as_ref().is_some_and(|(.., at)| at.elapsed() >= MODE_FADE) {
                *fade = None;
                self.fading_display.borrow_mut().invalidate();
            }
            fade.as_ref().map(|(m, b, at)| (*m, b.clone(), 1.0 - at.elapsed().as_secs_f32() / MODE_FADE.as_secs_f32()))
        };
        let current = self.mode_element(
            mode,
            self.barcode_for(mode).map(|(barcode, _)| barcode),
            duration,
            height,
            resizing,
            barcode_bars,
            (&self.bar_span, &self.barcode_display),
            bitrate,
        );
        let Some((old_mode, old, opacity)) = fading else { return current };
        let old = self.mode_element(
            old_mode,
            old,
            duration,
            height,
            resizing,
            barcode_bars,
            (&self.fading_bar_span, &self.fading_display),
            bitrate,
        );
        let layer = || div().absolute().top_0().left_0().w_full().h(px(height));
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(height))
            .child(layer().opacity(1.0 - opacity).child(current))
            .child(layer().opacity(opacity).child(old))
            .child(canvas(|_, _, _| (), |_, _, window, _| window.request_animation_frame()).absolute().size_full())
            .into_any_element()
    }

    /// No visualization is drawn: the next one shown fades from nothing.
    pub(super) fn not_shown(&self) {
        self.last_shown.set(None);
        if self.mode_fade.borrow_mut().take().is_some() {
            self.fading_display.borrow_mut().invalidate();
        }
    }

    /// One visualization; a barcode with `barcode`, drawn with `drawing`'s
    /// bars and picture.
    #[allow(clippy::too_many_arguments)]
    fn mode_element(
        &self,
        mode: TimelineVisualization,
        barcode: Option<Arc<Barcode>>,
        duration: f64,
        height: f32,
        resizing: bool,
        barcode_bars: Option<super::theme::Theme>,
        drawing: (&super::barcode::SharedBarSpan, &Rc<RefCell<BarcodeDisplay>>),
        bitrate: &dyn Fn() -> AnyElement,
    ) -> AnyElement {
        match mode {
            TimelineVisualization::Filmstrip => self.filmstrip(duration, height),
            TimelineVisualization::Waveform => self.waveform.element(height, 0.0, resizing),
            TimelineVisualization::FilmstripWaveform => div()
                .absolute()
                .size_full()
                .child(self.filmstrip(duration, height * 0.6))
                .child(self.waveform.element(height * 0.4, height * 0.6, resizing))
                .into_any_element(),
            TimelineVisualization::Bitrate => bitrate(),
            TimelineVisualization::None => div().into_any_element(),
            _ => barcode_element(barcode, mode, height, resizing, barcode_bars, drawing.0, drawing.1, 0),
        }
    }

    fn filmstrip(&self, duration: f64, filmstrip_height: f32) -> AnyElement {
        let strip = self.strip_count.clone();
        let look = self.timeline_look();
        let layer = || div().absolute().top_0().left_0().size_full();
        if let Some(cache) = &self.compressed {
            let cache = cache.clone();
            let display = self.adaptive_filmstrip.display.clone();
            let old_look = look.clone();
            let (source_width, source_height) = cache.dimensions();
            let count = strip.borrow_mut().places(source_width as f32 / source_height.max(1) as f32);
            // The pictures of the last layout, fading out over the new ones.
            let fading = display.borrow_mut().fading_opacity();
            let measure = strip.clone();
            let current = canvas(
                |_, _, _| (),
                move |clip, _, window, _| {
                    let width = f32::from(clip.size.width);
                    let height = f32::from(clip.size.height);
                    if measure.borrow_mut().measure(width, height) {
                        window.request_animation_frame();
                    }
                    let Some(count) = count.filter(|_| width > 0.0 && height > 0.0) else { return };
                    let cell = width / count as f32;
                    let physical_scale = window.scale_factor();
                    let target_width = (cell * physical_scale).ceil().clamp(1.0, source_width as f32) as u32;
                    let target_height = (height * physical_scale).ceil().clamp(1.0, source_height as f32) as u32;
                    let times: Vec<_> = cache.sample_times().collect();
                    let layout = filmstrip_layout(&times, duration, count, target_width, target_height);
                    let mut display = display.borrow_mut();
                    display.requested = Some(layout);
                    // Keep the previous layout visible while the replacement is decoded.
                    let Some(ready) = &display.ready else {
                        return;
                    };
                    paint_layout(window, clip, &ready.indices, &display.decoded, &look);
                },
            );
            let old_display = self.adaptive_filmstrip.display.clone();
            return div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h(px(filmstrip_height))
                .child(current.size_full())
                .when_some(fading, |d, opacity| {
                    d.child(
                        layer().opacity(opacity).child(
                            canvas(
                                |_, _, _| (),
                                move |clip, _, window, _| {
                                    let display = old_display.borrow();
                                    if let Some((layout, decoded, _)) = &display.fading {
                                        paint_layout(window, clip, &layout.indices, decoded, &old_look);
                                    }
                                    window.request_animation_frame();
                                },
                            )
                            .size_full(),
                        ),
                    )
                })
                .into_any_element();
        }
        let previews = self.previews.clone();
        let selection = self.filmstrip_selection.clone();
        let aspect = previews.first().map(|p| p.width as f32 / p.height.max(1) as f32);
        let (count, fading) = {
            let mut strip = strip.borrow_mut();
            (aspect.and_then(|a| strip.places(a)), strip.fading())
        };
        let measure = strip.clone();
        let old_previews = previews.clone();
        let old_look = look.clone();
        let current = canvas(
            |_, _, _| (),
            move |clip, _, window, _| {
                let width = f32::from(clip.size.width);
                let height = f32::from(clip.size.height);
                if measure.borrow_mut().measure(width, height) {
                    window.request_animation_frame();
                }
                let Some(count) = count.filter(|_| width > 0.0 && height > 0.0 && !previews.is_empty()) else {
                    return;
                };
                let mut selection = selection.borrow_mut();
                if selection.as_ref().is_none_or(|(n, d, _)| *n != count || *d != duration) {
                    *selection = Some((count, duration, strip_indices(&previews, count, duration)));
                }
                let Some((_, _, indices)) = selection.as_ref() else {
                    return;
                };
                paint_previews(window, clip, indices, &previews, &look);
            },
        );
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(filmstrip_height))
            .child(current.size_full())
            .when_some(fading, |d, (old, opacity)| {
                d.child(
                    layer().opacity(opacity).child(
                        canvas(
                            |_, _, _| (),
                            move |clip, _, window, _| {
                                let indices = strip_indices(&old_previews, old, duration);
                                paint_previews(window, clip, &indices, &old_previews, &old_look);
                                window.request_animation_frame();
                            },
                        )
                        .size_full(),
                    ),
                )
            })
            .into_any_element()
    }

    /// The filmstrip while its pictures are being made (each place filled
    /// once its picture is certain), at `opacity` lowered meanwhile.
    pub(super) fn partial_filmstrip(
        &self,
        mode: TimelineVisualization,
        duration: f64,
        height: f32,
        opacity: f32,
        barcode_bars: Option<super::theme::Theme>,
        window: &gpui::Window,
    ) -> Option<AnyElement> {
        // A barcode made so far shows also after the samples are done, until
        // the finished one is there.
        if self.partial_barcode.mode == Some(mode) && self.barcode_for(mode).is_none() {
            return self.partial_barcode.element(duration, height, opacity, barcode_bars, window);
        }
        self.worker.as_ref()?;
        let height = match mode {
            TimelineVisualization::Filmstrip => height,
            TimelineVisualization::FilmstripWaveform => height * 0.6,
            _ => return None,
        };
        // On the CPU the partial strip's pictures are colored as they come.
        let look = self.timeline_look().filter(|_| crate::engine::gpu_looks());
        Some(self.partial.element(duration, height, opacity, &self.strip_count, window, look))
    }

    /// Whether a barcode made so far of `mode` is shown while the finished
    /// one is still to come (after its samples are done).
    pub(super) fn holds_partial_barcode(&self, mode: TimelineVisualization) -> bool {
        self.partial_barcode.mode == Some(mode)
            && self.partial_barcode.columns.iter().any(|c| !c.is_empty())
            && self.barcode_for(mode).is_none()
    }

    /// Whether the filmstrip's pictures are being made now (not read from
    /// the cache).
    pub(super) fn generating_now(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.generating.load(Ordering::Relaxed) && !w.cancel.load(Ordering::Relaxed))
    }

    /// The share of its opacity the timeline's strip has: lower while its
    /// pictures were made, then, a moment after they are all there (the
    /// wheel gone), fading up to all of it.
    pub(super) fn finished_fade(&self, window: &gpui::Window) -> f32 {
        let Some(at) = self.generation_finished.get() else { return 1.0 };
        let t = (at.elapsed().saturating_sub(FINISHED_PAUSE)).as_secs_f32() / FINISHED_FADE.as_secs_f32();
        if t >= 1.0 {
            self.generation_finished.set(None);
            return 1.0;
        }
        window.request_animation_frame();
        GENERATING_OPACITY + (1.0 - GENERATING_OPACITY) * t
    }

    /// Whether the timeline has its samples of `path` (read or made).
    pub(super) fn has_samples_of(&self, path: &std::path::Path) -> bool {
        self.request.as_ref().is_some_and(|request| request.path.as_path() == path)
            && (!self.previews.is_empty() || self.compressed.is_some())
    }

    pub(super) fn has_playlist_samples(&self, path: &std::path::Path, spec: ThumbnailSpec) -> bool {
        self.request.as_ref().is_some_and(|request| request.path.as_path() == path && request.spec == spec)
            && (!self.previews.is_empty() || self.compressed.is_some())
    }

    pub(super) fn scrub_playlist(&self, path: &std::path::Path, spec: ThumbnailSpec, time: f64) -> Option<Preview> {
        if !self.has_playlist_samples(path, spec) {
            return None;
        }
        if self.compressed.is_some() {
            return self.adaptive_hover.preview(time);
        }
        self.for_playlist(path, spec, time).cloned()
    }

    pub(super) fn prepare_chapters(&self, st: &PlaybackState, settings: &Settings) {
        if !settings.chapter_thumbnails || self.request != Request::from_state(st, settings) {
            return;
        }
        let (Some(cache), Some(media)) = (&self.compressed, &st.media) else { return };
        let times = &self.adaptive_hover.times;
        let mut indices: Vec<_> =
            media.chapters.iter().filter_map(|c| chapter_sample_index(times, c.start, c.end, |time| *time)).collect();
        indices.sort_unstable();
        indices.dedup();
        let (width, height) = cache.dimensions();
        // Chapter menu images are small display rasters, not scrubbing images.
        let bytes = u64::from(width) * u64::from(height) * 4 * indices.len().max(1) as u64;
        let scale = (176.0 / f64::from(width))
            .min(100.0 / f64::from(height))
            .min((ADAPTIVE_FILMSTRIP_BYTES as f64 / bytes as f64).sqrt())
            .min(1.0);
        let layout = FilmstripLayout {
            indices,
            width: (f64::from(width) * scale).floor().max(1.0) as u32,
            height: (f64::from(height) * scale).floor().max(1.0) as u32,
        };
        self.adaptive_chapters.display.borrow_mut().requested = Some(layout);
    }

    pub(super) fn chapter_has_sample(&self, st: &PlaybackState, settings: &Settings, start: f64, end: f64) -> bool {
        if !settings.timeline_thumbnails
            || !settings.chapter_thumbnails
            || self.request != Request::from_state(st, settings)
        {
            return false;
        }
        if self.compressed.is_some() {
            chapter_sample_index(&self.adaptive_hover.times, start, end, |time| *time).is_some()
        } else {
            self.for_chapter(st, settings, start, end).is_some()
        }
    }

    pub(super) fn chapter_preview(
        &self,
        st: &PlaybackState,
        settings: &Settings,
        start: f64,
        end: f64,
    ) -> Option<Preview> {
        if !settings.timeline_thumbnails
            || !settings.chapter_thumbnails
            || self.request != Request::from_state(st, settings)
        {
            return None;
        }
        if self.compressed.is_some() {
            let index = chapter_sample_index(&self.adaptive_hover.times, start, end, |time| *time)?;
            return self
                .adaptive_chapters
                .display
                .borrow()
                .decoded
                .iter()
                .find(|(i, _)| *i == index)
                .map(|(_, p)| p.clone());
        }
        self.for_chapter(st, settings, start, end).cloned()
    }

    pub(super) fn nearest_sample_time(&self, st: &PlaybackState, settings: &Settings, time: f64) -> Option<f64> {
        if !settings.timeline_thumbnails || self.request != Request::from_state(st, settings) {
            return None;
        }
        if self.compressed.is_some() {
            let times = &self.adaptive_hover.times;
            return nearest_sorted_index(times, time, |t| *t).map(|i| times[i]);
        }
        self.nearest_sample(st, settings, time).map(|p| p.time)
    }

    pub(super) fn for_playlist(&self, path: &std::path::Path, spec: ThumbnailSpec, time: f64) -> Option<&Preview> {
        let request = self.request.as_ref()?;
        if request.path.as_path() != path || request.spec != spec {
            return None;
        }
        nearest_sorted_index(self.previews.as_slice(), time, |preview| preview.time).map(|index| &self.previews[index])
    }

    pub(super) fn for_chapter(
        &self,
        st: &PlaybackState,
        settings: &Settings,
        start: f64,
        end: f64,
    ) -> Option<&Preview> {
        if !settings.timeline_thumbnails
            || !settings.chapter_thumbnails
            || self.request != Request::from_state(st, settings)
        {
            return None;
        }
        let target = start + (end - start) * 0.25;
        self.previews
            .iter()
            .filter(|p| p.time >= start && p.time < end)
            .min_by(|a, b| (a.time - target).abs().total_cmp(&(b.time - target).abs()))
    }

    pub(super) fn nearest(
        &self,
        st: &PlaybackState,
        settings: &Settings,
        time: f64,
        fullscreen: bool,
    ) -> Option<Preview> {
        if !settings.timeline_hover_enabled(fullscreen) {
            return None;
        }
        if !settings.timeline_thumbnails || self.request != Request::from_state(st, settings) {
            return None;
        }
        if self.compressed.is_some() {
            return self.adaptive_hover.preview(time);
        }
        self.nearest_sample(st, settings, time).cloned()
    }

    pub(super) fn nearest_sample(&self, st: &PlaybackState, settings: &Settings, time: f64) -> Option<&Preview> {
        // Do not show the previous file's preview before the next UI tick.
        if !settings.timeline_thumbnails || self.request != Request::from_state(st, settings) {
            return None;
        }
        nearest_sorted_index(self.previews.as_slice(), time, |preview| preview.time).map(|index| &self.previews[index])
    }
}

pub(super) fn filmstrip_height(
    settings: &Settings,
    window: &gpui::Window,
    cx: &mut gpui::Context<super::player::PlayerView>,
) -> f32 {
    match filmstrip_ramp(settings, window, cx) {
        Some(r) => r.height_at(f32::from(window.viewport_size().width)),
        None => settings.visualization_height(window.is_fullscreen()) as f32,
    }
}

/// How the filmstrip's height follows the window's width ("Adapt height to
/// window width"): lowest up to a quarter of the screen's width, highest
/// from three quarters on, in between in proportion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FilmstripRamp {
    pub min: f32,
    pub max: f32,
    pub from: f32,
    pub to: f32,
}

impl FilmstripRamp {
    pub fn height_at(&self, width: f32) -> f32 {
        self.min + (self.max - self.min) * ((width - self.from) / (self.to - self.from)).clamp(0.0, 1.0)
    }
}

/// The filmstrip's ramp, where its height follows the window's width.
pub(super) fn filmstrip_ramp(settings: &Settings, window: &gpui::Window, cx: &gpui::App) -> Option<FilmstripRamp> {
    if !settings.timeline_adaptive || window.is_fullscreen() {
        return None;
    }
    let max = settings.visualization_height(false) as f32;
    let min = settings.timeline_filmstrip_min_height.clamp(12, max as u32) as f32;
    let display = window.display(cx).or_else(|| cx.primary_display())?;
    let width = f32::from(display.bounds().size.width);
    (width > 0.0).then_some(FilmstripRamp { min, max, from: width * 0.25, to: width * 0.75 })
}

const HOVER_PREVIEW_DETAIL_HEIGHT: f32 = 18.0;

// Reserve frame padding and the captions below the image before sizing it.
pub(super) fn hover_preview_dimensions(
    settings: ThumbnailDisplaySettings,
    image: (u32, u32),
    available: (f32, f32),
    detail: bool,
) -> Option<(f32, f32)> {
    let caption_height = if detail { 32.0 + HOVER_PREVIEW_DETAIL_HEIGHT } else { 32.0 };
    settings.fitted_dimensions(image, (available.0 - 4.0, available.1 - caption_height))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn hover_preview(
    fraction: f32,
    preview: &Preview,
    dimensions: (f32, f32),
    background: Hsla,
    extra: f32,
    label: String,
    detail: Option<&str>,
    look: TimelineLook,
) -> AnyElement {
    let image = preview.image.clone();
    let transparent = preview.transparent;
    let (w, h) = dimensions;
    div()
        .absolute()
        .bottom(px(22. + extra))
        .left(relative(fraction))
        .ml(px(-(w + 4.) * fraction))
        .p(px(2.))
        .w(px(w + 4.))
        .flex()
        .flex_col()
        .items_center()
        .bg(background)
        .rounded(px(4.))
        .child(
            canvas(
                |bounds, _, _| bounds,
                move |bounds, _, window, _| {
                    draw_picture(window, bounds, &image, &look, transparent);
                },
            )
            .w(px(w))
            .h(px(h)),
        )
        .child(
            div()
                .w_full()
                .h(px(24.))
                .px_1()
                .py(px(3.))
                .truncate()
                .text_center()
                .text_size(px(12.))
                .text_color(gpui::white())
                .child(label),
        )
        .when_some(detail, |frame, detail| {
            frame.child(
                div()
                    .w_full()
                    .h(px(HOVER_PREVIEW_DETAIL_HEIGHT))
                    .px_1()
                    .truncate()
                    .text_center()
                    .text_size(px(11.))
                    .text_color(gpui::white())
                    .child(detail.to_owned()),
            )
        })
        .into_any_element()
}

/// How often the cameras' folders' rolling cache is looked after.
const MAINTAIN_CAMERAS_EVERY: std::time::Duration = std::time::Duration::from_secs(3600);

/// The cache's rules from the settings, with the surveillance cameras'
/// folders' rolling cache (`engine::rolling_cache`).
fn cache_policy(settings: &Settings) -> Policy {
    let roots = super::camera_folders::camera_roots();
    let cameras = (!roots.is_empty()).then(|| crate::engine::rolling_cache::CameraRule {
        roots,
        deleted_days: settings.surveillance_deleted_cache_days,
        own: settings
            .surveillance_cache_own
            .then_some((settings.surveillance_cache_days, settings.surveillance_cache_mb)),
        metadata: Some(crate::settings::cache_root().join("metadata")),
    });
    Policy {
        directory: settings.thumbnail_cache_dir(),
        days: settings.thumbnail_cache_days,
        mb: settings.thumbnail_cache_mb,
        sync_days: settings.sync_cache_days,
        cameras,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_hover_display_fits_image_and_caption() {
        let settings = ThumbnailDisplaySettings::default();
        for image in [(160, 90), (640, 360)] {
            assert_eq!(hover_preview_dimensions(settings, image, (800.0, 500.0), false), Some((240.0, 135.0)));
        }
        assert_eq!(hover_preview_dimensions(settings, (640, 360), (164.0, 500.0), false), Some((160.0, 90.0)));
        assert_eq!(hover_preview_dimensions(settings, (640, 360), (800.0, 122.0), false), Some((160.0, 90.0)));
        assert_eq!(hover_preview_dimensions(settings, (640, 360), (800.0, 140.0), true), Some((160.0, 90.0)));
        assert_eq!(hover_preview_dimensions(settings, (640, 360), (800.0, 32.0), false), None);
    }

    #[test]
    fn barcode_display_retires_only_after_idle_renders() {
        let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(image::RgbaImage::new(1, 1))]));
        let id = image.id;
        let mut display = BarcodeDisplay {
            image: Some((TimelineVisualization::BarcodeAverage, 1, 1, 0, image)),
            ..Default::default()
        };
        for _ in 0..119 {
            display.age();
        }
        assert!(display.image.is_some());
        display.painted = true;
        display.age();
        assert_eq!(display.idle_renders, 0);
        for _ in 0..120 {
            display.age();
        }
        assert!(display.image.is_none());
        assert_eq!(display.retired, vec![id]);
        display.age();
        assert_eq!(display.retired.len(), 1);
    }

    #[test]
    fn adaptive_filmstrip_layout_bounds_memory_and_preserves_order() {
        let times: Vec<_> = (0..960).map(|i| i as f64).collect();
        let layout = filmstrip_layout(&times, 960.0, 1024, 640, 360);
        assert_eq!(layout.indices.len(), 1024);
        assert!(layout.indices.windows(2).all(|p| p[0] <= p[1]));
        let unique = layout.indices.windows(2).filter(|p| p[0] != p[1]).count() + 1;
        assert!(u64::from(layout.width) * u64::from(layout.height) * 4 * unique as u64 <= ADAPTIVE_FILMSTRIP_BYTES);
        let small = filmstrip_layout(&times, 960.0, 12, 240, 135);
        assert_eq!((small.width, small.height), (240, 135));
    }

    #[test]
    fn adaptive_chapter_selection_respects_boundaries() {
        let times = [0.0, 1.0, 2.0, 4.0, 8.0];
        assert_eq!(chapter_sample_index(&times, 1.0, 4.0, |t| *t), Some(2));
        assert_eq!(chapter_sample_index(&times, 2.1, 4.0, |t| *t), None);
        assert_eq!(chapter_sample_index(&times, 4.0, 8.0, |t| *t), Some(3));
        assert_eq!(chapter_sample_index(&times, 8.0, 8.0, |t| *t), None);
        assert_eq!(chapter_sample_index(&times, f64::NAN, 8.0, |t| *t), None);
        assert_eq!(chapter_sample_index(&times, 0.0, 4.0, |t| *t), Some(1));
    }

    #[test]
    fn adaptive_hover_prioritizes_target_and_bounds_neighbors() {
        assert_eq!(hover_decode_order(4, 10), vec![4, 3, 5, 2, 6]);
        assert_eq!(hover_decode_order(0, 3), vec![0, 1, 2]);
        assert_eq!(hover_decode_order(2, 3), vec![2, 1, 0]);
        assert!(hover_decode_order(3, 3).is_empty());
        let hover = AdaptiveHover { times: vec![0.0, 1.0, 2.0], ..Default::default() };
        assert!(hover.preview(0.1).is_none());
        assert_eq!(hover.requested.get(), Some(0));
        assert!(hover.preview(1.9).is_none());
        assert_eq!(hover.requested.get(), Some(2));
    }

    #[test]
    fn filmstrip_keeps_its_places_while_they_stay_near_their_pictures_width() {
        let mut strip = StripCount::default();
        assert_eq!(strip.places(16.0 / 9.0), None, "nothing painted yet");
        // 1000 px at 50 px high: places of 88.9 px, 11.25 of them.
        strip.measure(1000.0, 50.0);
        assert_eq!(strip.places(16.0 / 9.0), Some(11));
        assert!(strip.fading().is_none());
        // A little narrower or wider: the same 11, stretched.
        strip.measure(960.0, 50.0);
        assert_eq!(strip.places(16.0 / 9.0), Some(11));
        strip.measure(1080.0, 52.0);
        assert_eq!(strip.places(16.0 / 9.0), Some(11));
        assert!(strip.fading().is_none());
        // Much narrower: fewer places, the old ones fading out.
        strip.measure(700.0, 50.0);
        assert_eq!(strip.places(16.0 / 9.0), Some(8));
        let (old, opacity) = strip.fading().unwrap();
        assert_eq!(old, 11);
        assert!(opacity > 0.5);
    }

    #[test]
    fn partial_filmstrip_shows_only_the_pictures_the_finished_one_will() {
        use crate::engine::thumbnails::PartialSamples;
        // Uneven times, as keyframes give them.
        let mut times = Vec::new();
        let mut t = 0.3;
        for i in 0..40 {
            t += 0.7 + (i * 37 % 11) as f64 * 0.31;
            times.push(t);
        }
        let duration = t + 1.0;
        let sample = |t: f64| (t, std::sync::Arc::<[u8]>::from(&[][..]));
        for count in [1, 7, 23, 64, 200] {
            let finished: Vec<_> = (0..count)
                .map(|i| super::nearest_sorted_index(&times, (i as f64 + 0.5) / count as f64 * duration, |t| *t))
                .collect();
            let mut shown_before = 0;
            for made in 0..=times.len() {
                let partial = PartialSamples {
                    version: 0,
                    current: times[..made].iter().map(|&t| sample(t)).collect(),
                    previous: Vec::new(),
                };
                let cells = super::partial_cells(&partial, count, duration);
                let shown = cells.iter().filter(|c| c.is_some()).count();
                assert!(shown >= shown_before, "a place shown went empty");
                shown_before = shown;
                for (cell, want) in cells.iter().zip(&finished) {
                    if let Some((previous, i)) = cell {
                        assert!(!previous);
                        assert_eq!(Some(*i), *want, "count {count}, made {made}");
                    }
                }
            }
        }
    }

    #[test]
    fn timeline_nearest_sample_matches_linear_selection() {
        let times = [0.0_f64, 0.25, 2.0, 7.5, 10.0, 90.0];
        for step in -10..=1000 {
            let target = f64::from(step) / 10.0;
            let expected = times
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| (**a - target).abs().total_cmp(&(**b - target).abs()))
                .map(|(index, _)| index);
            assert_eq!(nearest_sorted_index(&times, target, |time| *time), expected);
        }
        assert_eq!(nearest_sorted_index(&times, 1.125, |time| *time), Some(1));
        assert_eq!(nearest_sorted_index(&times, f64::NAN, |time| *time), None);
        assert_eq!(nearest_sorted_index(&[] as &[f64], 0.0, |time| *time), None);
        assert_eq!(nearest_sorted_index(&[2.0], 5.0, |time| *time), Some(0));
    }

    #[test]
    fn visualization_transition_keeps_previous_until_ready_or_failed() {
        use TimelineVisualization::{BarcodeAverage, Filmstrip, FilmstripWaveform, None};
        assert_eq!(display_during_transition(None, Filmstrip, true), Filmstrip);
        assert_eq!(display_during_transition(BarcodeAverage, Filmstrip, false), BarcodeAverage);
        assert_eq!(display_during_transition(None, Filmstrip, false), None);
        assert_eq!(display_during_transition(None, None, true), None);
        assert_eq!(display_during_transition(Filmstrip, BarcodeAverage, true), BarcodeAverage);
        assert_eq!(display_during_transition(FilmstripWaveform, BarcodeAverage, false), FilmstripWaveform);
    }

    #[test]
    fn source_barcode_display_discards_stale_results() {
        let mode = TimelineVisualization::BarcodeAverage;
        let request = SourceBarcodeRequest {
            path: PathBuf::from("old.mp4"),
            stream: 0,
            directory: PathBuf::from("cache"),
            mode,
            recipe: Default::default(),
            frame_sampling: FrameSampling::Fast,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut display =
            SourceBarcodeDisplay { request: Some(request.clone()), receiver: Some(rx), attempted: true, image: None };
        tx.send(Some(Barcode { image: image::RgbaImage::new(1, 1), analysis: None })).unwrap();
        assert!(display.update(Some(request)));
        assert!(display.image_for(mode).is_some());
        assert!(display.image_for(TimelineVisualization::Luma).is_none());
        let (stale_tx, stale_rx) = std::sync::mpsc::channel();
        display.receiver = Some(stale_rx);
        assert!(display.update(None));
        assert!(display.image_for(mode).is_none());
        assert!(stale_tx.send(Some(Barcode { image: image::RgbaImage::new(1, 1), analysis: None })).is_err());
    }

    #[test]
    fn disconnected_barcode_worker_is_not_retried_until_reselection() {
        let mode = TimelineVisualization::BarcodeAverage;
        let mut settings = Settings::default();
        settings.set_timeline_visualization(false, mode);
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        let mut timeline = TimelineThumbnails {
            barcode_worker: Some((mode, Arc::new(AtomicBool::new(false)), rx, false)),
            barcode_requested: Some(mode),
            ..Default::default()
        };
        assert!(timeline.update_barcodes(&settings, 10.0, false));
        assert!(timeline.barcode_failed.contains(&mode));
        assert!(!timeline.update_barcodes(&settings, 10.0, false));
        assert!(timeline.barcode_failed.contains(&mode));
        settings.set_timeline_visualization(false, TimelineVisualization::Filmstrip);
        timeline.update_barcodes(&settings, 10.0, false);
        settings.set_timeline_visualization(false, mode);
        timeline.update_barcodes(&settings, 10.0, false);
        assert!(!timeline.barcode_failed.contains(&mode));
    }

    #[test]
    fn timeline_playlist_identity_includes_resolution() {
        let spec = ThumbnailSpec::standard(0, 20);
        let request = Request {
            policy: ThumbnailPolicy::default(),
            path: "movie.mp4".into(),
            spec,
            directory: "cache".into(),
            decoded_budget: 256 * 1024 * 1024,
        };
        let mut timeline = TimelineThumbnails { request: Some(request.clone()), ..Default::default() };
        Arc::make_mut(&mut timeline.previews)
            .push(Preview::from_bgra(Thumbnail { time: 1.0, image: image::RgbaImage::new(1, 1) }));
        assert!(timeline.has_playlist_samples(&request.path, spec));
        assert!(timeline.for_playlist(&request.path, spec, 1.0).is_some());
        let other = ThumbnailSpec { width: 640, height: 360, ..spec };
        assert!(!timeline.has_playlist_samples(&request.path, other));
        assert!(timeline.scrub_playlist(&request.path, other, 1.0).is_none());
        assert!(timeline.for_playlist(&request.path, other, 1.0).is_none());
    }

    #[test]
    fn background_tasks_timeline_generation_not_cache_reads() {
        let (_tx, result) = std::sync::mpsc::channel();
        let mut worker = Worker {
            control: Arc::new(TaskControl::default()),
            task_id: None,
            request: Request {
                policy: ThumbnailPolicy::default(),
                path: "movie.mp4".into(),
                spec: ThumbnailSpec::standard(0, 20),
                directory: "cache".into(),
                decoded_budget: 256 * 1024 * 1024,
            },
            may_generate: true,
            cancel: Arc::new(AtomicBool::new(false)),
            generating: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(GenerationProgress::new(20)),
            result,
        };
        let mut registry = TaskRegistry::default();
        worker.sync_task(&mut registry);
        assert_eq!(registry.snapshots().count(), 0);
        worker.generating.store(true, Ordering::Relaxed);
        worker.sync_task(&mut registry);
        worker.sync_task(&mut registry);
        assert_eq!(registry.snapshots().count(), 1);
        assert_eq!(registry.snapshots().next().unwrap().state, TaskState::Running);
        worker.cancel.store(true, Ordering::Relaxed);
        worker.control.cancel();
        worker.sync_task(&mut registry);
        assert_eq!(registry.snapshots().next().unwrap().state, TaskState::Cancelling);
        worker.finish_task(&mut registry, &Err(anyhow::anyhow!("cancelled")));
        assert_eq!(registry.snapshots().next().unwrap().state, TaskState::Cancelled);
    }

    #[test]
    fn background_tasks_timeline_user_cancel_keeps_attempted() {
        let request = Request {
            policy: ThumbnailPolicy::default(),
            path: "movie.mp4".into(),
            spec: ThumbnailSpec::standard(0, 20),
            directory: "cache".into(),
            decoded_budget: 256 * 1024 * 1024,
        };
        let (_tx, result) = std::sync::mpsc::channel();
        let mut registry = TaskRegistry::default();
        let mut worker = Worker {
            control: Arc::new(TaskControl::default()),
            task_id: None,
            request: request.clone(),
            may_generate: true,
            cancel: Arc::new(AtomicBool::new(false)),
            generating: Arc::new(AtomicBool::new(true)),
            progress: Arc::new(GenerationProgress::new(20)),
            result,
        };
        worker.sync_task(&mut registry);
        let id = worker.task_id.unwrap();
        let mut timeline =
            TimelineThumbnails { request: Some(request.clone()), worker: Some(worker), ..Default::default() };
        assert!(timeline.pause_generation_task(id, &mut registry));
        assert_eq!(registry.snapshots().next().unwrap().state, TaskState::Pausing);
        assert!(timeline.resume_generation_task(id, &mut registry));
        assert_eq!(registry.snapshots().next().unwrap().state, TaskState::Running);
        assert!(timeline.pause_generation_task(id, &mut registry));
        assert!(timeline.cancel_generation_task(id, &mut registry));
        assert_eq!(timeline.worker.as_ref().unwrap().control.status(), ControlStatus::Cancelled);
        assert!(timeline.attempted);
        assert!(timeline.busy_for(&request.path, Some(0)));
        assert!(!timeline.cancel_generation_task(id, &mut registry));
        assert_eq!(registry.snapshots().next().unwrap().state, TaskState::Cancelling);
    }

    #[test]
    fn background_tasks_timeline_deferred_generation_waits_without_repeated_reads() {
        let mut timeline = TimelineThumbnails { attempted: true, deferred_generation: true, ..Default::default() };
        for _ in 0..3 {
            timeline.retry_deferred_generation(true);
            assert!(timeline.attempted);
            assert!(timeline.deferred_generation);
        }
        timeline.retry_deferred_generation(false);
        assert!(!timeline.attempted);
        assert!(!timeline.deferred_generation);

        // A successful cache-only read needs no subsequent generation.
        timeline.attempted = true;
        timeline.deferred_generation = true;
        Arc::make_mut(&mut timeline.previews)
            .push(Preview::from_bgra(Thumbnail { time: 1.0, image: image::RgbaImage::new(1, 1) }));
        timeline.retry_deferred_generation(false);
        assert!(timeline.attempted);
        assert!(!timeline.deferred_generation);
    }

    #[test]
    fn cancelling_timeline_worker_keeps_its_media_reserved() {
        let request = Request {
            policy: ThumbnailPolicy::default(),
            path: "movie.mp4".into(),
            spec: ThumbnailSpec::standard(0, 20),
            directory: "cache".into(),
            decoded_budget: 256 * 1024 * 1024,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (_tx, result) = std::sync::mpsc::channel();
        let mut timeline = TimelineThumbnails {
            request: Some(request.clone()),
            worker: Some(Worker {
                control: Arc::new(TaskControl::default()),
                task_id: None,
                request: request.clone(),
                may_generate: false,
                cancel: cancel.clone(),
                generating: Arc::new(AtomicBool::new(true)),
                progress: Arc::new(GenerationProgress::new(20)),
                result,
            }),
            ..Default::default()
        };
        assert!(timeline.reset().is_empty());
        assert!(cancel.load(Ordering::Relaxed));
        assert!(timeline.busy_for(&request.path, Some(0)));
        assert!(!timeline.busy_for(&request.path, Some(1)));
        assert!(!timeline.generating());
    }
}
