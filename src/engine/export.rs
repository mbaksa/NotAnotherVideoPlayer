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
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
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
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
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
    /// ProRes 4444: with alpha.
    ProRes4444,
    /// FFV1: lossless, with alpha.
    Ffv1,
    /// A PNG a picture: lossless, with alpha, 8 or 16 bits.
    Png,
    /// A JPEG a picture.
    Jpeg,
}

impl VideoCodec {
    /// HEVC first: the usual choice.
    pub const ALL: [VideoCodec; 8] = [
        VideoCodec::Hevc,
        VideoCodec::Av1,
        VideoCodec::H264,
        VideoCodec::ProRes,
        VideoCodec::ProRes4444,
        VideoCodec::Ffv1,
        VideoCodec::Png,
        VideoCodec::Jpeg,
    ];

    /// Whether it can carry transparency.
    pub fn alpha(self) -> bool {
        matches!(self, Self::ProRes4444 | Self::Ffv1 | Self::Png)
    }

    /// Whether the quality levels mean anything (FFV1 is lossless).
    pub fn has_quality(self) -> bool {
        !matches!(self, Self::Ffv1 | Self::Png)
    }

    /// A picture a file ([`Container::Images`]): the pictures' extension.
    pub fn picture_extension(self) -> Option<&'static str> {
        match self {
            Self::Png => Some("png"),
            Self::Jpeg => Some("jpg"),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
            Self::H264 => "H.264",
            Self::ProRes => "ProRes 422",
            Self::ProRes4444 => "ProRes 4444",
            Self::Ffv1 => "FFV1",
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
        }
    }

    /// The containers it goes in, the usual one first.
    pub fn containers(self) -> &'static [Container] {
        match self {
            Self::Hevc | Self::H264 => &[Container::Mp4, Container::Mov, Container::Mkv],
            Self::Av1 => &[Container::Mp4, Container::Mkv],
            Self::ProRes | Self::ProRes4444 => &[Container::Mov, Container::Mkv],
            Self::Ffv1 => &[Container::Mkv],
            Self::Png | Self::Jpeg => &[Container::Images],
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
            e("hevc_vaapi", "VAAPI", true),
            e("hevc_videotoolbox", "Apple (VideoToolbox)", true),
            e("hevc_amf", "AMD (AMF)", true),
            e("hevc_mf", "Windows (Media Foundation)", true),
            e("libx265", "Software (x265)", false),
        ];
        const AV1: &[EncoderInfo] = &[
            e("av1_nvenc", "NVIDIA (NVENC)", true),
            e("av1_vaapi", "VAAPI", true),
            e("av1_amf", "AMD (AMF)", true),
            e("av1_mf", "Windows (Media Foundation)", true),
            e("libsvtav1", "Software (SVT-AV1)", false),
        ];
        const H264: &[EncoderInfo] = &[
            e("h264_nvenc", "NVIDIA (NVENC)", true),
            e("h264_vaapi", "VAAPI", true),
            e("h264_videotoolbox", "Apple (VideoToolbox)", true),
            e("h264_amf", "AMD (AMF)", true),
            e("h264_mf", "Windows (Media Foundation)", true),
            e("libx264", "Software (x264)", false),
        ];
        const PRORES: &[EncoderInfo] = &[e("prores_ks", "Software", false)];
        const FFV1: &[EncoderInfo] = &[e("ffv1", "Software", false)];
        const PNG: &[EncoderInfo] = &[e("png", "Software", false)];
        const JPEG: &[EncoderInfo] = &[e("mjpeg", "Software", false)];
        match self {
            Self::Hevc => HEVC,
            Self::Av1 => AV1,
            Self::H264 => H264,
            Self::ProRes | Self::ProRes4444 => PRORES,
            Self::Ffv1 => FFV1,
            Self::Png => PNG,
            Self::Jpeg => JPEG,
        }
    }

    /// Whether it can be 10-bit (ProRes always is; PNG: 16-bit).
    pub fn ten_bit_choice(self) -> bool {
        matches!(self, Self::Hevc | Self::Av1 | Self::Ffv1 | Self::Png)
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
                    Self::ProRes | Self::ProRes4444 | Self::Ffv1 | Self::Png => true,
                    Self::H264 | Self::Jpeg => false,
                    _ => !info.hardware || probe(info.name, true),
                };
                (!info.hardware || probe(info.name, false) || ten_bit).then_some(Usable {
                    name: info.name,
                    // VAAPI by the GPU it encodes on.
                    label: match vaapi_gpu(info.name).map(|g| g.vendor) {
                        Some(super::gpu::Vendor::Intel) => "Intel (VAAPI)",
                        Some(super::gpu::Vendor::Amd) => "AMD (VAAPI)",
                        Some(_) => "GPU (VAAPI)",
                        None => info.label,
                    },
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
    let ok =
        if is_vaapi(name) { vaapi_gpu_probed(name, ten_bit).is_some() } else { unsafe { opens(name, ten_bit, None) } };
    log::debug!("export: {name} {} {}", if ten_bit { "10-bit" } else { "8-bit" }, if ok { "works" } else { "refused" });
    TRIED.lock().get_or_insert_with(HashMap::new).insert((name, ten_bit), ok);
    ok
}

fn is_vaapi(name: &str) -> bool {
    name.ends_with("_vaapi")
}

/// Whether encoder `name` opens at 1280×720 (`gpu`: a VAAPI device).
unsafe fn opens(name: &str, ten_bit: bool, gpu: Option<&str>) -> bool {
    unsafe {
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
                let upload = match gpu {
                    Some(device) => match HwUpload::new(device, (1280, 720), gpu_pix_fmt(ten_bit)) {
                        Ok(up) => {
                            c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
                            c.hw_frames_ctx = ff::av_buffer_ref(up.frames);
                            Some(up)
                        }
                        Err(_) => return false,
                    },
                    None => None,
                };
                let ok = ff::avcodec_open2(ctx.0, codec, ptr::null_mut()) >= 0;
                drop(ctx);
                drop(upload);
                ok
            }
        }
    }
}

/// The GPU VAAPI encoder `name` works on (8- or 10-bit), found once: the
/// first one (not NVIDIA's, whose VAAPI driver only decodes) it opens on.
fn vaapi_gpu_probed(name: &'static str, ten_bit: bool) -> Option<&'static super::gpu::Gpu> {
    use std::collections::HashMap;
    /// (encoder, 10-bit) → the GPU's place in `gpu::list`.
    type Found = HashMap<(&'static str, bool), Option<usize>>;
    static FOUND: parking_lot::Mutex<Option<Found>> = parking_lot::Mutex::new(None);
    if let Some(&found) = FOUND.lock().get_or_insert_with(HashMap::new).get(&(name, ten_bit)) {
        return found.map(|i| &super::gpu::list()[i]);
    }
    let found = super::gpu::list().iter().position(|g| {
        g.vendor != super::gpu::Vendor::Nvidia
            && g.device(super::gpu::HwApi::Vaapi).is_some_and(|device| unsafe { opens(name, ten_bit, Some(device)) })
    });
    FOUND.lock().get_or_insert_with(HashMap::new).insert((name, ten_bit), found);
    found.map(|i| &super::gpu::list()[i])
}

/// The GPU a VAAPI encoder works on (its 10-bit one first), if it is one.
fn vaapi_gpu(name: &'static str) -> Option<&'static super::gpu::Gpu> {
    if !is_vaapi(name) {
        return None;
    }
    vaapi_gpu_probed(name, true).or_else(|| vaapi_gpu_probed(name, false))
}

/// A device reference, let go when dropped.
struct DeviceRef(*mut ff::AVBufferRef);

impl Drop for DeviceRef {
    fn drop(&mut self) {
        unsafe { ff::av_buffer_unref(&mut self.0) };
    }
}

/// Surfaces on a GPU (VAAPI, CUDA) that pictures in system memory are
/// uploaded into for its encoder.
struct HwUpload {
    device: *mut ff::AVBufferRef,
    frames: *mut ff::AVBufferRef,
}

impl HwUpload {
    /// On VAAPI device `device` (its render node), opened for this.
    fn new(device: &str, size: (u32, u32), sw: ff::AVPixelFormat) -> anyhow::Result<Self> {
        unsafe {
            let mut dev = ptr::null_mut();
            let name = av::cstr(device);
            av::check(
                ff::av_hwdevice_ctx_create(
                    &mut dev,
                    ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                    name.as_ptr(),
                    ptr::null_mut(),
                    0,
                ),
                "VAAPI device",
            )?;
            Self::on(dev, ff::AVPixelFormat::AV_PIX_FMT_VAAPI, size, sw, 20)
        }
    }

    /// On `device` (a reference this takes over), as `hw` frames.
    fn on(
        device: *mut ff::AVBufferRef,
        hw: ff::AVPixelFormat,
        (w, h): (u32, u32),
        sw: ff::AVPixelFormat,
        pool: c_int,
    ) -> anyhow::Result<Self> {
        unsafe {
            let up = HwUpload { device, frames: ff::av_hwframe_ctx_alloc(device) };
            anyhow::ensure!(!up.frames.is_null(), "GPU frames");
            let fc = &mut *((*up.frames).data as *mut ff::AVHWFramesContext);
            fc.format = hw;
            fc.sw_format = sw;
            fc.width = w as c_int;
            fc.height = h as c_int;
            fc.initial_pool_size = pool;
            av::check(ff::av_hwframe_ctx_init(up.frames), "GPU frames")?;
            Ok(up)
        }
    }

    /// `frame` copied onto a surface, for the encoder.
    fn upload(&self, frame: &Frame) -> anyhow::Result<Frame> {
        let hw = Frame::new();
        unsafe {
            av::check(ff::av_hwframe_get_buffer(self.frames, hw.0, 0), "VAAPI surface")?;
            av::check(ff::av_hwframe_transfer_data(hw.0, frame.0, 0), "upload")?;
            av::check(ff::av_frame_copy_props(hw.0, frame.0), "frame")?;
        }
        Ok(hw)
    }
}

impl Drop for HwUpload {
    fn drop(&mut self) {
        unsafe {
            ff::av_buffer_unref(&mut self.frames);
            ff::av_buffer_unref(&mut self.device);
        }
    }
}

fn gpu_pix_fmt(ten_bit: bool) -> ff::AVPixelFormat {
    if ten_bit { ff::AVPixelFormat::AV_PIX_FMT_P010LE } else { ff::AVPixelFormat::AV_PIX_FMT_NV12 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Container {
    Mp4,
    Mov,
    Mkv,
    /// A picture a file, numbered, in a folder of their own (the
    /// output's path), the sound beside them as a WAV.
    Images,
}

impl Container {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4",
            Self::Mov => "MOV",
            Self::Mkv => "MKV",
            Self::Images => "Image sequence",
        }
    }

    /// The output file's extension (none: a folder of pictures).
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Mkv => "mkv",
            Self::Images => "",
        }
    }

    fn muxer(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Mkv => "matroska",
            Self::Images => "image2",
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
            // Pictures: the sound as a WAV beside them.
            .filter(|a| container != Container::Images || *a == Self::Pcm)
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

/// Everything an export needs; kept on disk while it waits (the queue
/// carries on after a restart).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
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
    #[serde(deserialize_with = "known_encoder")]
    pub encoder: EncoderName,
    pub container: Container,
    pub ten_bit: bool,
    pub quality: Quality,
    pub audio_codec: AudioCodec,
    /// Keep transparency (a codec with alpha): gaps and borders transparent too.
    pub alpha: bool,
    /// What transparent pictures, gaps and borders are laid over when the
    /// output doesn't keep alpha.
    pub backdrop: super::Backdrop,
    /// Also write the alpha channel as a picture of its own (a matte, white
    /// where opaque) beside the output ([`matte_path`]), with the same
    /// codec.
    pub matte: bool,
    /// Not rendered: a stretch of a file copied as it is (see
    /// [`ExportSpec::lossless`]); the fields above are then unused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<LosslessCopy>,
    /// Pictures enlarged to the output go through this GPU upscaler
    /// (libplacebo, Vulkan); `None`: Lanczos (swscale, or `scale_cuda`).
    /// Pictures that aren't enlarged are always resized with Lanczos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upscaler: Option<super::Upscaler>,
}

/// A stretch of `source` copied without recompression, `from` (a keyframe)
/// to `to`, in player times.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct LosslessCopy {
    pub source: PathBuf,
    pub from: f64,
    pub to: f64,
    /// Subtitle files added.
    #[serde(default)]
    pub subtitles: Vec<PathBuf>,
}

impl ExportSpec {
    /// A copy of `source` from `from` to `to` into `out`, without
    /// recompression ([`super::lossless::remux`]).
    pub fn lossless(source: PathBuf, out: PathBuf, from: f64, to: f64, subtitles: Vec<PathBuf>) -> Self {
        Self {
            video: Vec::new(),
            audio: Vec::new(),
            out,
            size: (0, 0),
            fps: (25, 1),
            duration: to - from,
            codec: VideoCodec::ProRes,
            encoder: "prores_ks",
            container: Container::Mov,
            ten_bit: false,
            quality: Quality::VeryHigh,
            audio_codec: AudioCodec::Pcm,
            alpha: false,
            backdrop: super::Backdrop::Black,
            matte: false,
            copy: Some(LosslessCopy { source, from, to, subtitles }),
            upscaler: None,
        }
    }
}

/// An encoder's FFmpeg name (an alias, so serde doesn't take the field
/// for one borrowed from its input).
pub type EncoderName = &'static str;

/// An encoder name read back: one of those NAVP knows.
fn known_encoder<'de, D: serde::Deserializer<'de>>(d: D) -> Result<&'static str, D::Error> {
    let name = <String as serde::Deserialize>::deserialize(d)?;
    VideoCodec::ALL
        .iter()
        .flat_map(|c| c.encoders().iter())
        .map(|e| e.name)
        .find(|n| *n == name)
        .ok_or_else(|| serde::de::Error::custom(format!("unknown encoder {name}")))
}

/// Where the matte of `out` goes: `<name> matte.<ext>` beside it.
pub fn matte_path(out: &Path) -> PathBuf {
    let stem = out.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    match out.extension() {
        Some(ext) => out.with_file_name(format!("{stem} matte.{}", ext.to_string_lossy())),
        // A folder of pictures: the matte's pictures in one beside it.
        None => out.with_file_name(format!("{stem} matte")),
    }
}

/// An image sequence's pictures in folder `dir`: `<folder name>_000000.<ext>`
/// on (numbered from 0, as NAVP counts frames), as FFmpeg's pattern.
fn picture_pattern(dir: &Path, ext: &str) -> PathBuf {
    let stem = dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    dir.join(format!("{}_%06d.{ext}", stem.replace('%', "%%")))
}

/// An image sequence's sound: `<folder name>.wav` in it.
fn sound_beside(dir: &Path) -> PathBuf {
    let stem = dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    dir.join(format!("{stem}.wav"))
}

/// Deletes what an image sequence export wrote into `dir` (its pictures
/// and sound, nothing else), and the folder when that leaves it empty.
fn remove_pictures(dir: &Path, ext: &str) {
    let stem = dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ours = |name: &str| {
        name == format!("{stem}.wav")
            || name
                .strip_prefix(&format!("{stem}_"))
                .and_then(|r| r.strip_suffix(&format!(".{ext}")))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if ours(&entry.file_name().to_string_lossy()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let _ = std::fs::remove_dir(dir);
}

const RATE: i32 = 48_000;

/// Renders `spec`; `progress` gets 0..1. Stopped by `stop` (the output is
/// deleted then, as after a failure).
pub fn run(spec: &ExportSpec, cfg: &EngineConfig, stop: &AtomicBool, progress: &dyn Fn(f64)) -> anyhow::Result<()> {
    if let Some(copy) = &spec.copy {
        return super::lossless::remux(&copy.source, &spec.out, copy.from, copy.to, &copy.subtitles, stop, progress)
            .map(|_| ());
    }
    let result = render(spec, cfg, stop, progress);
    if result.is_err() {
        match spec.codec.picture_extension().filter(|_| spec.container == Container::Images) {
            Some(ext) => {
                remove_pictures(&spec.out, ext);
                if spec.matte {
                    remove_pictures(&matte_path(&spec.out), ext);
                }
            }
            None => {
                let _ = std::fs::remove_file(&spec.out);
                if spec.matte {
                    let _ = std::fs::remove_file(matte_path(&spec.out));
                }
            }
        }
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
    /// VAAPI: pictures go onto its surfaces first.
    upload: Option<HwUpload>,
}

/// The output format's encoder pixel format for `spec` (`alpha`: the
/// picture keeps its alpha).
fn encoder_pix_fmt(spec: &ExportSpec, alpha: bool) -> ff::AVPixelFormat {
    use ff::AVPixelFormat::*;
    // GPU encoders take NV12/P010 (VAAPI surfaces nothing else).
    let software = spec.encoder.starts_with("lib")
        || matches!(
            spec.codec,
            VideoCodec::ProRes | VideoCodec::ProRes4444 | VideoCodec::Ffv1 | VideoCodec::Png | VideoCodec::Jpeg
        );
    match (spec.codec, spec.ten_bit) {
        (VideoCodec::Png, true) if alpha => AV_PIX_FMT_RGBA64BE,
        (VideoCodec::Png, true) => AV_PIX_FMT_RGB48BE,
        (VideoCodec::Png, false) if alpha => AV_PIX_FMT_RGBA,
        (VideoCodec::Png, false) => AV_PIX_FMT_RGB24,
        // Full range (JPEG's own), 4:4:4 at the top.
        (VideoCodec::Jpeg, _) if spec.quality == Quality::NearLossless => AV_PIX_FMT_YUV444P,
        (VideoCodec::Jpeg, _) => AV_PIX_FMT_YUV420P,
        (VideoCodec::ProRes, _) => AV_PIX_FMT_YUV422P10LE,
        (VideoCodec::ProRes4444, _) if alpha => AV_PIX_FMT_YUVA444P10LE,
        (VideoCodec::ProRes4444, _) => AV_PIX_FMT_YUV444P10LE,
        (VideoCodec::Ffv1, _) if alpha => AV_PIX_FMT_YUVA420P10LE,
        (VideoCodec::Ffv1, true) => AV_PIX_FMT_YUV420P10LE,
        (VideoCodec::Ffv1, false) => AV_PIX_FMT_YUV420P,
        (_, ten) if !software => gpu_pix_fmt(ten && spec.codec.ten_bit_choice()),
        (VideoCodec::H264, _) | (_, false) => AV_PIX_FMT_YUV420P,
        (_, true) => AV_PIX_FMT_YUV420P10LE,
    }
}

/// An output file opened for writing, its streams added by the caller.
fn open_output(path: &Path, container: Container) -> anyhow::Result<(Output, bool)> {
    open_output_as(path, container.muxer())
}

fn open_output_as(path: &Path, muxer: &str) -> anyhow::Result<(Output, bool)> {
    let cpath = av::cstr(&path.to_string_lossy());
    let muxer = av::cstr(muxer);
    let mut out = Output { ctx: ptr::null_mut(), opened: false };
    av::check(
        unsafe { ff::avformat_alloc_output_context2(&mut out.ctx, ptr::null(), muxer.as_ptr(), cpath.as_ptr()) },
        "output",
    )?;
    anyhow::ensure!(!out.ctx.is_null(), "no output format for {}", path.display());
    let global = unsafe { (*(*out.ctx).oformat).flags & ff::AVFMT_GLOBALHEADER as c_int != 0 };
    Ok((out, global))
}

fn write_header(out: &mut Output, path: &Path, container: Option<Container>) -> anyhow::Result<()> {
    let cpath = av::cstr(&path.to_string_lossy());
    unsafe {
        if (*(*out.ctx).oformat).flags & ff::AVFMT_NOFILE as c_int == 0 {
            av::check(ff::avio_open(&mut (*out.ctx).pb, cpath.as_ptr(), ff::AVIO_FLAG_WRITE as c_int), "open output")?;
            out.opened = true;
        }
        let mut opts = Dict::new();
        match container {
            Some(Container::Mp4 | Container::Mov) => opts.set("movflags", "+faststart"),
            // Numbered from 0, as NAVP counts frames.
            Some(Container::Images) => opts.set("start_number", "0"),
            Some(Container::Mkv) | None => {}
        }
        av::check(ff::avformat_write_header(out.ctx, &mut opts.0), "write header")?;
    }
    Ok(())
}

/// Turns the pictures (with alpha) into what an encoder takes: the
/// picture laid over black, or its alpha alone.
struct Convert {
    chain: String,
    graph: Option<Graph>,
}

impl Convert {
    fn new(chain: String) -> Self {
        Self { chain, graph: None }
    }

    fn apply(&mut self, frame: &Frame) -> anyhow::Result<Frame> {
        if self.graph.is_none() {
            let raw = frame.raw();
            let args = format!(
                "video_size={}x{}:pix_fmt={}:time_base=1/1000:pixel_aspect=1/1:colorspace={}:range={}",
                raw.width, raw.height, raw.format, raw.colorspace as c_int, raw.color_range as c_int
            );
            self.graph = Some(Graph::new("buffer", &args, "buffersink", &self.chain, 1)?);
        }
        let graph = self.graph.as_mut().expect("graph");
        let mut input = frame.clone_ref().ok_or_else(|| anyhow::anyhow!("frame copy"))?;
        graph.push(&mut input)?;
        let mut out = Frame::new();
        anyhow::ensure!(graph.pull(&mut out), "conversion gave no picture");
        Ok(out)
    }
}

/// Lays YUVA 4:4:4 10-bit pictures (BT.709, video range) over a backdrop.
struct Underlay {
    /// The two colors (a checkerboard's squares; one color twice) as Y, Cb, Cr.
    colors: [[u16; 3]; 2],
    /// A checkerboard square's side in pixels (one color: so large there is one).
    square: usize,
}

impl Underlay {
    fn new(backdrop: super::Backdrop, height: u32) -> Self {
        let (a, b) = super::alpha::backdrop_colors(backdrop);
        let yuv = |c: [u8; 3]| {
            let [r, g, b] = c.map(|v| f64::from(v) / 255.0);
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let (cb, cr) = ((b - y) / 1.8556, (r - y) / 1.5748);
            [64.0 + 876.0 * y, 512.0 + 896.0 * cb, 512.0 + 896.0 * cr].map(|v| v.round().clamp(0.0, 1023.0) as u16)
        };
        let checker = backdrop == super::Backdrop::Checkerboard;
        // As the player's 16 px squares at 1080 lines.
        let square = if checker { (height as usize * 16 / 1080).max(4) } else { usize::MAX };
        Self { colors: [yuv(a), yuv(b)], square }
    }

    /// `frame` (YUVA444P10) over the backdrop, as YUV444P10.
    fn under(&self, frame: &Frame) -> anyhow::Result<Frame> {
        let src = frame.raw();
        anyhow::ensure!(
            src.format == ff::AVPixelFormat::AV_PIX_FMT_YUVA444P10LE as c_int,
            "pictures with alpha expected"
        );
        let (w, h) = (src.width as usize, src.height as usize);
        let out = Frame::new();
        unsafe {
            (*out.0).format = ff::AVPixelFormat::AV_PIX_FMT_YUV444P10LE as c_int;
            (*out.0).width = src.width;
            (*out.0).height = src.height;
            av::check(ff::av_frame_get_buffer(out.0, 0), "frame")?;
            ff::av_frame_copy_props(out.0, frame.0);
        }
        let dst = out.raw();
        let plane = |data: *mut u8, stride: c_int| (data as usize, stride as usize / 2);
        let alpha = plane(src.data[3], src.linesize[3]);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
        let rows = h.div_ceil(threads);
        std::thread::scope(|scope| {
            for p in 0..3 {
                let from = plane(src.data[p], src.linesize[p]);
                let to = plane(dst.data[p], dst.linesize[p]);
                for start in (0..h).step_by(rows.max(1)) {
                    let end = (start + rows).min(h);
                    scope.spawn(move || {
                        for y in start..end {
                            // SAFETY: rows of planes `w` samples wide; each
                            // thread writes its own rows.
                            let (s, a, d) = unsafe {
                                (
                                    std::slice::from_raw_parts((from.0 as *const u16).add(y * from.1), w),
                                    std::slice::from_raw_parts((alpha.0 as *const u16).add(y * alpha.1), w),
                                    std::slice::from_raw_parts_mut((to.0 as *mut u16).add(y * to.1), w),
                                )
                            };
                            for x in 0..w {
                                let square = (x / self.square + y / self.square) & 1;
                                let bg = u32::from(self.colors[square][p]);
                                let al = u32::from(a[x].min(1023));
                                d[x] = ((u32::from(s[x]) * al + bg * (1023 - al) + 511) / 1023) as u16;
                            }
                        }
                    });
                }
            }
        });
        Ok(out)
    }
}

fn render(spec: &ExportSpec, cfg: &EngineConfig, stop: &AtomicBool, progress: &dyn Fn(f64)) -> anyhow::Result<()> {
    anyhow::ensure!(spec.duration > 0.0, "nothing to export");
    let (w, h) = (spec.size.0 & !1, spec.size.1 & !1);
    anyhow::ensure!(w >= 16 && h >= 16, "output size too small");
    let fps = ff::AVRational { num: spec.fps.0.max(1), den: spec.fps.1.max(1) };
    let keep_alpha = spec.alpha && spec.codec.alpha();
    // Pictures with alpha are made when anything keeps it, or they go over
    // a backdrop other than black (borders and gaps too); each output then
    // converts them. Over black, the reader lays them over at once.
    let work_alpha = keep_alpha || spec.matte || spec.backdrop != super::Backdrop::Black;
    let pix_fmt = encoder_pix_fmt(spec, keep_alpha);
    // Pictures (PNG, JPEG) are made as video (BT.709, video range, 4:4:4
    // 10-bit) and turned into their RGB or full-range YUV last (`finish`).
    let images = spec.container == Container::Images;
    let picture_ext = spec.codec.picture_extension().filter(|_| images);
    let made_fmt = match (images, keep_alpha) {
        (false, _) => pix_fmt,
        (true, true) => ff::AVPixelFormat::AV_PIX_FMT_YUVA444P10LE,
        (true, false) => ff::AVPixelFormat::AV_PIX_FMT_YUV444P10LE,
    };
    let to_pictures = |fmt: ff::AVPixelFormat| match spec.codec {
        // JPEG's usual YUV: BT.601, full range (what every viewer assumes).
        VideoCodec::Jpeg => format!(
            "scale=in_color_matrix=bt709:in_range=tv:out_color_matrix=bt601:out_range=pc,format={}",
            av::pix_fmt_name(fmt as c_int)
        ),
        _ => format!("scale=in_color_matrix=bt709:in_range=tv:out_range=pc,format={}", av::pix_fmt_name(fmt as c_int)),
    };
    let mut finish = images.then(|| Convert::new(to_pictures(pix_fmt)));
    // NVENC: on the decoders' CUDA device, so their pictures stay on the GPU.
    let cuda = spec
        .encoder
        .contains("nvenc")
        .then(|| decode_on(spec.encoder))
        .flatten()
        .and_then(|choice| super::decoder::export_cuda_device(&choice))
        .map(DeviceRef);
    let cuda_ptr = cuda.as_ref().map(|d| d.0);
    // Pictures go into a folder of their own, numbered.
    let target = |path: &Path| -> anyhow::Result<PathBuf> {
        Ok(match picture_ext {
            Some(ext) => {
                std::fs::create_dir_all(path)?;
                picture_pattern(path, ext)
            }
            None => path.to_path_buf(),
        })
    };
    let out_file = target(&spec.out)?;
    let (mut out, global) = open_output(&out_file, spec.container)?;
    let video = open_video_encoder(out.ctx, spec, (w, h), fps, pix_fmt, global, cuda_ptr)?;
    // Nothing to hear (pictures alone): no sound track at all. Pictures'
    // sound: a WAV beside them.
    let mut sound_out = None;
    let audio = match (spec.audio.is_empty(), images) {
        (true, _) => None,
        (false, false) => Some(open_audio_encoder(out.ctx, spec.audio_codec, global)?),
        (false, true) => {
            let wav = sound_beside(&spec.out);
            let (mut o, global) = open_output_as(&wav, "wav")?;
            let enc = open_audio_encoder(o.ctx, AudioCodec::Pcm, global)?;
            write_header(&mut o, &wav, None)?;
            sound_out = Some(o);
            Some(enc)
        }
    };
    write_header(&mut out, &out_file, Some(spec.container))?;
    let sound_ctx = sound_out.as_ref().map_or(out.ctx, |o| o.ctx);
    let mut matte = None;
    if spec.matte {
        let matte_file = target(&matte_path(&spec.out))?;
        let (mut m, global) = open_output(&matte_file, spec.container)?;
        // Alpha is full range: white where opaque.
        let (fmt, chain) = match spec.codec {
            VideoCodec::Png => {
                let fmt = if spec.ten_bit {
                    ff::AVPixelFormat::AV_PIX_FMT_GRAY16BE
                } else {
                    ff::AVPixelFormat::AV_PIX_FMT_GRAY8
                };
                (fmt, format!("alphaextract,setrange=pc,format={}", av::pix_fmt_name(fmt as c_int)))
            }
            VideoCodec::Jpeg => {
                let fmt = encoder_pix_fmt(spec, false);
                (fmt, format!("alphaextract,setrange=pc,scale=out_range=pc,format={}", av::pix_fmt_name(fmt as c_int)))
            }
            _ => {
                let fmt = encoder_pix_fmt(spec, false);
                (fmt, format!("alphaextract,format={}", av::pix_fmt_name(fmt as c_int)))
            }
        };
        let enc = open_video_encoder(m.ctx, spec, (w, h), fps, fmt, global, cuda_ptr)?;
        write_header(&mut m, &matte_file, Some(spec.container))?;
        matte = Some((m, enc, Convert::new(chain)));
    }
    // The output itself: as made, or laid over the backdrop.
    let mut fill = (work_alpha && !keep_alpha).then(|| {
        (Convert::new(format!("format={}", av::pix_fmt_name(made_fmt as c_int))), Underlay::new(spec.backdrop, h))
    });
    let work_fmt = if work_alpha { ff::AVPixelFormat::AV_PIX_FMT_YUVA444P10LE } else { made_fmt };
    let total_frames = (spec.duration * f64::from(fps.num) / f64::from(fps.den)).round().max(1.0) as i64;
    // The encoder's own frame size (Opus 960, AAC 1024, FLAC 4608); PCM has none.
    let frame_size = match audio.as_ref().map(|a| unsafe { (*a.ctx.0).frame_size }) {
        Some(n) if n > 0 => n,
        _ => 1024,
    };
    let total_samples = if audio.is_some() { (spec.duration * f64::from(RATE)).round() as i64 } else { 0 };
    // The upscaler's settings (Anime4K's mode, chroma, sharpening) are the player's.
    let up_cfg = spec.upscaler.filter(|u| u.needs_libplacebo() && super::upscale::available()).map(|u| {
        let mut c = cfg.clone();
        c.upscaler = u;
        c
    });
    let mut pictures = Pictures::new(&spec.video, cfg, (w, h), work_fmt, spec.encoder, work_alpha);
    pictures.upscale = up_cfg.as_ref();
    // Resized on the GPU and handed over there (when nothing needs the CPU;
    // an upscaler takes pictures from memory).
    pictures.on_gpu = cuda.is_some() && !work_alpha && up_cfg.is_none();
    let mut sound = Sound::new(&spec.audio, cfg);
    let (mut n, mut s) = (0i64, 0i64);
    let mut packet = Packet::new();
    let mut last_progress = -1.0;
    while n < total_frames || s < total_samples {
        anyhow::ensure!(!stop.load(Ordering::Relaxed), "export cancelled");
        let video_t = n as f64 * f64::from(fps.den) / f64::from(fps.num);
        let audio_t = s as f64 / f64::from(RATE);
        if n < total_frames && (video_t <= audio_t || s >= total_samples) {
            let made = pictures.frame_at(video_t)?;
            if let Some((m, enc, convert)) = matte.as_mut() {
                let mut frame = convert.apply(&made)?;
                unsafe { (*frame.0).pts = n };
                encode(enc, Some(&mut frame), m.ctx, &mut packet)?;
            }
            let mut frame = match fill.as_mut() {
                Some((convert, backdrop)) => convert.apply(&backdrop.under(&made)?)?,
                None => made,
            };
            if let Some(convert) = finish.as_mut() {
                frame = convert.apply(&frame)?;
            }
            unsafe { (*frame.0).pts = n };
            encode(&video, Some(&mut frame), out.ctx, &mut packet)?;
            n += 1;
        } else if let Some(audio) = &audio {
            let count = (total_samples - s).min(i64::from(frame_size)) as i32;
            let data = sound.samples(audio_t, count)?;
            let mut frame = to_frame(&data, count, unsafe { (*audio.ctx.0).sample_fmt })?;
            unsafe { (*frame.0).pts = s };
            encode(audio, Some(&mut frame), sound_ctx, &mut packet)?;
            s += i64::from(count);
        }
        let sound_done = if total_samples > 0 { s as f64 / total_samples as f64 } else { 1.0 };
        let done = (n as f64 / total_frames as f64).min(sound_done);
        if done - last_progress >= 0.002 {
            last_progress = done;
            progress(done);
        }
    }
    encode(&video, None, out.ctx, &mut packet)?;
    if let Some(audio) = &audio {
        encode(audio, None, sound_ctx, &mut packet)?;
    }
    av::check(unsafe { ff::av_write_trailer(out.ctx) }, "write trailer")?;
    if let Some(o) = &sound_out {
        av::check(unsafe { ff::av_write_trailer(o.ctx) }, "write trailer")?;
    }
    if let Some((m, enc, _)) = matte.as_mut() {
        encode(enc, None, m.ctx, &mut packet)?;
        av::check(unsafe { ff::av_write_trailer(m.ctx) }, "write trailer")?;
    }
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
    cuda: Option<*mut ff::AVBufferRef>,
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
        if matches!(spec.codec, VideoCodec::Png | VideoCodec::Jpeg) {
            // No color chunks: viewers take the values as sRGB, as the
            // player shows them (a BT.709 cICP would have some convert).
            c.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_UNSPECIFIED;
            c.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_UNSPECIFIED;
            c.colorspace = if spec.codec == VideoCodec::Png {
                ff::AVColorSpace::AVCOL_SPC_RGB
            } else {
                ff::AVColorSpace::AVCOL_SPC_BT470BG
            };
            c.color_range = ff::AVColorRange::AVCOL_RANGE_JPEG;
        }
        c.gop_size = (fps.num / fps.den.max(1)).clamp(1, 60) * 2;
        c.thread_count = 0;
        if global {
            c.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as c_int;
        }
        let mut opts = Dict::new();
        for (key, value) in encoder_options(name, spec.codec, spec.quality) {
            opts.set(key, &value);
        }
        let upload = match vaapi_gpu(name).and_then(|g| g.device(super::gpu::HwApi::Vaapi)) {
            Some(device) => {
                let up = HwUpload::new(device, (w, h), pix_fmt)?;
                c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
                c.hw_frames_ctx = ff::av_buffer_ref(up.frames);
                Some(up)
            }
            // NVENC on the decoders' CUDA device: it takes their pictures
            // (resized by scale_cuda) as they are, and others uploaded.
            None => match cuda {
                Some(device) => {
                    let up = HwUpload::on(
                        ff::av_buffer_ref(device),
                        ff::AVPixelFormat::AV_PIX_FMT_CUDA,
                        (w, h),
                        pix_fmt,
                        0,
                    )?;
                    c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_CUDA;
                    c.hw_frames_ctx = ff::av_buffer_ref(up.frames);
                    Some(up)
                }
                None => None,
            },
        };
        if !name.starts_with("lib")
            && !name.contains("nvenc")
            && !is_vaapi(name)
            && !matches!(name, "prores_ks" | "ffv1" | "png" | "mjpeg")
        {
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
        Ok(Encoder { ctx, stream, upload })
    }
}

/// The encoder's options for a quality level (see [`Quality`]).
fn encoder_options(name: &str, codec: VideoCodec, quality: Quality) -> Vec<(&'static str, String)> {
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
        // Constant QP (every driver has it), fitted to the same SSIM as NVENC's.
        "hevc_vaapi" => vec![("rc_mode", "CQP".into()), ("global_quality", level(20, 17, 13))],
        "h264_vaapi" => vec![("rc_mode", "CQP".into()), ("global_quality", level(19, 15, 13))],
        // AV1's scale is 0–255.
        "av1_vaapi" => vec![("rc_mode", "CQP".into()), ("global_quality", level(48, 33, 21))],
        "libx265" => {
            vec![("preset", "medium".into()), ("crf", level(22, 18, 13)), ("x265-params", "log-level=error".into())]
        }
        "libx264" => vec![("preset", "medium".into()), ("crf", level(20, 17, 13))],
        "libsvtav1" => vec![("preset", "6".into()), ("crf", level(32, 21, 12))],
        // 4444 (XQ near lossless), its alpha at 16 bits.
        "prores_ks" if codec == VideoCodec::ProRes4444 => vec![("profile", level(4, 4, 5))],
        // 422 / 422 HQ.
        "prores_ks" => vec![("profile", level(2, 3, 3))],
        // Lossless, every picture on its own (as archives and editors want),
        // checksummed slices decoded on threads.
        "ffv1" => vec![("level", "3".into()), ("slices", "16".into()), ("slicecrc", "1".into()), ("g", "1".into())],
        // Paeth: nearly as small as trying every filter, much faster.
        "png" => vec![("pred", "paeth".into())],
        // A fixed quantizer (2–31; 1 with qmin 1).
        "mjpeg" => {
            let q = level(4, 2, 1);
            vec![
                ("flags", "+qscale".into()),
                ("qmin", "1".into()),
                ("qmax", q.clone()),
                ("global_quality", (q.parse::<i32>().unwrap_or(2) * ff::FF_QP2LAMBDA).to_string()),
            ]
        }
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
        Ok(Encoder { ctx, stream, upload: None })
    }
}

/// Sends `frame` (none: the end) and writes what comes out.
fn encode(
    enc: &Encoder,
    frame: Option<&mut Frame>,
    out: *mut ff::AVFormatContext,
    packet: &mut Packet,
) -> anyhow::Result<()> {
    let uploaded = match (&frame, &enc.upload) {
        // Pictures already on the GPU go as they are.
        (Some(f), Some(up)) if super::decoder::frame_device(f).is_none() => Some(up.upload(f)?),
        _ => None,
    };
    unsafe {
        let f = match (&uploaded, frame) {
            (Some(hw), _) => hw.0,
            (None, Some(f)) => f.0,
            (None, None) => ptr::null_mut(),
        };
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
    /// EXR to display (AgX, as the player shows it) and transparent
    /// pictures laid over black unless their alpha is kept (`keep_alpha`).
    compositor: super::alpha::Compositor,
    keep_alpha: bool,
    /// CUDA pictures that need nothing but a resize to this size stay on the GPU.
    gpu_size: Option<(u32, u32)>,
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
            compositor: Default::default(),
            keep_alpha: false,
            gpu_size: None,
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
                    if frame.format() == hw.pix_fmt && self.gpu_size.is_some_and(|size| stays_on_gpu(&mut frame, size))
                    {
                        // Resized by scale_cuda and encoded from there.
                    } else if frame.format() == hw.pix_fmt {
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
                if super::alpha::needs_compositing(&frame) {
                    let over = (!self.keep_alpha).then_some(super::Backdrop::Black);
                    self.compositor.apply(&mut frame, over, super::alpha::default_view());
                }
                // Untagged color as the player takes it (HD BT.709, SD BT.601).
                super::decoder::tag_matrix(&mut frame);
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

/// Whether a CUDA picture can go to the encoder through `scale_cuda` alone:
/// BT.709 video range (tagged as the player takes it), and its shape the
/// output's (within a pixel or two), so nothing needs bars or a matrix.
fn stays_on_gpu(frame: &mut Frame, (w, h): (u32, u32)) -> bool {
    if super::decoder::frame_device(frame) != Some(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA)
        || !av::filter_available("scale_cuda")
    {
        return false;
    }
    super::decoder::tag_matrix(frame);
    let r = frame.raw();
    if r.colorspace != ff::AVColorSpace::AVCOL_SPC_BT709 || r.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG {
        return false;
    }
    let sar = if r.sample_aspect_ratio.num > 0 { r.sample_aspect_ratio } else { ff::AVRational { num: 1, den: 1 } };
    let shown_w = f64::from(r.width) * f64::from(sar.num) / f64::from(sar.den);
    let scale = (f64::from(w) / shown_w).min(f64::from(h) / f64::from(r.height));
    (shown_w * scale - f64::from(w)).abs() <= 2.0 && (f64::from(r.height) * scale - f64::from(h)).abs() <= 2.0
}

/// Where pictures are decoded for `encoder`: with NVENC on the NVIDIA card
/// (NVDEC), so one card does both and nothing waits on another GPU;
/// else as playback decodes (`None`).
fn decode_on(encoder: &'static str) -> Option<super::decoder::HwChoice> {
    // VAAPI: on the GPU that encodes.
    if let Some(gpu) = vaapi_gpu(encoder) {
        return Some((Some(super::gpu::HwApi::Vaapi), Some(gpu.id.clone())));
    }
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
    /// Pictures keep their alpha (transparent borders and gaps).
    alpha: bool,
    /// CUDA pictures may stay on the GPU (NVENC on their device).
    on_gpu: bool,
    /// The configuration whose upscaler enlarges pictures (`upscale::plan`).
    upscale: Option<&'a EngineConfig>,
}

impl<'a> Pictures<'a> {
    fn new(
        pieces: &'a [VideoPiece],
        cfg: &'a EngineConfig,
        size: (u32, u32),
        pix_fmt: ff::AVPixelFormat,
        encoder: &'static str,
        alpha: bool,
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
            alpha,
            on_gpu: false,
            upscale: None,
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
            reader.keep_alpha = self.alpha;
            // Through a LUT: on the CPU.
            reader.gpu_size = (self.on_gpu && piece.lut.is_none()).then_some(self.size);
            self.reader = Some(reader);
            self.shown = None;
        } else if let Some(r) = self.reader.as_mut() {
            r.piece = index;
        }
        let (w, h) = self.size;
        let pix = self.pix_fmt as c_int;
        let lut = piece.lut.clone();
        let alpha = self.alpha;
        let up_cfg = self.upscale;
        let chain = move |f: &Frame| -> anyhow::Result<Graph> {
            let raw = f.raw();
            if super::decoder::frame_device(f).is_some() {
                let args = format!(
                    "video_size={}x{}:pix_fmt={}:time_base=1/1000:pixel_aspect=1/1:colorspace={}:range={}",
                    raw.width, raw.height, raw.format, raw.colorspace as c_int, raw.color_range as c_int
                );
                return Graph::hw(
                    &args,
                    raw.hw_frames_ctx,
                    &format!("scale_cuda=w={w}:h={h}:interp_algo=lanczos:format={}", av::pix_fmt_name(pix)),
                );
            }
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
            // The output is BT.709. RGB pictures (PNG, EXR, a LUT's) are
            // turned into it by swscale; YUV of another matrix (SD's BT.601)
            // by `colorspace`, as swscale converts matrices at 8 bits only.
            use ff::AVColorSpace::*;
            let other = match raw.colorspace {
                _ if lut.is_some() || alpha => None,
                AVCOL_SPC_SMPTE170M => Some(("smpte170m", "smpte170m")),
                AVCOL_SPC_BT470BG => Some(("bt470bg", "bt470bg")),
                AVCOL_SPC_BT2020_NCL => Some(("bt2020", "bt2020ncl")),
                _ => None,
            };
            let matrix = other.map_or("bt709", |(scale, _)| scale);
            // Enlarged: through the GPU upscaler, at its 10-bit output, to the
            // size fitting the output; swscale then only converts.
            let plan = up_cfg.and_then(|c| {
                super::upscale::plan(c, raw.width, raw.height, av::q2d(sar), (w, h)).map(|p| super::upscale::Plan {
                    desc: p.desc.replace("format=yuv444p,", "format=yuv444p10le,"),
                    ..p
                })
            });
            if let Some(p) = &plan {
                chain.push(p.desc.clone());
            }
            chain.push(format!(
                "scale=w={w}:h={h}:force_original_aspect_ratio=decrease:flags=lanczos:\
                 out_color_matrix={matrix}:out_range=tv"
            ));
            if let Some((_, space)) = other {
                chain.push(format!(
                    "format=yuv444p10le,colorspace=space=bt709:trc=bt709:primaries=bt709:range=tv:\
                     ispace={space}:itrc=bt709:iprimaries=bt709:irange=tv"
                ));
            }
            if alpha {
                // Borders transparent too.
                chain.push(format!("format={},pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black@0", av::pix_fmt_name(pix)));
            } else {
                chain.push(format!("pad={w}:{h}:(ow-iw)/2:(oh-ih)/2"));
            }
            chain.push(format!("setsar=1,format={}", av::pix_fmt_name(pix)));
            let threads = std::thread::available_parallelism().map(|n| n.get().min(8) as i32).unwrap_or(4);
            let desc = chain.join(",");
            match &plan {
                Some(p) => super::upscale::build_graph(|| {
                    Graph::with_setup("buffer", &args, "buffersink", &desc, threads, &mut |f| {
                        super::upscale::setup_filter(f, Some(p))
                    })
                }),
                None => Graph::new("buffer", &args, "buffersink", &desc, threads),
            }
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
                // With alpha: transparent.
                if self.alpha && !(*f.0).data[3].is_null() {
                    let bytes = (*f.0).linesize[3] as usize * self.size.1 as usize;
                    std::ptr::write_bytes((*f.0).data[3], 0, bytes);
                }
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
    fn specs_are_kept_and_read_back() {
        let spec = ExportSpec {
            video: vec![VideoPiece { path: "/a.mp4".into(), at: 0.0, from: 1.0, length: 2.0, lut: None }],
            audio: vec![AudioPiece {
                path: "/a.mp4".into(),
                at: 0.0,
                from: 1.0,
                length: 2.0,
                stream: None,
                channel: Some(1),
            }],
            out: "/out.mp4".into(),
            size: (1920, 1080),
            fps: (30000, 1001),
            duration: 2.0,
            codec: VideoCodec::Hevc,
            encoder: "hevc_nvenc",
            container: Container::Mp4,
            ten_bit: true,
            quality: Quality::VeryHigh,
            audio_codec: AudioCodec::Aac,
            alpha: false,
            backdrop: crate::engine::Backdrop::White,
            matte: false,
            copy: None,
            upscaler: None,
        };
        let json = serde_json::to_string(&spec).unwrap();
        let back: ExportSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(back.encoder, "hevc_nvenc");
        assert_eq!(back.fps, (30000, 1001));
        assert_eq!(back.audio[0].channel, Some(1));
        assert!(serde_json::from_str::<ExportSpec>(&json.replace("hevc_nvenc", "evil")).is_err());
    }

    #[test]
    fn audio_codecs_by_container() {
        // Whatever this FFmpeg can encode (builds differ): MOV never offers
        // FLAC or Opus, MP4 and MKV every one there is an encoder for.
        let present = |a: AudioCodec| {
            let name = av::cstr(a.encoder());
            !unsafe { ff::avcodec_find_encoder_by_name(name.as_ptr()) }.is_null()
        };
        let mov = AudioCodec::available(Container::Mov);
        assert!(!mov.contains(&AudioCodec::Flac) && !mov.contains(&AudioCodec::Opus));
        for container in [Container::Mp4, Container::Mkv, Container::Mov] {
            let all = AudioCodec::available(container);
            for codec in AudioCodec::ALL {
                let expected = present(codec)
                    && !(container == Container::Mov && matches!(codec, AudioCodec::Flac | AudioCodec::Opus));
                assert_eq!(all.contains(&codec), expected, "{codec:?} in {container:?}");
            }
        }
    }

    #[test]
    fn a_stopped_image_sequence_takes_only_its_own_files() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-pictures-{}", std::process::id()));
        let dir = root.join("Show");
        std::fs::create_dir_all(&dir)?;
        for name in ["Show_000000.png", "Show_000001.png", "Show.wav"] {
            std::fs::write(dir.join(name), b"x")?;
        }
        // Not its own: left, and the folder with them.
        for name in ["Show_notes.png", "Other_000000.png", "Show_000002.jpg"] {
            std::fs::write(dir.join(name), b"x")?;
        }
        remove_pictures(&dir, "png");
        let mut left: Vec<_> =
            std::fs::read_dir(&dir)?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["Other_000000.png", "Show_000002.jpg", "Show_notes.png"]);
        // Only its own: the folder goes too.
        let own = root.join("Own");
        std::fs::create_dir_all(&own)?;
        std::fs::write(own.join("Own_000000.jpg"), b"x")?;
        remove_pictures(&own, "jpg");
        assert!(!own.exists());
        assert_eq!(matte_path(&dir), root.join("Show matte"));
        assert_eq!(matte_path(Path::new("/a/b.mov")), Path::new("/a/b matte.mov"));
        std::fs::remove_dir_all(&root)?;
        Ok(())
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
        let codec = match std::env::var("NAVP_EXPORT_CODEC").as_deref() {
            Ok("prores4444") => VideoCodec::ProRes4444,
            Ok("av1") => VideoCodec::Av1,
            Ok("h264") => VideoCodec::H264,
            Ok("ffv1") => VideoCodec::Ffv1,
            Ok("png") => VideoCodec::Png,
            Ok("jpeg") => VideoCodec::Jpeg,
            _ => codec,
        };
        let container = if codec.containers().contains(&container) { container } else { codec.containers()[0] };
        let usable = codec.usable();
        let wanted = std::env::var("NAVP_EXPORT_ENCODER").ok();
        let encoder = usable
            .iter()
            .find(|e| wanted.as_deref().is_none_or(|w| e.name == w))
            .map(|e| e.name)
            .ok_or_else(|| anyhow::anyhow!("no encoder"))?;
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
            ten_bit: std::env::var("NAVP_EXPORT_8BIT").is_err(),
            quality: Quality::VeryHigh,
            alpha: std::env::var("NAVP_EXPORT_KEEP_ALPHA").is_ok(),
            matte: std::env::var("NAVP_EXPORT_MATTE").is_ok(),
            copy: None,
            upscaler: match std::env::var("NAVP_EXPORT_UPSCALER").as_deref() {
                Ok("nis") => Some(crate::engine::Upscaler::Nis),
                Ok("ewa") => Some(crate::engine::Upscaler::EwaLanczos),
                Ok("fsr") => Some(crate::engine::Upscaler::Fsr),
                _ => None,
            },
            backdrop: match std::env::var("NAVP_EXPORT_BACKDROP").as_deref() {
                Ok("white") => crate::engine::Backdrop::White,
                Ok("checker") => crate::engine::Backdrop::Checkerboard,
                _ => crate::engine::Backdrop::Black,
            },
            audio_codec: match std::env::var("NAVP_EXPORT_AUDIO").as_deref() {
                Ok("flac") => AudioCodec::Flac,
                Ok("pcm") => AudioCodec::Pcm,
                Ok("mp3") => AudioCodec::Mp3,
                Ok("opus") => AudioCodec::Opus,
                _ => AudioCodec::default_for(container),
            },
        };
        let mut spec = spec;
        if let Ok(size) = std::env::var("NAVP_EXPORT_SIZE")
            && let Some((w, h)) = size.split_once('x')
        {
            spec.size = (w.parse()?, h.parse()?);
        }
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
        if container == Container::Images {
            // A picture a frame, numbered from 0, and the sound beside them.
            let ext = codec.picture_extension().expect("pictures");
            let frames =
                std::fs::read_dir(&out)?.flatten().filter(|e| e.path().extension().is_some_and(|x| x == ext)).count();
            assert_eq!(frames, 225);
            assert!(picture_pattern(&out, ext).to_string_lossy().ends_with(&format!("_%06d.{ext}")));
            let name = out.file_name().expect("name").to_string_lossy().into_owned();
            assert!(out.join(format!("{name}_000000.{ext}")).is_file());
            assert!(out.join(format!("{name}_000224.{ext}")).is_file());
            assert!(std::fs::metadata(sound_beside(&out))?.len() > 100_000);
        } else {
            assert!(std::fs::metadata(&out)?.len() > 10_000);
        }
        Ok(())
    }
}
