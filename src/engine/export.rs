//! Renders a timeline into a video file: pictures from pieces of files
//! (a sequence's cameras, its program), each fitted into the output size
//! with its color transform, sound from pieces of files mixed down to
//! stereo, gaps black and silent. One output frame at a time: for its
//! time, the picture of the piece there (the last decoded one at or before
//! it), so a piece's own frame rate is followed by repeating or skipping.

use super::av::{self, Dict, Frame, Packet, ff};
use super::filters::Graph;
use super::{EngineConfig, MediaSource};
use std::os::raw::c_int;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

/// A stretch of a file's pictures on the output's timeline.
#[derive(Clone, Debug)]
pub struct VideoPiece {
    pub path: PathBuf,
    /// Where it starts on the output, in seconds from its start.
    pub at: f64,
    /// Where in the file it starts (file time, its start time included).
    pub from: f64,
    pub length: f64,
    /// The .cube file its pictures go through (log footage), if any.
    pub lut: Option<PathBuf>,
}

/// A stretch of a file's sound on the output's timeline.
#[derive(Clone, Debug)]
pub struct AudioPiece {
    pub path: PathBuf,
    pub at: f64,
    pub from: f64,
    pub length: f64,
    /// Its audio stream (none: the file's first).
    pub stream: Option<usize>,
    /// One channel of it alone, if so.
    pub channel: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum VideoCodec {
    Hevc,
    Av1,
    H264,
    ProRes,
}

impl VideoCodec {
    /// HEVC first: the usual choice.
    pub const ALL: [VideoCodec; 4] = [VideoCodec::Hevc, VideoCodec::Av1, VideoCodec::H264, VideoCodec::ProRes];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
            Self::H264 => "H.264",
            Self::ProRes => "ProRes 422",
        }
    }

    /// The containers it goes in, the usual one first.
    pub fn containers(self) -> &'static [Container] {
        match self {
            Self::Hevc | Self::H264 => &[Container::Mp4, Container::Mov, Container::Mkv],
            Self::Av1 => &[Container::Mp4, Container::Mkv],
            Self::ProRes => &[Container::Mov, Container::Mkv],
        }
    }

    /// Its encoders, the GPUs' first (the usual choice; today's are good),
    /// software last.
    fn encoders(self) -> &'static [EncoderInfo] {
        const fn e(name: &'static str, label: &'static str, hardware: bool) -> EncoderInfo {
            EncoderInfo { name, label, hardware }
        }
        const HEVC: &[EncoderInfo] = &[
            e("hevc_nvenc", "NVIDIA (NVENC)", true),
            e("hevc_videotoolbox", "Apple (VideoToolbox)", true),
            e("hevc_amf", "AMD (AMF)", true),
            e("hevc_mf", "Windows (Media Foundation)", true),
            e("libx265", "Software (x265)", false),
        ];
        const AV1: &[EncoderInfo] = &[
            e("av1_nvenc", "NVIDIA (NVENC)", true),
            e("av1_amf", "AMD (AMF)", true),
            e("av1_mf", "Windows (Media Foundation)", true),
            e("libsvtav1", "Software (SVT-AV1)", false),
        ];
        const H264: &[EncoderInfo] = &[
            e("h264_nvenc", "NVIDIA (NVENC)", true),
            e("h264_videotoolbox", "Apple (VideoToolbox)", true),
            e("h264_amf", "AMD (AMF)", true),
            e("h264_mf", "Windows (Media Foundation)", true),
            e("libx264", "Software (x264)", false),
        ];
        const PRORES: &[EncoderInfo] = &[e("prores_ks", "Software", false)];
        match self {
            Self::Hevc => HEVC,
            Self::Av1 => AV1,
            Self::H264 => H264,
            Self::ProRes => PRORES,
        }
    }

    /// Whether it can be 10-bit (ProRes always is).
    pub fn ten_bit_choice(self) -> bool {
        matches!(self, Self::Hevc | Self::Av1)
    }

    /// The encoders that work here (a GPU one is tried once: FFmpeg has
    /// NVENC also where there is no NVIDIA card), the GPUs' first.
    /// Slow the first time (opening each GPU encoder): not on the UI thread.
    pub fn usable(self) -> Vec<Usable> {
        self.encoders()
            .iter()
            .filter_map(|info| {
                let name = av::cstr(info.name);
                if unsafe { ff::avcodec_find_encoder_by_name(name.as_ptr()) }.is_null() {
                    return None;
                }
                let ten_bit = match self {
                    Self::ProRes => true,
                    Self::H264 => false,
                    _ => !info.hardware || probe(info.name, true),
                };
                (!info.hardware || probe(info.name, false) || ten_bit).then_some(Usable {
                    name: info.name,
                    label: info.label,
                    hardware: info.hardware,
                    ten_bit,
                })
            })
            .collect()
    }
}

struct EncoderInfo {
    name: &'static str,
    label: &'static str,
    hardware: bool,
}

/// An encoder that works here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usable {
    pub name: &'static str,
    pub label: &'static str,
    pub hardware: bool,
    /// It takes 10-bit pictures.
    pub ten_bit: bool,
}

/// Whether GPU encoder `name` opens (8- or 10-bit), tried once each.
fn probe(name: &'static str, ten_bit: bool) -> bool {
    use std::collections::HashMap;
    static TRIED: parking_lot::Mutex<Option<HashMap<(&'static str, bool), bool>>> = parking_lot::Mutex::new(None);
    if let Some(&ok) = TRIED.lock().get_or_insert_with(HashMap::new).get(&(name, ten_bit)) {
        return ok;
    }
    let ok = unsafe {
        let cname = av::cstr(name);
        let codec = ff::avcodec_find_encoder_by_name(cname.as_ptr());
        !codec.is_null() && {
            let ctx = av::CodecCtx(ff::avcodec_alloc_context3(codec));
            !ctx.0.is_null() && {
                let c = &mut *ctx.0;
                c.width = 1280;
                c.height = 720;
                c.pix_fmt = gpu_pix_fmt(ten_bit);
                c.time_base = ff::AVRational { num: 1, den: 25 };
                c.framerate = ff::AVRational { num: 25, den: 1 };
                ff::avcodec_open2(ctx.0, codec, ptr::null_mut()) >= 0
            }
        }
    };
    log::debug!("export: {name} {} {}", if ten_bit { "10-bit" } else { "8-bit" }, if ok { "works" } else { "refused" });
    TRIED.lock().get_or_insert_with(HashMap::new).insert((name, ten_bit), ok);
    ok
}

fn gpu_pix_fmt(ten_bit: bool) -> ff::AVPixelFormat {
    if ten_bit { ff::AVPixelFormat::AV_PIX_FMT_P010LE } else { ff::AVPixelFormat::AV_PIX_FMT_NV12 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Container {
    Mp4,
    Mov,
    Mkv,
}

impl Container {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4",
            Self::Mov => "MOV",
            Self::Mkv => "MKV",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Mkv => "mkv",
        }
    }

    fn muxer(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Mkv => "matroska",
        }
    }
}

/// The sound's codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AudioCodec {
    Aac,
    Flac,
    Pcm,
    Mp3,
    Opus,
}

impl AudioCodec {
    pub const ALL: [AudioCodec; 5] =
        [AudioCodec::Aac, AudioCodec::Flac, AudioCodec::Pcm, AudioCodec::Mp3, AudioCodec::Opus];

    pub fn label(self) -> &'static str {
        match self {
            Self::Aac => "AAC",
            Self::Flac => "FLAC",
            Self::Pcm => "PCM",
            Self::Mp3 => "MP3",
            Self::Opus => "Opus",
        }
    }

    /// What it is, for a tooltip.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Aac => "AAC, 256 kbit/s",
            Self::Flac => "FLAC, lossless, 24-bit",
            Self::Pcm => "Uncompressed, 24-bit",
            Self::Mp3 => "MP3, 320 kbit/s",
            Self::Opus => "Opus, 256 kbit/s",
        }
    }

    fn encoder(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Flac => "flac",
            Self::Pcm => "pcm_s24le",
            Self::Mp3 => "libmp3lame",
            Self::Opus => "libopus",
        }
    }

    /// The sample format given to its encoder (24-bit ones as 32-bit integers).
    fn sample_format(self) -> ff::AVSampleFormat {
        match self {
            Self::Aac | Self::Mp3 => ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP,
            Self::Opus => ff::AVSampleFormat::AV_SAMPLE_FMT_FLT,
            Self::Flac | Self::Pcm => ff::AVSampleFormat::AV_SAMPLE_FMT_S32,
        }
    }

    /// Those with an encoder here that `container` takes. Tried with
    /// FFmpeg 9.1, as `avformat_query_codec` says yes to FLAC and Opus in
    /// MOV, which writing the header then refuses.
    pub fn available(container: Container) -> Vec<AudioCodec> {
        Self::ALL
            .into_iter()
            .filter(|a| container != Container::Mov || !matches!(a, Self::Flac | Self::Opus))
            .filter(|a| {
                let name = av::cstr(a.encoder());
                !unsafe { ff::avcodec_find_encoder_by_name(name.as_ptr()) }.is_null()
            })
            .collect()
    }

    /// The usual one in `container`: AAC in MP4, uncompressed in MOV and MKV.
    pub fn default_for(container: Container) -> AudioCodec {
        if container == Container::Mp4 { Self::Aac } else { Self::Pcm }
    }
}

/// How good the pictures are: each level about the same (SSIM against the
/// source) whatever the encoder; levels fitted on 1080p surveillance
/// footage (High ≈ 22 dB, Very high ≈ 24.6 dB, Near lossless ≈ 27 dB and up).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Quality {
    High,
    #[default]
    VeryHigh,
    NearLossless,
}

impl Quality {
    pub const ALL: [Quality; 3] = [Quality::High, Quality::VeryHigh, Quality::NearLossless];

    pub fn label(self) -> &'static str {
        match self {
            Self::High => "High",
            Self::VeryHigh => "Very high",
            Self::NearLossless => "Near lossless",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExportSpec {
    pub video: Vec<VideoPiece>,
    pub audio: Vec<AudioPiece>,
    pub out: PathBuf,
    pub size: (u32, u32),
    /// Frames a second, as a fraction.
    pub fps: (i32, i32),
    pub duration: f64,
    pub codec: VideoCodec,
    /// The encoder's FFmpeg name (one of `VideoCodec::usable`).
    pub encoder: &'static str,
    pub container: Container,
    pub ten_bit: bool,
    pub quality: Quality,
    pub audio_codec: AudioCodec,
}

const RATE: i32 = 48_000;

/// Renders `spec`; `progress` gets 0..1. Stopped by `stop` (the output is
/// deleted then, as after a failure).
pub fn run(spec: &ExportSpec, cfg: &EngineConfig, stop: &AtomicBool, progress: &dyn Fn(f64)) -> anyhow::Result<()> {
    let result = render(spec, cfg, stop, progress);
    if result.is_err() {
        let _ = std::fs::remove_file(&spec.out);
    }
    result
}

struct Output {
    ctx: *mut ff::AVFormatContext,
    opened: bool,
}

impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            if self.opened {
                ff::avio_closep(&mut (*self.ctx).pb);
            }
            ff::avformat_free_context(self.ctx);
        }
    }
}

struct Encoder {
    ctx: av::CodecCtx,
    stream: *mut ff::AVStream,
}

fn render(spec: &ExportSpec, cfg: &EngineConfig, stop: &AtomicBool, progress: &dyn Fn(f64)) -> anyhow::Result<()> {
    anyhow::ensure!(spec.duration > 0.0, "nothing to export");
    let (w, h) = (spec.size.0 & !1, spec.size.1 & !1);
    anyhow::ensure!(w >= 16 && h >= 16, "output size too small");
    let path = av::cstr(&spec.out.to_string_lossy());
    let muxer = av::cstr(spec.container.muxer());
    let mut out = Output { ctx: ptr::null_mut(), opened: false };
    av::check(
        unsafe { ff::avformat_alloc_output_context2(&mut out.ctx, ptr::null(), muxer.as_ptr(), path.as_ptr()) },
        "output",
    )?;
    anyhow::ensure!(!out.ctx.is_null(), "no output format for {}", spec.out.display());
    let global = unsafe { (*(*out.ctx).oformat).flags & ff::AVFMT_GLOBALHEADER as c_int != 0 };
    let fps = ff::AVRational { num: spec.fps.0.max(1), den: spec.fps.1.max(1) };
    let name = spec.encoder;
    let software = name.starts_with("lib");
    let pix_fmt = match (spec.codec, spec.ten_bit) {
        (VideoCodec::ProRes, _) => ff::AVPixelFormat::AV_PIX_FMT_YUV422P10LE,
        (_, ten) if !software => gpu_pix_fmt(ten && spec.codec.ten_bit_choice()),
        (VideoCodec::H264, _) | (_, false) => ff::AVPixelFormat::AV_PIX_FMT_YUV420P,
        (_, true) => ff::AVPixelFormat::AV_PIX_FMT_YUV420P10LE,
    };
    let video = open_video_encoder(out.ctx, spec, (w, h), fps, pix_fmt, global)?;
    let audio = open_audio_encoder(out.ctx, spec.audio_codec, global)?;
    unsafe {
        if (*(*out.ctx).oformat).flags & ff::AVFMT_NOFILE as c_int == 0 {
            av::check(ff::avio_open(&mut (*out.ctx).pb, path.as_ptr(), ff::AVIO_FLAG_WRITE as c_int), "open output")?;
            out.opened = true;
        }
        let mut opts = Dict::new();
        if spec.container != Container::Mkv {
            opts.set("movflags", "+faststart");
        }
        av::check(ff::avformat_write_header(out.ctx, &mut opts.0), "write header")?;
    }
    let total_frames = (spec.duration * f64::from(fps.num) / f64::from(fps.den)).round().max(1.0) as i64;
    // The encoder's own frame size (Opus 960, AAC 1024, FLAC 4608); PCM has none.
    let frame_size = match unsafe { (*audio.ctx.0).frame_size } {
        n if n > 0 => n,
        _ => 1024,
    };
    let total_samples = (spec.duration * f64::from(RATE)).round() as i64;
    let mut pictures = Pictures::new(&spec.video, cfg, (w, h), pix_fmt, spec.encoder);
    let mut sound = Sound::new(&spec.audio, cfg);
    let (mut n, mut s) = (0i64, 0i64);
    let mut packet = Packet::new();
    let mut last_progress = -1.0;
    while n < total_frames || s < total_samples {
        anyhow::ensure!(!stop.load(Ordering::Relaxed), "export cancelled");
        let video_t = n as f64 * f64::from(fps.den) / f64::from(fps.num);
        let audio_t = s as f64 / f64::from(RATE);
        if n < total_frames && (video_t <= audio_t || s >= total_samples) {
            let mut frame = pictures.frame_at(video_t)?;
            unsafe { (*frame.0).pts = n };
            encode(&video, Some(&mut frame), out.ctx, &mut packet)?;
            n += 1;
        } else {
            let count = (total_samples - s).min(i64::from(frame_size)) as i32;
            let data = sound.samples(audio_t, count)?;
            let mut frame = to_frame(&data, count, unsafe { (*audio.ctx.0).sample_fmt })?;
            unsafe { (*frame.0).pts = s };
            encode(&audio, Some(&mut frame), out.ctx, &mut packet)?;
            s += i64::from(count);
        }
        let done = (n as f64 / total_frames as f64).min(s as f64 / total_samples.max(1) as f64);
        if done - last_progress >= 0.002 {
            last_progress = done;
            progress(done);
        }
    }
    encode(&video, None, out.ctx, &mut packet)?;
    encode(&audio, None, out.ctx, &mut packet)?;
    av::check(unsafe { ff::av_write_trailer(out.ctx) }, "write trailer")?;
    progress(1.0);
    Ok(())
}

fn open_video_encoder(
    out: *mut ff::AVFormatContext,
    spec: &ExportSpec,
    (w, h): (u32, u32),
    fps: ff::AVRational,
    pix_fmt: ff::AVPixelFormat,
    global: bool,
) -> anyhow::Result<Encoder> {
    let name = spec.encoder;
    unsafe {
        let cname = av::cstr(name);
        let codec = ff::avcodec_find_encoder_by_name(cname.as_ptr());
        anyhow::ensure!(!codec.is_null(), "no encoder {name}");
        let ctx = av::CodecCtx(ff::avcodec_alloc_context3(codec));
        anyhow::ensure!(!ctx.0.is_null(), "encoder context");
        let c = &mut *ctx.0;
        c.width = w as c_int;
        c.height = h as c_int;
        c.pix_fmt = pix_fmt;
        c.time_base = ff::AVRational { num: fps.den, den: fps.num };
        c.framerate = fps;
        c.sample_aspect_ratio = ff::AVRational { num: 1, den: 1 };
        c.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
        c.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        c.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
        c.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
        c.gop_size = (fps.num / fps.den.max(1)).clamp(1, 60) * 2;
        c.thread_count = 0;
        if global {
            c.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as c_int;
        }
        let mut opts = Dict::new();
        for (key, value) in encoder_options(name, spec.quality) {
            opts.set(key, &value);
        }
        if !name.starts_with("lib") && !name.contains("nvenc") && name != "prores_ks" {
            // GPU encoders without a quality scale of their own: bits a
            // pixel, as many as NVENC's HEVC spends at the same level
            // (H.264 needs 40% more).
            let per_pixel = match spec.quality {
                Quality::High => 0.10,
                Quality::VeryHigh => 0.14,
                Quality::NearLossless => 0.24,
            } * if spec.codec == VideoCodec::H264 { 1.4 } else { 1.0 };
            let rate = f64::from(fps.num) / f64::from(fps.den.max(1));
            c.bit_rate = (f64::from(w) * f64::from(h) * rate * per_pixel) as i64;
        }
        av::check(ff::avcodec_open2(ctx.0, codec, &mut opts.0), "open video encoder")?;
        let stream = ff::avformat_new_stream(out, ptr::null());
        anyhow::ensure!(!stream.is_null(), "video stream");
        av::check(ff::avcodec_parameters_from_context((*stream).codecpar, ctx.0), "video parameters")?;
        (*stream).time_base = c.time_base;
        (*stream).avg_frame_rate = fps;
        // `hvc1`: what Apple's players and Resolve want in MP4/MOV.
        if spec.codec == VideoCodec::Hevc && spec.container != Container::Mkv {
            (*(*stream).codecpar).codec_tag = u32::from_le_bytes(*b"hvc1");
        }
        Ok(Encoder { ctx, stream })
    }
}

/// The encoder's options for a quality level (see [`Quality`]).
fn encoder_options(name: &str, quality: Quality) -> Vec<(&'static str, String)> {
    use Quality::*;
    let level = |high: u32, very: u32, near: u32| {
        match quality {
            High => high,
            VeryHigh => very,
            NearLossless => near,
        }
        .to_string()
    };
    let nvenc = |cq_high: u32, cq_very: u32, qp_near: u32| {
        let mut o = vec![("preset", "p5".to_owned()), ("tune", "hq".to_owned())];
        match quality {
            // At the top NVENC's VBR stops gaining: a constant QP does.
            NearLossless => o.extend([("rc", "constqp".to_owned()), ("qp", qp_near.to_string())]),
            _ => o.extend([
                ("rc", "vbr".to_owned()),
                ("b", "0".to_owned()),
                ("cq", if quality == High { cq_high } else { cq_very }.to_string()),
            ]),
        }
        o
    };
    match name {
        "hevc_nvenc" => nvenc(22, 18, 12),
        "av1_nvenc" => nvenc(26, 21, 20),
        "h264_nvenc" => nvenc(19, 14, 10),
        "libx265" => {
            vec![("preset", "medium".into()), ("crf", level(22, 18, 13)), ("x265-params", "log-level=error".into())]
        }
        "libx264" => vec![("preset", "medium".into()), ("crf", level(20, 17, 13))],
        "libsvtav1" => vec![("preset", "6".into()), ("crf", level(32, 21, 12))],
        // 422 / 422 HQ.
        "prores_ks" => vec![("profile", level(2, 3, 3))],
        _ => Vec::new(),
    }
}

fn open_audio_encoder(out: *mut ff::AVFormatContext, codec: AudioCodec, global: bool) -> anyhow::Result<Encoder> {
    unsafe {
        let name = av::cstr(codec.encoder());
        let enc = ff::avcodec_find_encoder_by_name(name.as_ptr());
        anyhow::ensure!(!enc.is_null(), "no {} encoder", codec.label());
        let fmt = codec.sample_format();
        let ctx = av::CodecCtx(ff::avcodec_alloc_context3(enc));
        anyhow::ensure!(!ctx.0.is_null(), "audio encoder context");
        let c = &mut *ctx.0;
        c.sample_rate = RATE;
        c.sample_fmt = fmt;
        ff::av_channel_layout_default(&mut c.ch_layout, 2);
        c.time_base = ff::AVRational { num: 1, den: RATE };
        match codec {
            AudioCodec::Aac | AudioCodec::Opus => c.bit_rate = 256_000,
            AudioCodec::Mp3 => c.bit_rate = 320_000,
            // 24-bit in 32-bit samples.
            AudioCodec::Flac => c.bits_per_raw_sample = 24,
            AudioCodec::Pcm => {}
        }
        if global {
            c.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as c_int;
        }
        av::check(ff::avcodec_open2(ctx.0, enc, ptr::null_mut()), "open audio encoder")?;
        let stream = ff::avformat_new_stream(out, ptr::null());
        anyhow::ensure!(!stream.is_null(), "audio stream");
        av::check(ff::avcodec_parameters_from_context((*stream).codecpar, ctx.0), "audio parameters")?;
        (*stream).time_base = c.time_base;
        Ok(Encoder { ctx, stream })
    }
}

/// Sends `frame` (none: the end) and writes what comes out.
fn encode(
    enc: &Encoder,
    frame: Option<&mut Frame>,
    out: *mut ff::AVFormatContext,
    packet: &mut Packet,
) -> anyhow::Result<()> {
    unsafe {
        let f = frame.map_or(ptr::null_mut(), |f| f.0);
        let r = ff::avcodec_send_frame(enc.ctx.0, f);
        if !(f.is_null() && r == ff::AVERROR_EOF) {
            av::check(r, "encode")?;
        }
        loop {
            let r = ff::avcodec_receive_packet(enc.ctx.0, packet.0);
            if r == av::EAGAIN || r == ff::AVERROR_EOF {
                return Ok(());
            }
            av::check(r, "encoded packet")?;
            ff::av_packet_rescale_ts(packet.0, (*enc.ctx.0).time_base, (*enc.stream).time_base);
            (*packet.0).stream_index = (*enc.stream).index;
            av::check(ff::av_interleaved_write_frame(out, packet.0), "write")?;
        }
    }
}

/// A file opened for its pictures or its sound, decoding from a point on.
struct Reader {
    piece: usize,
    ic: av::FormatCtx,
    codec: super::decoder::OpenedCodec,
    stream: usize,
    tb: ff::AVRational,
    /// The file's start time: file times count from it, as the player's do.
    start: f64,
    graph: Option<Graph>,
    /// The filtered frames waiting, with their file times.
    ready: std::collections::VecDeque<(f64, Frame)>,
    eof: bool,
    /// Where it was opened (file time), to start again in software.
    from: f64,
    /// Reopened in software after the GPU turned the stream down.
    in_software: bool,
}

impl Reader {
    fn open(
        path: &Path,
        cfg: &EngineConfig,
        video: Option<Option<&super::decoder::HwChoice>>,
        stream: Option<usize>,
        from: f64,
    ) -> anyhow::Result<Self> {
        let decode_on = video;
        let video = video.is_some();
        let source = MediaSource::File(path.to_owned());
        let ic = super::demux::open_input(&source, cfg, None)?;
        let kind = if video { ff::AVMediaType::AVMEDIA_TYPE_VIDEO } else { ff::AVMediaType::AVMEDIA_TYPE_AUDIO };
        let index = match stream {
            Some(i) if i < ic.nb_streams() => i,
            _ => {
                let i = unsafe { ff::av_find_best_stream(ic.0, kind, -1, -1, ptr::null_mut(), 0) };
                av::check(i, "no such stream")? as usize
            }
        };
        let st = ic.stream(index);
        unsafe {
            anyhow::ensure!((*(*st).codecpar).codec_type == kind, "not that kind of stream");
            for i in 0..ic.nb_streams() {
                if i != index {
                    (*ic.stream(i)).discard = ff::AVDiscard::AVDISCARD_ALL;
                }
            }
        }
        // Pictures on the GPU, as the player decodes them (one thread:
        // the GPU does the work); sound on one thread.
        let codec = if let Some(choice) = decode_on {
            super::decoder::open_export_codec(st, choice)?
        } else {
            super::decoder::open_codec(st, 1, None, None)?
        };
        if video {
            let on = codec.hw.as_ref().map_or("software", |h| h.name.as_str());
            log::info!("export: {} from {:.2} s, {} on {on}", path.display(), from, codec.decoder_name);
        }
        let tb = unsafe { (*st).time_base };
        let start = unsafe { (*ic.0).start_time };
        let start = if start == ff::AV_NOPTS_VALUE { 0.0 } else { start as f64 / f64::from(ff::AV_TIME_BASE) };
        let ts = ((start + from) * f64::from(ff::AV_TIME_BASE)) as i64;
        unsafe { ff::avformat_seek_file(ic.0, -1, i64::MIN, ts, ts, 0) };
        Ok(Self {
            piece: usize::MAX,
            ic,
            codec,
            stream: index,
            tb,
            start,
            graph: None,
            ready: Default::default(),
            eof: false,
            from,
            in_software: false,
        })
    }

    /// The GPU turned the stream down (a profile it can't decode): opened
    /// again in software, on threads, from where it began.
    fn reopen_in_software(&mut self) -> anyhow::Result<()> {
        log::info!("export: {} decodes in software", self.codec.decoder_name);
        self.codec = super::decoder::open_codec(self.ic.stream(self.stream), 0, None, None)?;
        self.in_software = true;
        self.graph = None;
        self.ready.clear();
        let ts = ((self.start + self.from) * f64::from(ff::AV_TIME_BASE)) as i64;
        unsafe { ff::avformat_seek_file(self.ic.0, -1, i64::MIN, ts, ts, 0) };
        Ok(())
    }

    /// Decodes on until a filtered frame waits (false: the file ended).
    fn more(&mut self, chain: &dyn Fn(&Frame) -> anyhow::Result<Graph>) -> anyhow::Result<bool> {
        let mut frame = Frame::new();
        let mut packet = Packet::new();
        loop {
            if !self.ready.is_empty() {
                return Ok(true);
            }
            if self.eof {
                return Ok(false);
            }
            let r = unsafe { ff::avcodec_receive_frame(self.codec.ctx.0, frame.0) };
            if r >= 0 {
                if let Some(hw) = &self.codec.hw {
                    if frame.format() == hw.pix_fmt {
                        let mut picture = Frame::new();
                        let ok = super::decoder::download_frame(&frame, &mut picture);
                        frame.unref();
                        if !ok {
                            continue;
                        }
                        frame = picture;
                    } else if !self.in_software {
                        frame.unref();
                        self.reopen_in_software()?;
                        continue;
                    }
                }
                let ts = unsafe { (*frame.0).best_effort_timestamp };
                if ts == ff::AV_NOPTS_VALUE {
                    frame.unref();
                    continue;
                }
                let t = av::ts_to_secs(ts, self.tb) - self.start;
                if self.graph.is_none() {
                    self.graph = Some(chain(&frame)?);
                }
                let graph = self.graph.as_mut().expect("graph");
                // Times go through the graph as milliseconds of file time.
                unsafe { (*frame.0).pts = (t * 1000.0).round() as i64 };
                graph.push(&mut frame)?;
                frame.unref();
                let mut out = Frame::new();
                while graph.pull(&mut out) {
                    let pts = unsafe { (*out.0).pts };
                    let tb = graph.out_time_base();
                    let t = if pts == ff::AV_NOPTS_VALUE { t } else { av::ts_to_secs(pts, tb) };
                    self.ready.push_back((t, out.take()));
                }
                continue;
            }
            if r == ff::AVERROR_EOF {
                self.eof = true;
                continue;
            }
            packet.unref();
            let r = unsafe { ff::av_read_frame(self.ic.0, packet.0) };
            if r < 0 {
                unsafe { ff::avcodec_send_packet(self.codec.ctx.0, ptr::null()) };
                continue;
            }
            if packet.stream_index() == self.stream as i32 {
                unsafe { ff::avcodec_send_packet(self.codec.ctx.0, packet.0) };
            }
        }
    }
}

/// Where pictures are decoded for `encoder`: with NVENC on the NVIDIA card
/// (NVDEC), so one card does both and nothing waits on another GPU;
/// else as playback decodes (`None`).
fn decode_on(encoder: &str) -> Option<super::decoder::HwChoice> {
    if !encoder.contains("nvenc") {
        return None;
    }
    let gpu = super::gpu::list().iter().find(|g| {
        g.vendor == super::gpu::Vendor::Nvidia && g.devices.iter().any(|(api, _)| *api == super::gpu::HwApi::Cuda)
    })?;
    Some((Some(super::gpu::HwApi::Cuda), Some(gpu.id.clone())))
}

/// The output's pictures, piece by piece.
struct Pictures<'a> {
    pieces: &'a [VideoPiece],
    cfg: &'a EngineConfig,
    size: (u32, u32),
    pix_fmt: ff::AVPixelFormat,
    reader: Option<Reader>,
    /// The picture shown last from the reader, with its file time.
    shown: Option<(f64, Frame)>,
    black: Option<Frame>,
    /// A piece whose file couldn't be read: black.
    unreadable: Option<usize>,
    /// The GPU to decode on (`None`: the playback choice).
    decode_on: Option<super::decoder::HwChoice>,
}

impl<'a> Pictures<'a> {
    fn new(
        pieces: &'a [VideoPiece],
        cfg: &'a EngineConfig,
        size: (u32, u32),
        pix_fmt: ff::AVPixelFormat,
        encoder: &str,
    ) -> Self {
        Self {
            pieces,
            cfg,
            size,
            pix_fmt,
            reader: None,
            shown: None,
            black: None,
            unreadable: None,
            decode_on: decode_on(encoder),
        }
    }

    fn frame_at(&mut self, t: f64) -> anyhow::Result<Frame> {
        let Some(index) = self.pieces.iter().position(|p| p.at <= t + 1e-6 && t < p.at + p.length - 1e-6) else {
            return self.black();
        };
        if self.unreadable == Some(index) {
            return self.black();
        }
        let piece = &self.pieces[index];
        let file_t = piece.from + (t - piece.at);
        // Another piece, or this one's file further on than read ahead:
        // opened there.
        let reopen = match &self.reader {
            None => true,
            Some(r) => r.piece != index && !(self.pieces[r.piece].path == piece.path && self.continues(file_t)),
        };
        if reopen {
            let mut reader = match Reader::open(&piece.path, self.cfg, Some(self.decode_on.as_ref()), None, piece.from)
            {
                Ok(reader) => reader,
                Err(e) => {
                    log::warn!("export: no pictures from {}: {e:#}", piece.path.display());
                    self.reader = None;
                    self.shown = None;
                    self.unreadable = Some(index);
                    return self.black();
                }
            };
            reader.piece = index;
            self.reader = Some(reader);
            self.shown = None;
        } else if let Some(r) = self.reader.as_mut() {
            r.piece = index;
        }
        let (w, h) = self.size;
        let pix = self.pix_fmt as c_int;
        let lut = piece.lut.clone();
        let chain = move |f: &Frame| -> anyhow::Result<Graph> {
            let raw = f.raw();
            let sar = if raw.sample_aspect_ratio.num > 0 {
                raw.sample_aspect_ratio
            } else {
                ff::AVRational { num: 1, den: 1 }
            };
            let args = format!(
                "video_size={}x{}:pix_fmt={}:time_base=1/1000:pixel_aspect={}/{}:colorspace={}:range={}",
                raw.width, raw.height, raw.format, sar.num, sar.den, raw.colorspace as c_int, raw.color_range as c_int
            );
            let mut chain = Vec::new();
            if let Some(lut) = &lut {
                chain.push(format!("lut3d=file={}:interp=tetrahedral", super::color::filter_path(lut)));
            }
            chain.push(format!(
                "scale=w={w}:h={h}:force_original_aspect_ratio=decrease:flags=lanczos,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1"
            ));
            chain.push(format!("format={}", av::pix_fmt_name(pix)));
            let threads = std::thread::available_parallelism().map(|n| n.get().min(8) as i32).unwrap_or(4);
            Graph::new("buffer", &args, "buffersink", &chain.join(","), threads)
        };
        let reader = self.reader.as_mut().expect("reader");
        // The last picture at or before the time, half a frame's slack.
        loop {
            let next = reader.ready.front().map(|(t, _)| *t);
            match next {
                Some(nt) if nt <= file_t + 0.001 => {
                    let (nt, f) = reader.ready.pop_front().expect("frame");
                    self.shown = Some((nt, f));
                }
                Some(_) => break,
                None => {
                    if !reader.more(&chain)? {
                        break;
                    }
                }
            }
        }
        // Nothing at or before yet (the piece starts between pictures): the first one.
        if self.shown.is_none()
            && let Some(first) = reader.ready.pop_front()
        {
            self.shown = Some(first);
        }
        match &self.shown {
            Some((_, f)) => f.clone_ref().ok_or_else(|| anyhow::anyhow!("frame copy")),
            None => self.black(),
        }
    }

    /// Whether the open reader goes on to `file_t` (not behind it, not
    /// far ahead: a jump within the file is a seek).
    fn continues(&self, file_t: f64) -> bool {
        let at = self.shown.as_ref().map(|(t, _)| *t).unwrap_or(f64::NEG_INFINITY);
        file_t >= at - 0.001 && file_t - at < 3.0
    }

    fn black(&mut self) -> anyhow::Result<Frame> {
        if self.black.is_none() {
            let f = Frame::new();
            unsafe {
                (*f.0).width = self.size.0 as c_int;
                (*f.0).height = self.size.1 as c_int;
                (*f.0).format = self.pix_fmt as c_int;
                (*f.0).color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
                av::check(ff::av_frame_get_buffer(f.0, 0), "black frame")?;
                let mut lines = [0isize; 4];
                for (i, l) in lines.iter_mut().enumerate() {
                    *l = (*f.0).linesize[i] as isize;
                }
                av::check(
                    ff::av_image_fill_black(
                        (*f.0).data.as_mut_ptr(),
                        lines.as_ptr(),
                        self.pix_fmt,
                        ff::AVColorRange::AVCOL_RANGE_MPEG,
                        self.size.0 as c_int,
                        self.size.1 as c_int,
                    ),
                    "black",
                )?;
            }
            self.black = Some(f);
        }
        self.black.as_ref().and_then(Frame::clone_ref).ok_or_else(|| anyhow::anyhow!("frame copy"))
    }
}

/// The output's sound, piece by piece, as stereo floats at `RATE`.
struct Sound<'a> {
    pieces: &'a [AudioPiece],
    cfg: &'a EngineConfig,
    reader: Option<Reader>,
    /// Samples read from the reader not yet used: (file time of the first, L/R interleaved).
    held: (f64, Vec<f32>),
    /// The piece whose file ended before it did: silence for its rest.
    ended: Option<usize>,
}

impl<'a> Sound<'a> {
    fn new(pieces: &'a [AudioPiece], cfg: &'a EngineConfig) -> Self {
        Self { pieces, cfg, reader: None, held: (0.0, Vec::new()), ended: None }
    }

    /// `count` stereo samples from `t` on, interleaved.
    fn samples(&mut self, t: f64, count: i32) -> anyhow::Result<Vec<f32>> {
        let mut data = vec![0f32; count as usize * 2];
        let mut done = 0usize;
        while done < count as usize {
            let now = t + done as f64 / f64::from(RATE);
            let Some(index) = self.pieces.iter().position(|p| p.at <= now + 1e-6 && now < p.at + p.length - 1e-6)
            else {
                // Silence until the next piece starts (or the end).
                let next = self.pieces.iter().map(|p| p.at).filter(|&a| a > now).fold(f64::INFINITY, f64::min);
                let gap = ((next - now) * f64::from(RATE)).ceil().max(1.0) as usize;
                done += gap.min(count as usize - done);
                continue;
            };
            let piece = self.pieces[index].clone();
            let file_t = piece.from + (now - piece.at);
            let end_here = (((piece.at + piece.length - now) * f64::from(RATE)).floor().max(1.0)) as usize;
            let want = (count as usize - done).min(end_here);
            if self.ended == Some(index) {
                done += want;
                continue;
            }
            let fresh = match &self.reader {
                None => true,
                Some(r) => {
                    let held_end = self.held.0 + (self.held.1.len() / 2) as f64 / f64::from(RATE);
                    r.piece != index
                        && !(self.pieces[r.piece].path == piece.path
                            && (file_t - held_end).abs() < 0.05
                            && self.pieces[r.piece].stream == piece.stream
                            && self.pieces[r.piece].channel == piece.channel)
                }
            };
            if fresh {
                match Reader::open(&piece.path, self.cfg, None, piece.stream, piece.from) {
                    Ok(mut r) => {
                        r.piece = index;
                        self.reader = Some(r);
                    }
                    Err(e) => {
                        log::warn!("export: no sound from {}: {e:#}", piece.path.display());
                        self.reader = None;
                        self.ended = Some(index);
                        done += want;
                        continue;
                    }
                }
                self.held = (file_t, Vec::new());
            } else if let Some(r) = self.reader.as_mut() {
                r.piece = index;
            }
            let channel = piece.channel;
            let chain = move |f: &Frame| -> anyhow::Result<Graph> {
                let raw = f.raw();
                let rate = raw.sample_rate;
                let layout = av::channel_layout_name(&raw.ch_layout);
                let args = format!(
                    "time_base=1/1000:sample_rate={rate}:sample_fmt={}:channel_layout={layout}",
                    av::sample_fmt_name(raw.format)
                );
                // One channel, or a mono file: the same in both (a mono
                // centre would be mixed in 3 dB lower).
                let pick = match channel {
                    Some(c) => format!("pan=stereo|c0=c{c}|c1=c{c},"),
                    None if raw.ch_layout.nb_channels == 1 => "pan=stereo|c0=c0|c1=c0,".to_owned(),
                    None => String::new(),
                };
                let chain = format!(
                    "{pick}aresample={RATE},aformat=sample_fmts=flt:sample_rates={RATE}:channel_layouts=stereo"
                );
                Graph::new("abuffer", &args, "abuffersink", &chain, 1)
            };
            // Fill `held` until it reaches past what is wanted.
            let mut ended = false;
            loop {
                let held_end = self.held.0 + (self.held.1.len() / 2) as f64 / f64::from(RATE);
                if held_end >= file_t + want as f64 / f64::from(RATE) - 1e-6 {
                    break;
                }
                let Some(reader) = self.reader.as_mut() else { break };
                match reader.ready.pop_front() {
                    Some((ft, f)) => {
                        let n = f.nb_samples() as usize;
                        let ptr = unsafe { (*f.0).data[0] as *const f32 };
                        let s = unsafe { std::slice::from_raw_parts(ptr, n * 2) };
                        if self.held.1.is_empty() {
                            self.held.0 = ft;
                        }
                        self.held.1.extend_from_slice(s);
                    }
                    None => {
                        if !reader.more(&chain)? {
                            ended = true;
                            break;
                        }
                    }
                }
            }
            // Take from `held` what lies at file_t.., silence for what
            // it lacks.
            let skip = ((file_t - self.held.0) * f64::from(RATE)).round();
            if skip > 0.0 {
                let skip = (skip as usize * 2).min(self.held.1.len());
                self.held.1.drain(..skip);
                self.held.0 = file_t;
            }
            let lead = if skip < 0.0 { ((-skip) as usize).min(want) } else { 0 };
            let take = (want - lead).min(self.held.1.len() / 2);
            let dst = &mut data[(done + lead) * 2..(done + lead + take) * 2];
            dst.copy_from_slice(&self.held.1[..take * 2]);
            self.held.1.drain(..take * 2);
            self.held.0 += take as f64 / f64::from(RATE);
            done += want;
            if ended && take < want - lead {
                self.reader = None;
                self.ended = Some(index);
            }
        }
        Ok(data)
    }
}

/// Interleaved stereo floats as a frame for the encoder: planar floats
/// (AAC, MP3), interleaved floats (Opus) or 32-bit integers (24-bit PCM, FLAC).
fn to_frame(data: &[f32], count: i32, fmt: ff::AVSampleFormat) -> anyhow::Result<Frame> {
    let f = Frame::new();
    unsafe {
        (*f.0).nb_samples = count;
        (*f.0).sample_rate = RATE;
        ff::av_channel_layout_default(&mut (*f.0).ch_layout, 2);
        (*f.0).format = fmt as c_int;
        av::check(ff::av_frame_get_buffer(f.0, 0), "audio frame")?;
        let n = count as usize;
        if fmt == ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP {
            let l = std::slice::from_raw_parts_mut((*f.0).data[0] as *mut f32, n);
            let r = std::slice::from_raw_parts_mut((*f.0).data[1] as *mut f32, n);
            for i in 0..n {
                l[i] = data[i * 2];
                r[i] = data[i * 2 + 1];
            }
        } else if fmt == ff::AVSampleFormat::AV_SAMPLE_FMT_FLT {
            std::slice::from_raw_parts_mut((*f.0).data[0] as *mut f32, n * 2).copy_from_slice(&data[..n * 2]);
        } else {
            let d = std::slice::from_raw_parts_mut((*f.0).data[0] as *mut i32, n * 2);
            for (o, s) in d.iter_mut().zip(data) {
                *o = (s.clamp(-1.0, 1.0) * 2_147_483_392.0) as i32;
            }
        }
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NAVP_EXPORT_A / NAVP_EXPORT_B: two video files; NAVP_EXPORT_OUT: the
    /// output (its extension picks the codec: .mp4 HEVC, .mkv AV1, .mov ProRes).
    /// 4 s of A, a 1 s gap, 4 s of B from its 10th second; A's sound all along.
    #[test]
    fn audio_codecs_by_container() {
        // What FFmpeg's muxers take (and this FFmpeg can encode).
        let mov = AudioCodec::available(Container::Mov);
        assert!(!mov.contains(&AudioCodec::Flac) && !mov.contains(&AudioCodec::Opus));
        assert!(mov.contains(&AudioCodec::Pcm));
        for container in [Container::Mp4, Container::Mkv] {
            let all = AudioCodec::available(container);
            for codec in [AudioCodec::Aac, AudioCodec::Flac, AudioCodec::Pcm] {
                assert!(all.contains(&codec), "{codec:?} in {container:?}");
            }
        }
    }

    #[test]
    #[ignore]
    fn export_of_real_files() -> anyhow::Result<()> {
        let a = PathBuf::from(std::env::var("NAVP_EXPORT_A")?);
        let b = PathBuf::from(std::env::var("NAVP_EXPORT_B")?);
        let out = PathBuf::from(std::env::var("NAVP_EXPORT_OUT")?);
        // .mp4 HEVC, .mkv AV1, .mov ProRes; the first encoder that works
        // (the GPU's), 10-bit.
        let (codec, container) = match out.extension().and_then(|e| e.to_str()) {
            Some("mov") => (VideoCodec::ProRes, Container::Mov),
            Some("mkv") => (VideoCodec::Av1, Container::Mkv),
            _ => (VideoCodec::Hevc, Container::Mp4),
        };
        let encoder = codec.usable().first().map(|e| e.name).ok_or_else(|| anyhow::anyhow!("no encoder"))?;
        eprintln!("encoder {encoder}");
        let spec = ExportSpec {
            video: vec![
                VideoPiece { path: a.clone(), at: 0.0, from: 0.0, length: 4.0, lut: None },
                VideoPiece { path: b, at: 5.0, from: 10.0, length: 4.0, lut: None },
            ],
            audio: vec![AudioPiece { path: a, at: 0.0, from: 0.0, length: 9.0, stream: None, channel: None }],
            out: out.clone(),
            size: (1280, 720),
            fps: (25, 1),
            duration: 9.0,
            codec,
            encoder,
            container,
            ten_bit: true,
            quality: Quality::VeryHigh,
            audio_codec: match std::env::var("NAVP_EXPORT_AUDIO").as_deref() {
                Ok("flac") => AudioCodec::Flac,
                Ok("pcm") => AudioCodec::Pcm,
                Ok("mp3") => AudioCodec::Mp3,
                Ok("opus") => AudioCodec::Opus,
                _ => AudioCodec::default_for(container),
            },
        };
        let big = std::env::var("NAVP_EXPORT_4K").is_ok();
        let spec = if big {
            // 60 s of A at 2160p.
            let mut spec = spec;
            spec.video =
                vec![VideoPiece { path: spec.audio[0].path.clone(), at: 0.0, from: 0.0, length: 60.0, lut: None }];
            spec.audio[0].length = 60.0;
            spec.duration = 60.0;
            spec.size = (3840, 2160);
            spec
        } else {
            spec
        };
        let started = std::time::Instant::now();
        run(&spec, &EngineConfig::default(), &AtomicBool::new(false), &|_| {})?;
        eprintln!("exported in {:.1} s", started.elapsed().as_secs_f64());
        assert!(std::fs::metadata(&out)?.len() > 10_000);
        Ok(())
    }
}
