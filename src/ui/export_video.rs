//! Exporting into a video file (a sequence, a file, an image sequence):
//! the dialog's choices, and the
//! queue of exports (one at a time, on a thread of its own, shown in
//! Background Tasks with its progress and Cancel).

use super::background_tasks::{TaskId, TaskInfo, TaskKind, TaskState};
use super::dialogs::Dialog;
use super::player::PlayerView;
use crate::engine::export::{AudioCodec, Container, ExportSpec, Quality, Usable, VideoCodec};
use gpui::{AnyElement, Context, IntoElement, ParentElement, StatefulInteractiveElement, Styled, Window, div, px};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// The export dialog's choices.
#[derive(Clone, Debug)]
pub(super) struct ExportDraft {
    pub codec: VideoCodec,
    /// The encoder's FFmpeg name.
    pub encoder: &'static str,
    pub container: Container,
    /// The sound's codec (one the container takes).
    pub audio: AudioCodec,
    pub ten_bit: bool,
    pub quality: Quality,
    /// Picture height (0: the source's size); the width follows the
    /// source's shape (a sequence: 16:9).
    pub height: u32,
    /// Keep transparency (codecs with alpha).
    pub alpha: bool,
    /// What transparency is laid over when it isn't kept.
    pub backdrop: crate::engine::Backdrop,
    /// The alpha channel also as a file of its own (a matte).
    pub matte: bool,
    /// The GPU upscaler for enlarged pictures (None: Lanczos).
    pub upscaler: Option<crate::engine::Upscaler>,
    /// What is exported.
    pub source: ExportSource,
    /// In–Out only (else everything recorded).
    pub in_out: bool,
    /// The rough cut's program (else as played: the chosen camera).
    pub program: bool,
    /// The codecs with encoders that work here, and those encoders.
    pub choices: Arc<Vec<(VideoCodec, Vec<Usable>)>>,
}

/// What an export takes its pictures and sound from.
#[derive(Clone, Debug)]
pub(super) enum ExportSource {
    /// The sequence open.
    Sequence,
    /// The file playing (an image sequence's .otio too): its length,
    /// frame rate, picture size and shape, and whether it has sound.
    /// `alpha`: its pictures can be transparent.
    File { path: PathBuf, duration: f64, fps: f64, size: (u32, u32), aspect: f64, sound: bool, alpha: bool },
}

impl ExportDraft {
    fn encoders(&self) -> &[Usable] {
        self.choices.iter().find(|(c, _)| *c == self.codec).map_or(&[], |(_, e)| e)
    }

    fn usable(&self) -> Option<Usable> {
        self.encoders().iter().copied().find(|e| e.name == self.encoder)
    }

    /// Switched to `codec`: its first encoder (the GPU's) unless the one
    /// chosen before is its, and a container it goes in.
    fn set_codec(&mut self, codec: VideoCodec, remembered: Option<&str>) {
        self.codec = codec;
        let encoders = self.encoders();
        self.encoder = encoders.iter().find(|e| Some(e.name) == remembered).or(encoders.first()).map_or("", |e| e.name);
        if !codec.containers().contains(&self.container) {
            self.container = codec.containers()[0];
        }
        self.fit_audio(None);
    }

    /// The sound's codec for the container: `wanted` (the one chosen
    /// before) when it takes it, else the one there now, else its usual.
    fn fit_audio(&mut self, wanted: Option<AudioCodec>) {
        let available = AudioCodec::available(self.container);
        self.audio = wanted
            .filter(|a| available.contains(a))
            .or_else(|| available.contains(&self.audio).then_some(self.audio))
            .unwrap_or_else(|| AudioCodec::default_for(self.container));
    }

    /// 10-bit, when chosen and the codec and encoder can.
    fn ten_bit_on(&self) -> bool {
        self.ten_bit && self.codec.ten_bit_choice() && self.usable().is_some_and(|e| e.ten_bit)
    }
}

pub(super) const HEIGHTS: [u32; 3] = [2160, 1080, 720];

/// The output's size: `height` (0: the source's) at the source's shape.
fn output_size(height: u32, source: &ExportSource) -> (u32, u32) {
    let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(16);
    match source {
        ExportSource::Sequence => {
            let h = if height == 0 { 1080 } else { height };
            (even(f64::from(h) * 16.0 / 9.0), h)
        }
        ExportSource::File { size, aspect, .. } => {
            let h = if height == 0 { size.1 } else { height };
            (even(f64::from(h) * aspect), even(f64::from(h)))
        }
    }
}

struct Queued {
    id: TaskId,
    spec: ExportSpec,
}

struct Running {
    id: TaskId,
    out: PathBuf,
    stop: Arc<AtomicBool>,
    /// Thousandths done.
    progress: Arc<AtomicU32>,
    result: Arc<parking_lot::Mutex<Option<Result<(), String>>>>,
}

#[derive(Default)]
pub(super) struct ExportQueue {
    waiting: VecDeque<Queued>,
    running: Option<Running>,
    /// The running one's spec, kept on disk with the waiting ones.
    running_spec: Option<ExportSpec>,
    /// This run's file of the queue on disk (made at the first export).
    store: Option<ExportStore>,
    /// Exports from earlier runs looked for.
    recovered: bool,
    /// Quitting: what is on disk stays as it was, to carry on next time.
    quitting: bool,
}

/// The export queue on disk: `<data>/exports/<id>.json`, one a running NAVP,
/// held open and locked while it runs. A NAVP starting takes over files no
/// one holds (a run that ended with exports left, or crashed) and carries
/// on with them; the one running then starts again from its beginning.
pub(super) struct ExportStore {
    file: std::fs::File,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredQueue {
    version: u32,
    exports: Vec<ExportSpec>,
}

const STORED_VERSION: u32 = 1;

fn exports_dir() -> PathBuf {
    crate::data_dir::data_dir().join("exports")
}

impl ExportStore {
    fn create() -> std::io::Result<Self> {
        let dir = exports_dir();
        std::fs::create_dir_all(&dir)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.join(format!("{}.json", uuid::Uuid::new_v4())))?;
        file.try_lock().map_err(|e| std::io::Error::other(format!("export queue lock: {e}")))?;
        Ok(Self { file })
    }

    /// Writes `exports` in place (the lock is on this file).
    fn save(&mut self, exports: &[&ExportSpec]) -> std::io::Result<()> {
        use std::io::{Seek, Write};
        let bytes = serde_json::to_vec(&serde_json::json!({ "version": STORED_VERSION, "exports": exports }))?;
        self.file.set_len(0)?;
        self.file.seek(std::io::SeekFrom::Start(0))?;
        self.file.write_all(&bytes)?;
        self.file.sync_data()
    }

    /// The exports of files no running NAVP holds, taken over: each is
    /// emptied while locked, then deleted.
    fn take_abandoned() -> Vec<ExportSpec> {
        use std::io::Read;
        let Ok(entries) = std::fs::read_dir(exports_dir()) else { return Vec::new() };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(&path) else { continue };
            // Held: another NAVP's queue (ours too, which isn't made yet).
            if file.try_lock().is_err() {
                continue;
            }
            let mut bytes = Vec::new();
            let _ = (&file).take(16 << 20).read_to_end(&mut bytes);
            if !bytes.is_empty() {
                match serde_json::from_slice::<StoredQueue>(&bytes) {
                    Ok(q) if q.version == STORED_VERSION => found.extend(q.exports),
                    Ok(_) => log::warn!("export queue {}: another version", path.display()),
                    Err(e) => log::warn!("export queue {}: {e}", path.display()),
                }
            }
            let _ = file.set_len(0);
            drop(file);
            let _ = std::fs::remove_file(&path);
        }
        found
    }
}

/// A frame rate as the fraction encoders want (29.97 as 30000/1001).
fn rate_fraction(fps: f64) -> (i32, i32) {
    let fps = if fps.is_finite() && fps > 1.0 { fps } else { 25.0 };
    let whole = fps.round();
    if (fps - whole).abs() < 0.001 {
        return (whole as i32, 1);
    }
    let ntsc = (fps * 1.001).round();
    if (fps - ntsc / 1.001).abs() < 0.002 {
        return (ntsc as i32 * 1000, 1001);
    }
    ((fps * 1000.0).round() as i32, 1000)
}

impl PlayerView {
    pub(super) fn open_export_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = if self.sequence.is_some() {
            ExportSource::Sequence
        } else {
            let file = self.player.with_state(|s| {
                let Some(crate::engine::MediaSource::File(path)) = s.source.clone() else { return None };
                let media = s.media.as_ref().filter(|m| m.has_video())?;
                let video = s.video.as_ref().filter(|v| v.width > 0 && v.height > 0)?;
                let aspect = if video.display_aspect > 0.0 {
                    video.display_aspect
                } else {
                    f64::from(video.width) / f64::from(video.height)
                };
                Some(ExportSource::File {
                    path,
                    duration: media.duration,
                    fps: video.fps,
                    size: (video.width as u32, video.height as u32),
                    aspect,
                    sound: media.tracks_of(crate::engine::TrackKind::Audio).next().is_some(),
                    alpha: crate::engine::alpha::named_has_alpha(&video.pix_fmt),
                })
            });
            match file {
                Some(file) => file,
                None => {
                    self.osd("Export Video works on a sequence or a video file", cx);
                    return;
                }
            }
        };
        // Which encoders work is found out once (opening each GPU's),
        // off the UI thread.
        let task = cx.background_executor().spawn(async {
            VideoCodec::ALL.into_iter().map(|c| (c, c.usable())).filter(|(_, e)| !e.is_empty()).collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let choices = task.await;
            let _ = this.update_in(cx, |v, window, cx| v.show_export_dialog(choices, source, window, cx));
        })
        .detach();
    }

    fn show_export_dialog(
        &mut self,
        choices: Vec<(VideoCodec, Vec<Usable>)>,
        source: ExportSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let program = match (&source, self.sequence.as_ref()) {
            (ExportSource::Sequence, Some(seq)) => !seq.program.cuts.is_empty(),
            (ExportSource::Sequence, None) => return,
            _ => false,
        };
        let Some(&(first, _)) = choices.first() else {
            self.osd("This FFmpeg has no video encoder to export with", cx);
            return;
        };
        let settings = &self.settings;
        let codec = settings.export_codec.filter(|c| choices.iter().any(|(k, _)| k == c)).unwrap_or(first);
        let mut draft = ExportDraft {
            codec,
            encoder: "",
            container: settings.export_container.unwrap_or(Container::Mp4),
            audio: AudioCodec::Aac,
            ten_bit: settings.export_ten_bit,
            quality: settings.export_quality,
            height: match settings.export_height {
                0 if matches!(source, ExportSource::File { .. }) => 0,
                h if HEIGHTS.contains(&h) => h,
                _ => 1080,
            },
            alpha: settings.export_alpha,
            backdrop: settings.export_backdrop,
            matte: settings.export_matte,
            upscaler: settings.export_upscaler.filter(|_| crate::engine::gpu_upscaling_available()),
            source,
            in_out: matches!(self.in_out, (Some(i), Some(o)) if o > i),
            program,
            choices: Arc::new(choices),
        };
        draft.set_codec(codec, settings.export_encoder.as_deref());
        draft.fit_audio(settings.export_audio);
        self.export_draft = Some(draft);
        self.show_dialog(Dialog::ExportVideo, window, cx);
    }

    pub(super) fn export_video_dialog(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let Some(draft) = self.export_draft.clone() else {
            return self.modal("Export video", 560., div().into_any_element(), None, cx);
        };
        let label = |text: &str| div().w(px(110.)).text_size(px(13.)).text_color(t.text_dim).child(text.to_owned());
        let note = |text: String| div().text_size(px(12.)).text_color(t.text_dim).child(text);
        let row = || div().flex().items_center().gap_2();
        let mut codecs = row().child(label("Codec"));
        for (i, (codec, _)) in draft.choices.iter().enumerate() {
            let codec = *codec;
            codecs = codecs.child(self.text_button(
                ("export-codec", i),
                codec.label(),
                draft.codec == codec,
                move |this, _, _, cx| {
                    let remembered = this.settings.export_encoder.clone();
                    if let Some(d) = this.export_draft.as_mut() {
                        d.set_codec(codec, remembered.as_deref());
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        let mut encoders = row().child(label("Encoder"));
        for (i, encoder) in draft.encoders().iter().enumerate() {
            let name = encoder.name;
            encoders = encoders.child(self.text_button(
                ("export-encoder", i),
                encoder.label,
                draft.encoder == name,
                move |this, _, _, cx| {
                    if let Some(d) = this.export_draft.as_mut() {
                        d.encoder = name;
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        let mut containers = row().child(label("Container"));
        for (i, container) in draft.codec.containers().iter().copied().enumerate() {
            containers = containers.child(self.text_button(
                ("export-container", i),
                container.label(),
                draft.container == container,
                move |this, _, _, cx| {
                    let remembered = this.settings.export_audio;
                    if let Some(d) = this.export_draft.as_mut() {
                        d.container = container;
                        d.fit_audio(remembered);
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        let mut audio = row().child(label("Audio"));
        for (i, codec) in AudioCodec::available(draft.container).into_iter().enumerate() {
            audio = audio.child(
                self.text_button(
                    ("export-audio", i),
                    codec.label(),
                    draft.audio == codec,
                    move |this, _, _, cx| {
                        if let Some(d) = this.export_draft.as_mut() {
                            d.audio = codec;
                        }
                        cx.notify();
                    },
                    cx,
                )
                .tooltip(super::widgets::tooltip(codec.hint(), t)),
            );
        }
        let mut quality = row().child(label("Quality"));
        let levels = if draft.codec.has_quality() { &Quality::ALL[..] } else { &[] };
        if !draft.codec.has_quality() {
            quality = quality.child(note("Lossless".to_owned()));
        }
        for (i, &level) in levels.iter().enumerate() {
            quality = quality.child(self.text_button(
                ("export-quality", i),
                level.label(),
                draft.quality == level,
                move |this, _, _, cx| {
                    if let Some(d) = this.export_draft.as_mut() {
                        d.quality = level;
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        if draft.codec.ten_bit_choice() && draft.usable().is_some_and(|e| e.ten_bit) {
            let deep = if draft.codec == VideoCodec::Png { "16-bit" } else { "10-bit" };
            quality = quality.child(div().w(px(16.))).child(label(deep)).child(self.toggle(
                "export-ten-bit",
                draft.ten_bit,
                |this, cx| {
                    if let Some(d) = this.export_draft.as_mut() {
                        d.ten_bit = !d.ten_bit;
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        let mut sizes = row().child(label("Size"));
        let file = matches!(draft.source, ExportSource::File { .. });
        let heights: Vec<u32> = if file { std::iter::once(0).chain(HEIGHTS).collect() } else { HEIGHTS.to_vec() };
        for (i, height) in heights.into_iter().enumerate() {
            let text = match height {
                0 => {
                    let (w, h) = output_size(0, &draft.source);
                    format!("Source ({w}×{h})")
                }
                h => format!("{h}p"),
            };
            sizes = sizes.child(self.text_button(
                ("export-size", i),
                text,
                draft.height == height,
                move |this, _, _, cx| {
                    if let Some(d) = this.export_draft.as_mut() {
                        d.height = height;
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        // Enlarging: Lanczos, or a GPU upscaler (libplacebo). A file only
        // when the output is larger than it; a sequence's cameras may be.
        let enlarges = match &draft.source {
            ExportSource::File { size, .. } => output_size(draft.height, &draft.source).1 > size.1,
            ExportSource::Sequence => true,
        };
        let enlarging = (enlarges && crate::engine::gpu_upscaling_available()).then(|| {
            use crate::engine::Upscaler;
            let mut options = vec![("Lanczos".to_owned(), None)];
            for u in Upscaler::ALL {
                if u.needs_libplacebo() && (u != Upscaler::CustomShader || self.settings.custom_shader.is_some()) {
                    let name = if u == Upscaler::Anime4K {
                        format!("Anime4K {}", self.settings.anime4k_mode.name())
                    } else {
                        u.label().to_owned()
                    };
                    options.push((name, Some(u)));
                }
            }
            row()
                .child(label("Enlarging"))
                .child(self.choice(
                    "export-upscaler",
                    options,
                    draft.upscaler,
                    |this, v, cx| {
                        if let Some(d) = this.export_draft.as_mut() {
                            d.upscaler = v;
                        }
                        cx.notify();
                    },
                    cx,
                ))
                .child(note("on the GPU, where a picture is made larger (the rest: Lanczos)".to_owned()))
        });
        let length = self.export_range(&draft).map_or(0.0, |(a, b)| b - a);
        let has_range = matches!(self.in_out, (Some(i), Some(o)) if o > i);
        let (has_program, location) = match (&draft.source, self.sequence.as_ref()) {
            (ExportSource::Sequence, Some(seq)) => (!seq.program.cuts.is_empty(), seq.location.clone()),
            _ => (false, None),
        };
        let source_alpha = matches!(draft.source, ExportSource::File { alpha: true, .. });
        let mut alpha = row().child(label("Alpha"));
        if draft.codec.alpha() {
            alpha = alpha.child(note("Keep transparency".to_owned())).child(self.toggle(
                "export-alpha",
                draft.alpha,
                |this, cx| {
                    if let Some(d) = this.export_draft.as_mut() {
                        d.alpha = !d.alpha;
                    }
                    cx.notify();
                },
                cx,
            ));
            alpha = alpha.child(div().w(px(16.)));
        }
        alpha = alpha.child(note("Matte as a file of its own".to_owned())).child(self.toggle(
            "export-matte",
            draft.matte,
            |this, cx| {
                if let Some(d) = this.export_draft.as_mut() {
                    d.matte = !d.matte;
                }
                cx.notify();
            },
            cx,
        ));
        let kept = draft.alpha && draft.codec.alpha();
        let backdrop = row().child(label("Background")).child(self.backdrop_choice(
            "export-backdrop",
            draft.backdrop,
            self.settings.backdrop_color,
            |this, choice, cx| {
                if let Some(d) = this.export_draft.as_mut() {
                    d.backdrop = choice;
                }
                cx.notify();
            },
            cx,
        ));
        let mut range = row().child(label("Range")).child(self.text_button(
            "export-all",
            if file { "The whole file" } else { "Everything recorded" },
            !draft.in_out,
            |this, _, _, cx| {
                if let Some(d) = this.export_draft.as_mut() {
                    d.in_out = false;
                }
                cx.notify();
            },
            cx,
        ));
        if has_range {
            range = range.child(self.text_button(
                "export-in-out",
                "In–Out",
                draft.in_out,
                |this, _, _, cx| {
                    if let Some(d) = this.export_draft.as_mut() {
                        d.in_out = true;
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        let mut pictures = row().child(label("Pictures")).child(self.text_button(
            "export-played",
            "As played (the chosen camera)",
            !draft.program,
            |this, _, _, cx| {
                if let Some(d) = this.export_draft.as_mut() {
                    d.program = false;
                }
                cx.notify();
            },
            cx,
        ));
        if has_program {
            pictures = pictures.child(self.text_button(
                "export-program",
                "The rough cut",
                draft.program,
                |this, _, _, cx| {
                    if let Some(d) = this.export_draft.as_mut() {
                        d.program = true;
                    }
                    cx.notify();
                },
                cx,
            ));
        }
        let mut body = div()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(codecs)
            .child(encoders)
            .child(containers)
            .children((!matches!(draft.source, ExportSource::File { sound: false, .. })).then_some(audio))
            .child(quality)
            .child(sizes)
            .children(enlarging)
            .children(source_alpha.then_some(alpha))
            .children((source_alpha && !kept).then_some(backdrop))
            .child(range)
            .children((!file).then_some(pictures))
            .child(note(if file {
                format!(
                    "{} long. Log footage goes through its color transform, EXR through its view (as shown).",
                    super::widgets::format_time(length)
                )
            } else {
                format!(
                    "{} long. The sound is the camera heard, or each picture's own when it follows the picture. \
                     Log footage goes through its color transform.",
                    super::widgets::format_time(length)
                )
            }));
        if let Some(ext) = draft.codec.picture_extension() {
            body = body.child(note(format!(
                "The pictures go into a folder of their own, numbered from 0 (\"<name>_000000.{ext}\"){}.",
                if matches!(draft.source, ExportSource::File { sound: false, .. }) {
                    ""
                } else {
                    ", the sound beside them as \"<name>.wav\""
                }
            )));
        }
        if draft.matte && source_alpha {
            body = body.child(note(
                "The matte: the alpha channel as a picture (white where opaque), beside it as \"<name> matte\"."
                    .to_owned(),
            ));
        }
        if let Some(location) = location {
            body = body.child(note(format!("Only the cameras at {location}.")));
        }
        if self.export_queue.busy() {
            body = body.child(note("An export is running: this one waits for it (Background Tasks).".to_owned()));
        }
        let footer = self
            .text_button("export-go", "Export…", true, |this, _, w, cx| this.export_video_choose_file(w, cx), cx)
            .into_any_element();
        self.modal("Export video", 700., body.into_any_element(), Some(footer), cx)
    }

    /// The timeline stretch the draft exports.
    fn export_range(&self, draft: &ExportDraft) -> Option<(f64, f64)> {
        match self.in_out {
            (Some(i), Some(o)) if draft.in_out && o > i => Some((i, o)),
            _ => match &draft.source {
                ExportSource::Sequence => self.sequence.as_ref()?.content_range(),
                ExportSource::File { duration, .. } => (*duration > 0.0).then_some((0.0, *duration)),
            },
        }
    }

    fn export_video_choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.export_draft.clone() else { return };
        let mut name = match (&draft.source, self.sequence.as_ref()) {
            (ExportSource::Sequence, Some(seq)) => {
                let mut name = seq.model.name.trim().to_owned();
                if name.is_empty() {
                    name = "Sequence".into();
                }
                if let Some(location) = &seq.location {
                    name = format!("{name} - {location}");
                }
                name
            }
            // Never the file's own name: an export beside it mustn't replace it.
            (ExportSource::File { path, .. }, _) => {
                format!("{} - export", path.file_stem().map(|s| s.to_string_lossy()).unwrap_or_default())
            }
            _ => return,
        };
        name = name.trim().to_owned();
        let name = name.replace(['/', '\\'], "-");
        let directory = self
            .settings
            .export_dir
            .clone()
            .filter(|d| d.is_dir())
            .or_else(dirs::video_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let filename = match draft.container.extension() {
            "" => name,
            ext => format!("{name}.{ext}"),
        };
        let picker = cx.prompt_for_new_path(&directory, Some(&filename));
        self.close_dialog(window, cx);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picker.await else { return };
            let _ = this.update(cx, |view, cx| view.queue_export(draft, path, cx));
        })
        .detach();
    }

    pub(super) fn queue_export(&mut self, draft: ExportDraft, mut out: PathBuf, cx: &mut Context<Self>) {
        let Some(range) = self.export_range(&draft) else {
            self.osd("Nothing recorded to export", cx);
            return;
        };
        if draft.container == Container::Images {
            // A folder of pictures: without the pictures' extension if one
            // was typed, and never one holding anything already (pictures
            // left from an earlier, longer export would look like its own).
            if out.extension().is_some_and(|e| ["png", "jpg", "jpeg"].iter().any(|x| e.eq_ignore_ascii_case(x))) {
                out.set_extension("");
            }
            let busy = |p: &std::path::Path| p.is_file() || std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_some());
            if busy(&out) {
                let base = out.clone().into_os_string();
                let mut n = 2;
                out = loop {
                    let mut name = base.clone();
                    name.push(format!(" {n}"));
                    let candidate = PathBuf::from(name);
                    if !busy(&candidate) {
                        break candidate;
                    }
                    n += 1;
                };
            }
        // The container chosen decides: its extension, whatever was typed.
        } else if out.extension().is_none_or(|e| !e.eq_ignore_ascii_case(draft.container.extension())) {
            let mut name = out.into_os_string();
            name.push(".");
            name.push(draft.container.extension());
            out = PathBuf::from(name);
        }
        let (video, audio, fps) = match (&draft.source, self.sequence.as_ref()) {
            (ExportSource::Sequence, Some(seq)) => {
                let (video, audio) = seq.export_pieces(range, draft.program && !seq.program.cuts.is_empty());
                (video, audio, seq.model.fps)
            }
            (ExportSource::File { path, fps, sound, .. }, _) => {
                let length = range.1 - range.0;
                let video = vec![crate::engine::export::VideoPiece {
                    path: path.clone(),
                    at: 0.0,
                    from: range.0,
                    length,
                    lut: crate::engine::color::thumbnail_lut_file(path),
                }];
                let audio = if *sound {
                    vec![crate::engine::export::AudioPiece {
                        path: path.clone(),
                        at: 0.0,
                        from: range.0,
                        length,
                        stream: None,
                        channel: None,
                    }]
                } else {
                    Vec::new()
                };
                (video, audio, *fps)
            }
            _ => return,
        };
        let fps = rate_fraction(fps);
        let source_alpha = matches!(draft.source, ExportSource::File { alpha: true, .. });
        let (width, height) = output_size(draft.height, &draft.source);
        log::info!("export {}: pictures {video:?}, sound {audio:?}", out.display());
        let spec = ExportSpec {
            video,
            audio,
            out: out.clone(),
            size: (width, height),
            fps,
            duration: range.1 - range.0,
            codec: draft.codec,
            encoder: draft.encoder,
            container: draft.container,
            ten_bit: draft.ten_bit_on(),
            quality: draft.quality,
            audio_codec: draft.audio,
            alpha: draft.alpha && source_alpha,
            matte: draft.matte && source_alpha,
            copy: None,
            upscaler: draft.upscaler,
            backdrop: if source_alpha { draft.backdrop } else { crate::engine::Backdrop::Black },
        };
        self.settings.export_codec = Some(draft.codec);
        self.settings.export_encoder = Some(draft.encoder.to_owned());
        self.settings.export_container = Some(draft.container);
        self.settings.export_audio = Some(draft.audio);
        self.settings.export_ten_bit = draft.ten_bit;
        self.settings.export_quality = draft.quality;
        self.settings.export_height = draft.height;
        self.settings.export_alpha = draft.alpha;
        self.settings.export_backdrop = draft.backdrop;
        self.settings.export_matte = draft.matte;
        self.settings.export_upscaler = draft.upscaler;
        self.settings.export_dir = out.parent().map(PathBuf::from);
        self.settings.save();
        let file = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.enqueue_export(spec);
        self.save_export_queue();
        self.osd(format!("Export queued: {file}"), cx);
        self.export_tick(cx);
    }

    /// Queues `spec` as it is (an export made elsewhere: a lossless cut).
    pub(super) fn queue_export_spec(&mut self, spec: ExportSpec) {
        self.enqueue_export(spec);
        self.save_export_queue();
    }

    fn enqueue_export(&mut self, spec: ExportSpec) {
        let file = spec.out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let id = self.background_tasks.insert(TaskInfo {
            kind: TaskKind::Export,
            path: spec.out.clone(),
            stream: None,
            cache_directory: self.settings.thumbnail_cache_dir(),
            description: format!("Export · {file}"),
        });
        self.export_queue.waiting.push_back(Queued { id, spec });
    }

    /// The queue (running first, then waiting) onto disk; nothing to keep
    /// deletes this run's file.
    fn save_export_queue(&mut self) {
        let q = &mut self.export_queue;
        if q.quitting {
            return;
        }
        let exports: Vec<&ExportSpec> = q.running_spec.iter().chain(q.waiting.iter().map(|w| &w.spec)).collect();
        if exports.is_empty() && q.store.is_none() {
            return;
        }
        if q.store.is_none() {
            match ExportStore::create() {
                Ok(store) => q.store = Some(store),
                Err(e) => {
                    log::warn!("export queue not kept: {e}");
                    return;
                }
            }
        }
        if let Some(store) = q.store.as_mut()
            && let Err(e) = store.save(&exports)
        {
            log::warn!("export queue not kept: {e}");
        }
    }

    /// Exports an earlier run left (closed or crashed with them waiting or
    /// running) carry on here, once, at the first tick.
    fn recover_exports(&mut self, cx: &mut Context<Self>) {
        self.export_queue.recovered = true;
        let found = ExportStore::take_abandoned();
        if found.is_empty() {
            return;
        }
        let n = found.len();
        for spec in found {
            self.enqueue_export(spec);
        }
        self.save_export_queue();
        self.osd(
            if n == 1 {
                "An export from the last run carries on".to_owned()
            } else {
                format!("{n} exports from the last run carry on")
            },
            cx,
        );
    }

    /// From `tick`: the running export's progress and end, and the next one started.
    pub(super) fn export_tick(&mut self, cx: &mut Context<Self>) {
        if !self.export_queue.recovered {
            self.recover_exports(cx);
        }
        if let Some(running) = &self.export_queue.running {
            let result = running.result.lock().take();
            match result {
                None => {
                    let done = running.progress.load(Ordering::Relaxed) / 10;
                    self.background_tasks.progress(running.id, done.min(99) as u8);
                }
                Some(result) => {
                    let running = self.export_queue.running.take().expect("running");
                    let file = running.out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    match result {
                        Ok(()) => {
                            self.background_tasks.transition(running.id, TaskState::Completed, None);
                            self.osd(format!("Exported: {file}"), cx);
                        }
                        Err(_) if running.stop.load(Ordering::Relaxed) => {
                            self.background_tasks.transition(running.id, TaskState::Cancelled, None);
                        }
                        Err(err) => {
                            self.background_tasks.transition(running.id, TaskState::Failed, Some(err.clone()));
                            self.osd(format!("Export of {file} failed · {err}"), cx);
                        }
                    }
                    self.export_queue.running_spec = None;
                    self.save_export_queue();
                    cx.notify();
                }
            }
        }
        if self.export_queue.running.is_some() || self.export_queue.quitting {
            return;
        }
        let Some(next) = self.export_queue.waiting.pop_front() else { return };
        let stop = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU32::new(0));
        let result = Arc::new(parking_lot::Mutex::new(None));
        self.background_tasks.transition(next.id, TaskState::Running, None);
        let cfg = self.settings.engine_config();
        let (s, p, r) = (stop.clone(), progress.clone(), result.clone());
        let out = next.spec.out.clone();
        self.export_queue.running_spec = Some(next.spec.clone());
        let spawned = std::thread::Builder::new().name("export".into()).spawn(move || {
            let done = crate::engine::export::run(&next.spec, &cfg, &s, &|f| {
                p.store((f * 1000.0) as u32, Ordering::Relaxed);
            });
            *r.lock() = Some(done.map_err(|e| format!("{e:#}")));
        });
        if let Err(err) = spawned {
            *result.lock() = Some(Err(err.to_string()));
        }
        self.export_queue.running = Some(Running { id: next.id, out, stop, progress, result });
    }

    /// Cancels export `id` (waiting or running), if it is one.
    pub(super) fn cancel_export(&mut self, id: TaskId) -> bool {
        if let Some(running) = self.export_queue.running.as_ref().filter(|r| r.id == id) {
            running.stop.store(true, Ordering::Relaxed);
            return true;
        }
        let before = self.export_queue.waiting.len();
        self.export_queue.waiting.retain(|q| q.id != id);
        if self.export_queue.waiting.len() == before {
            return false;
        }
        self.background_tasks.transition(id, TaskState::Cancelled, None);
        self.save_export_queue();
        true
    }

    /// Stops every export (quitting): the one running deletes its file.
    /// The queue on disk stays, so the next run carries on with it.
    pub(super) fn stop_exports(&mut self) {
        self.export_queue.quitting = true;
        for q in self.export_queue.waiting.drain(..) {
            self.background_tasks.transition(q.id, TaskState::Cancelled, None);
        }
        if let Some(running) = &self.export_queue.running {
            running.stop.store(true, Ordering::Relaxed);
        }
    }
}

impl ExportQueue {
    pub(super) fn busy(&self) -> bool {
        self.running.is_some() || !self.waiting.is_empty()
    }

    /// Waits up to `limit` for a stopped export to delete its file.
    pub(super) fn wait_stopped(&self, limit: std::time::Duration) {
        let Some(running) = &self.running else { return };
        let start = std::time::Instant::now();
        while running.result.lock().is_none() && start.elapsed() < limit {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::rate_fraction;

    #[test]
    fn export_rates_as_fractions() {
        assert_eq!(rate_fraction(25.0), (25, 1));
        assert_eq!(rate_fraction(29.97), (30000, 1001));
        assert_eq!(rate_fraction(23.976), (24000, 1001));
        assert_eq!(rate_fraction(59.94), (60000, 1001));
        assert_eq!(rate_fraction(12.5), (12500, 1000));
        assert_eq!(rate_fraction(0.0), (25, 1));
    }
}
