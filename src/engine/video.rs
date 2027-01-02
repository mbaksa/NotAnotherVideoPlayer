//! Video decode thread: decode → (optional) libavfilter chain → frame queue.

use super::SessionCtx;
use super::av::{self, FormatCtx, Frame, ff};
use super::decoder::{DecodeResult, Decoder, GpuResize, GpuUpload};
use super::filters::Graph;
use super::sync::VideoFrame;
use super::types::*;
use super::upscale::{self, Plan};
use std::os::raw::c_int;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long the window size must stay put before a GPU upscaling graph is
/// rebuilt for it (rebuilding takes a moment; during a drag it would stall).
const RESIZE_SETTLE: Duration = Duration::from_millis(300);

#[derive(Clone)]
pub struct StreamInfo {
    pub width: i32,
    pub height: i32,
    pub sar: f64,
    pub fps: f64,
    pub time_base: ff::AVRational,
    pub frame_rate: ff::AVRational,
    pub attached_pic: bool,
    /// Clockwise rotation from the container's display matrix, in degrees.
    pub rotation: i32,
}

impl StreamInfo {
    pub fn from_stream(ic: &FormatCtx, idx: usize) -> Self {
        unsafe {
            let st = ic.stream(idx);
            let par = &*(*st).codecpar;
            let sar = ff::av_guess_sample_aspect_ratio(ic.0, st, ptr::null_mut());
            let fr = ff::av_guess_frame_rate(ic.0, st, ptr::null_mut());
            let mut rotation = 0;
            let sd = ff::av_packet_side_data_get(
                par.coded_side_data,
                par.nb_coded_side_data,
                ff::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
            );
            if !sd.is_null() && (*sd).size >= 36 {
                let theta = -ff::av_display_rotation_get((*sd).data as *const i32);
                if theta.is_finite() {
                    rotation = ((theta.round() as i32 % 360) + 360) % 360;
                    rotation = ((rotation + 45) / 90 * 90) % 360;
                }
            }
            StreamInfo {
                width: par.width,
                height: par.height,
                sar: if sar.num > 0 && sar.den > 0 { av::q2d(sar) } else { 1.0 },
                fps: av::q2d(fr),
                time_base: (*st).time_base,
                frame_rate: fr,
                attached_pic: (*st).disposition & ff::AV_DISPOSITION_ATTACHED_PIC as c_int != 0,
                rotation,
            }
        }
    }

    pub fn display_aspect(&self) -> f64 {
        if self.height <= 0 {
            return 16.0 / 9.0;
        }
        let a = self.width as f64 * self.sar / self.height as f64;
        if self.rotation == 90 || self.rotation == 270 { 1.0 / a } else { a }
    }
}

fn is_hdr(f: &Frame) -> bool {
    let trc = f.raw().color_trc as c_int;
    trc == ff::AVColorTransferCharacteristic::AVCOL_TRC_SMPTE2084 as c_int
        || trc == ff::AVColorTransferCharacteristic::AVCOL_TRC_ARIB_STD_B67 as c_int
}

/// Gives an HDR picture without a color matrix or primaries the ones HDR
/// video uses. Tone mapping (zscale) refuses untagged pictures, and guessing
/// by size as for other video would take BT.709. (From MavPlayer.)
pub(super) fn tag_hdr(f: &mut Frame) {
    if !is_hdr(f) {
        return;
    }
    let raw = unsafe { &mut *f.0 };
    if raw.colorspace == ff::AVColorSpace::AVCOL_SPC_UNSPECIFIED {
        raw.colorspace = ff::AVColorSpace::AVCOL_SPC_BT2020_NCL;
    }
    if raw.color_primaries == ff::AVColorPrimaries::AVCOL_PRI_UNSPECIFIED {
        raw.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT2020;
    }
}

/// A video filter chain: the libavfilter description ("" = none needed) and
/// the GPU upscaling at its end, if any.
#[derive(PartialEq, Clone)]
struct Chain {
    desc: String,
    /// The deinterlacer, in a graph of its own before `desc` when `desc` is
    /// kept across seeks ([`kept_across_seeks`]): it holds the picture
    /// before, so it starts again at each seek.
    front: Option<String>,
    upscale: Option<Plan>,
    /// The color transform runs in libplacebo (on the GPU).
    gpu_lut: bool,
    /// Something in it fits the picture to the window (see `VideoFrame::fitted`).
    fits: bool,
}

/// The libavfilter chain for the current settings. `upscale` is false when
/// GPU upscaling failed for these settings; `lut`: the color transform,
/// on the GPU (libplacebo) unless `gpu_lut` is false (it failed there).
#[allow(clippy::too_many_arguments)]
fn build_chain(
    adj: &VideoAdjust,
    cfg: &EngineConfig,
    info: &StreamInfo,
    frame: &Frame,
    interlaced: bool,
    target: (u32, u32),
    upscale: bool,
    lut: Option<&std::path::Path>,
    gpu_lut: bool,
) -> Chain {
    let mut f: Vec<String> = Vec::new();
    let mut deinterlacer = None;
    let mut fits = false;
    // The picture's size and pixel aspect as it leaves each filter, for
    // fitting the upscaled picture to the window.
    let (mut w, mut h) = (frame.width(), frame.height());
    let mut sar = {
        let s = frame.raw().sample_aspect_ratio;
        if s.num > 0 && s.den > 0 { av::q2d(s) } else { info.sar }
    };
    match cfg.deinterlace {
        Deinterlace::Off => {}
        Deinterlace::Auto if !interlaced => {}
        mode => {
            let deint = if mode == Deinterlace::On { "all" } else { "interlaced" };
            if av::filter_available("bwdif") {
                deinterlacer = Some(f.len());
                f.push(format!("bwdif=mode=send_frame:parity=auto:deint={deint}"));
            } else if av::filter_available("yadif") {
                deinterlacer = Some(f.len());
                f.push(format!("yadif=mode=send_frame:parity=auto:deint={deint}"));
            }
        }
    }
    if cfg.tone_map_hdr && is_hdr(frame) && av::filter_available("zscale") && av::filter_available("tonemap") {
        // Tone mapping in linear float is expensive: do it at display size.
        let (dw, dh) = super::present::output_size(frame.width(), frame.height(), sar, target, false);
        let (dw, dh) = (dw & !1, dh & !1);
        if dw < frame.width() as u32 || dh < frame.height() as u32 {
            let filter = match cfg.scale_quality {
                ScaleQuality::Nearest => "point",
                ScaleQuality::Linear => "bilinear",
                ScaleQuality::Good => "bicubic",
                ScaleQuality::Best => "lanczos",
            };
            f.push(format!("zscale=w={dw}:h={dh}:f={filter},setsar=1"));
            (w, h, sar) = (dw as i32, dh as i32, 1.0);
            fits = true;
        }
        f.push(
            "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
                .into(),
        );
    }
    // Log footage to Rec.709 (`super::color`): first, so the picture
    // adjustments work on the corrected one. On the GPU (libplacebo, which
    // resizes in the same pass) when it can; else lut3d on the CPU.
    // Only on a Vulkan device libplacebo shares: one of its own per graph
    // costs 400–500 ms at every seek (see `upscale::color_transform_on_gpu`).
    let gpu_lut = gpu_lut && lut.is_some() && upscale::available() && upscale::color_transform_on_gpu();
    if let Some(lut) = lut
        && (gpu_lut || av::filter_available("lut3d"))
    {
        // At display size when smaller (a LUT changes nothing else, and
        // costs per pixel); pictures resized on the GPU already are.
        let mut size = None;
        if rotation(adj, info) % 180 == 0 {
            let (dw, dh) = super::present::output_size(w, h, sar, target, false);
            let (dw, dh) = (dw & !1, dh & !1);
            if dw > 0 && dh > 0 && (dw < w as u32 || dh < h as u32) {
                size = Some((dw, dh));
            }
        }
        let path = super::color::filter_path(lut);
        if gpu_lut {
            // `normalized`: on RGB decoded from YCbCr with its range
            // expanded, as swscale gives lut3d.
            let (ow, oh) = size.unwrap_or((w as u32, h as u32));
            let downscaler = match cfg.scale_quality {
                ScaleQuality::Nearest => "nearest",
                ScaleQuality::Linear => "bilinear",
                ScaleQuality::Good => "mitchell",
                ScaleQuality::Best => "lanczos",
            };
            f.push(format!(
                "libplacebo@{}=w={ow}:h={oh}:downscaler={downscaler}:lut={path}:lut_type=normalized:format=yuv444p",
                upscale::LUT_INSTANCE
            ));
        } else {
            if let Some((dw, dh)) = size {
                let flags = match cfg.scale_quality {
                    ScaleQuality::Nearest => "neighbor",
                    ScaleQuality::Linear => "bilinear",
                    ScaleQuality::Good => "bicubic",
                    ScaleQuality::Best => "lanczos",
                };
                f.push(format!("scale=w={dw}:h={dh}:flags={flags}"));
            }
            f.push(format!("lut3d=file={path}:interp=tetrahedral"));
        }
        if let Some((dw, dh)) = size {
            f.push("setsar=1".into());
            (w, h, sar) = (dw as i32, dh as i32, 1.0);
            fits = true;
        }
    }
    if let Some([l, t, r, b]) = adj.crop {
        let (l, t, r, b) = (l.clamp(0.0, 0.45), t.clamp(0.0, 0.45), r.clamp(0.0, 0.45), b.clamp(0.0, 0.45));
        let (fw, fh) = (1.0 - l - r, 1.0 - t - b);
        f.push(format!("crop=w=trunc(iw*{fw}/2)*2:h=trunc(ih*{fh}/2)*2:x=iw*{l}:y=ih*{t}"));
        w = (w as f32 * fw / 2.0).trunc() as i32 * 2;
        h = (h as f32 * fh / 2.0).trunc() as i32 * 2;
    }
    let rotation = rotation(adj, info);
    match rotation {
        90 => f.push("transpose=clock".into()),
        180 => f.push("hflip,vflip".into()),
        270 => f.push("transpose=cclock".into()),
        _ => {}
    }
    if rotation % 180 == 90 {
        (w, h, sar) = (h, w, 1.0 / sar);
    }
    if adj.hflip {
        f.push("hflip".into());
    }
    if adj.vflip {
        f.push("vflip".into());
    }
    if adj.denoise {
        f.push("hqdn3d".into());
    }
    let eq_needed = adj.brightness.abs() > 0.001
        || (adj.contrast - 1.0).abs() > 0.001
        || (adj.saturation - 1.0).abs() > 0.001
        || (adj.gamma - 1.0).abs() > 0.001;
    if eq_needed {
        f.push(format!(
            "eq=brightness={:.3}:contrast={:.3}:saturation={:.3}:gamma={:.3}",
            adj.brightness, adj.contrast, adj.saturation, adj.gamma
        ));
    }
    if adj.hue.abs() > 0.5 || adj.grayscale {
        let s = if adj.grayscale { 0.0 } else { 1.0 };
        f.push(format!("hue=h={:.1}:s={s}", adj.hue));
    }
    if adj.sharpen > 0.01 {
        f.push(format!("unsharp=5:5:{:.2}:5:5:0", adj.sharpen.min(3.0)));
    }
    // After the filters working on YUV: it works on RGB (FFmpeg converts
    // by the frame's tagged matrix), and what follows takes RGB as well.
    if let Some([r, g, b]) = white_balance(adj.temperature, adj.tint) {
        f.push(format!("colorchannelmixer=rr={r:.4}:gg={g:.4}:bb={b:.4}"));
    }
    if adj.negate {
        f.push("negate".into());
    }
    // Last, so the shaders see the finished picture and nothing after them
    // works at display size.
    let upscale = if upscale { upscale::plan(cfg, w, h, sar, target) } else { None };
    if let Some(p) = &upscale {
        f.push(p.desc.clone());
        fits = true;
    }
    let mut chain = Chain { desc: f.join(","), front: None, upscale, gpu_lut, fits };
    if let Some(i) = deinterlacer
        && (chain.upscale.is_some() || chain.gpu_lut)
    {
        chain.front = Some(f.remove(i));
        chain.desc = f.join(",");
    }
    chain
}

/// The red, green and blue gains of a white balance (`temperature`: warmer
/// +, cooler −; `tint`: magenta +, green −; each −100..100), brightness
/// kept (Rec.709 luma weights); none when neutral.
pub(crate) fn white_balance(temperature: f32, tint: f32) -> Option<[f32; 3]> {
    if temperature.abs() < 0.05 && tint.abs() < 0.05 {
        return None;
    }
    let (t, m) = (temperature.clamp(-100.0, 100.0) / 100.0, tint.clamp(-100.0, 100.0) / 100.0);
    let (mut r, mut g, mut b) = (1.0 + 0.25 * t, 1.0, 1.0 - 0.25 * t);
    g *= 1.0 - 0.2 * m;
    r *= 1.0 + 0.1 * m;
    b *= 1.0 + 0.1 * m;
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    Some([r / luma, g / luma, b / luma])
}

/// The chain made to keep the picture's alpha, so the screen draws the
/// backdrop beneath, untouched by the filters (picture adjustments,
/// looks, transforms). Every filter the chain uses takes alpha through
/// (checked with FFmpeg 9: eq, hue, unsharp, negate, crop, transpose,
/// flips, scale, lut3d, yadif; bwdif deinterlaces it too) except the
/// denoiser, which runs on the colors while the alpha goes round it, and
/// HDR tone mapping, which drops it; libplacebo keeps it when its output
/// format has it.
fn keeping_alpha(chain: &Chain) -> Option<String> {
    let drops = |desc: &str| {
        desc.split(',').any(|f| f.starts_with("tonemap") || f.starts_with("zscale") || f.starts_with("format="))
    };
    if chain.front.as_deref().is_some_and(drops) || drops(&chain.desc) {
        return None;
    }
    let filters: Vec<String> = chain
        .desc
        .split(',')
        .map(|f| match f {
            "hqdn3d" => "split[navp_c][navp_a];[navp_c]hqdn3d[navp_d];[navp_a]alphaextract[navp_m];\
[navp_d][navp_m]alphamerge"
                .to_owned(),
            f => f.replace(":format=yuv444p", ":format=yuva444p"),
        })
        .collect();
    Some(filters.join(","))
}

/// Clockwise rotation of the picture, in degrees: the container's and the
/// user's.
fn rotation(adj: &VideoAdjust, info: &StreamInfo) -> i32 {
    let user = match adj.rotation {
        Rotation::None => 0,
        Rotation::R90 => 90,
        Rotation::R180 => 180,
        Rotation::R270 => 270,
    };
    (info.rotation + user) % 360
}

/// Whether the chain deinterlaces (see `build_chain`).
fn deinterlacing(cfg: &EngineConfig, interlaced: bool) -> bool {
    match cfg.deinterlace {
        Deinterlace::Off => false,
        Deinterlace::Auto => interlaced,
        _ => true,
    }
}

/// The size to resize a hardware-decoded picture to on the GPU (see
/// `decoder::GpuScaler`), or `None` to download it whole.
///
/// Only when nothing in the chain needs the full picture: deinterlacing
/// needs whole fields, tone mapping its own scaling, crop and rotation
/// change what "display size" means, and GPU upscaling enlarges the
/// original. The rest of the chain (flips, color adjustments, denoise,
/// sharpen) then works on the smaller picture. Never enlarges.
fn gpu_resize(
    adj: &VideoAdjust,
    cfg: &EngineConfig,
    info: &StreamInfo,
    frame: &Frame,
    interlaced: bool,
    target: (u32, u32),
    upscale: bool,
) -> Option<GpuResize> {
    if deinterlacing(cfg, interlaced)
        || (cfg.tone_map_hdr && is_hdr(frame))
        || adj.crop.is_some()
        || rotation(adj, info) != 0
    {
        return None;
    }
    let (w, h, sar) = (frame.width(), frame.height(), frame_sar(frame, info));
    if upscale && upscale::plan(cfg, w, h, sar, target).is_some() {
        return None;
    }
    let (dw, dh) = super::present::gpu_size(w, h, sar, target);
    // Only CUDA pictures wait on the GPU for the presenter; others are
    // downloaded anyway, whole if they keep their size.
    let cuda = super::decoder::frame_device(frame) == Some(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA);
    if (dw, dh) == (w, h) && !cuda {
        return None;
    }
    // As decoded, in a format swscale converts fast, for a presenter that
    // can't convert on the GPU: just download it.
    if (dw, dh) == (w, h)
        && frame.sw_format() == ff::AVPixelFormat::AV_PIX_FMT_NV12 as c_int
        && !super::present::gpu_convert_ok()
    {
        return None;
    }
    Some(GpuResize { w: dw, h: dh, quality: cfg.scale_quality })
}

#[derive(PartialEq, Clone)]
struct GraphKey {
    w: i32,
    h: i32,
    fmt: c_int,
    chain: Chain,
    sar: (i32, i32),
    /// A seek starts a new graph: deinterlacers and denoisers hold frames
    /// from before it, which would be shown under the new position.
    serial: i32,
}

/// The deinterlacer's own graph: its description, serial, picture shape.
type FrontGraph = (String, i32, (i32, i32, c_int), Graph);

/// A graph kept across seeks (see [`kept_across_seeks`]) sees timestamps
/// that only go on: each picture gets the next one, and what came out is
/// mapped back to its own time and seek (serial) here.
#[derive(Default)]
struct Retimed {
    next: i64,
    /// Given timestamp (input time base), the picture's own time, its serial.
    given: std::collections::VecDeque<(i64, f64, i32)>,
}

impl Retimed {
    fn give(&mut self, frame: &mut Frame, pts: f64, serial: i32) {
        let ts = self.next;
        unsafe { (*frame.0).pts = ts };
        self.next = ts + frame.raw().duration.max(1);
        self.given.push_back((ts, pts, serial));
        // Graphs hold a frame or two: anything far older is gone.
        while self.given.len() > 64 {
            self.given.pop_front();
        }
    }

    /// The time and serial of a picture that came out at `ts` (`otb`),
    /// given in `tb`.
    fn take(&mut self, ts: i64, otb: ff::AVRational, tb: ff::AVRational) -> Option<(f64, i32)> {
        let ts = unsafe { ff::av_rescale_q(ts, otb, tb) };
        let i = self.given.iter().position(|(g, ..)| (g - ts).abs() <= 1)?;
        let (_, pts, serial) = self.given[i];
        self.given.drain(..=i);
        Some((pts, serial))
    }
}

/// Whether a graph is kept across seeks: libplacebo's (upscaling, the
/// color transform on the GPU) take 400–500 ms to build when FFmpeg's
/// Vulkan device isn't shared, which every keyframe jump paid. Not with
/// filters that hold pictures from before a seek (deinterlacers, denoise).
fn kept_across_seeks(chain: &Chain) -> bool {
    (chain.upscale.is_some() || chain.gpu_lut) && !["bwdif", "yadif", "hqdn3d"].iter().any(|f| chain.desc.contains(f))
}

pub fn run_decoder(ctx: Arc<SessionCtx>, mut dec: Decoder, info: StreamInfo, stop: Arc<AtomicBool>) {
    let mut frame = Frame::new();
    let mut filtered = Frame::new();
    let mut graph: Option<(GraphKey, Graph)> = None;
    let mut retimed: Option<Retimed> = None;
    // The deinterlacer before a kept graph (`Chain::front`): its
    // description, serial, picture shape, and graph.
    let mut front: Option<FrontGraph> = None;
    let mut adj_gen = u64::MAX;
    // The geometry the player sets (flips, rotation, crop); the picture's
    // color and enhancement come with the file's settings (`cfg.picture`).
    let mut geometry = VideoAdjust::default();
    let frame_dur =
        if info.frame_rate.num > 0 && info.frame_rate.den > 0 { 1.0 / av::q2d(info.frame_rate) } else { 0.0 };
    let mut reported_fmt = false;
    let mut saw_interlaced = false;
    // The player's settings, with the file's own over them.
    let config = || {
        let mut cfg = ctx.controls.config.lock().clone();
        if let Some(file) = &ctx.file {
            super::media_settings::resolve(file).apply(&mut cfg);
        }
        cfg
    };
    let mut settings_gen = super::media_settings::generation();
    let mut cfg = config();
    let mut cfg_check = 0u32;
    // The color transform resolved for the settings and range it was for.
    #[allow(clippy::type_complexity)]
    type ColorKey = (super::color::ColorTransform, super::color::Style, bool, u32);
    let mut color: Option<(ColorKey, Option<super::color::Resolved>)> = None;
    // The window size the chain is built for, and a newer one waiting to
    // settle (see RESIZE_SETTLE).
    let mut target = ctx.controls.decode_size();
    let mut pending_target = (target, Instant::now());
    // GPU upscaling that failed to start; not retried until settings change.
    let mut broken_upscale: Option<upscale::ShaderSetKey> = None;
    // Filters that failed on this video, not tried again until the settings
    // (or the video's format) ask for something else; it plays without them.
    // (From MavPlayer: a graph that failed was built again for every picture.)
    let mut broken_chain: Option<Chain> = None;
    // Whether the current graph has given a picture yet.
    let mut graph_works = false;
    // The color transform failed on the GPU: lut3d from then on.
    let mut broken_gpu_lut = false;
    // Hardware frames come out of the decoder still on the GPU, to be
    // resized there (`gpu_resize`) or downloaded whole.
    dec.keep_hw = true;
    // The decoded size and pixel aspect of pictures resized on the GPU.
    let mut source: Option<(i32, i32, f64)> = None;
    // The serial `target` was last chosen for: after a seek, the size the
    // window has now is taken at once (a paused picture is redone that way).
    let mut target_serial = -1;
    let mut to_gpu = ToGpu { up: GpuUpload::new(), allowed: false, target, quality: cfg.scale_quality, active: false };
    // An image sequence's pictures are kept in memory, and filled in from
    // the playhead on in the background.
    let sequence = ctx.file.as_deref().and_then(|f| crate::image_sequence::read(f).map(|s| (f.to_path_buf(), s)));
    super::picture_cache::keep_only(sequence.as_ref().map(|(f, _)| f.as_path()));
    let sequence_file = sequence.as_ref().map(|(f, _)| f.clone());
    let mut compositor = super::alpha::Compositor::default();
    if let Some((file, seq)) = sequence
        && !info.attached_pic
    {
        dec.cache = Some(super::decoder::CacheLink { key: file.clone(), count: seq.count as i64, looped: seq.looped });
        let fill = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("picture-cache".into())
            .spawn(move || super::picture_cache::prefill(fill, file, seq));
    }

    while ctx.alive() && !stop.load(Ordering::Acquire) {
        // A player kept in step that can't catch up after a seek decodes
        // keyframes only until one is ahead of the clock (`present.rs`).
        let keys_only = ctx.skip_to_key.load(Ordering::Acquire);
        if !dec.ctx.0.is_null() {
            let want = if keys_only { ff::AVDiscard::AVDISCARD_NONKEY } else { ff::AVDiscard::AVDISCARD_DEFAULT };
            unsafe {
                if (*dec.ctx.0).skip_frame != want {
                    (*dec.ctx.0).skip_frame = want;
                }
            }
        }
        match dec.decode(&mut frame) {
            DecodeResult::Aborted => break,
            DecodeResult::Eof => {
                // The last frames a deinterlacer still holds.
                if let Some((k, g)) = graph.as_mut()
                    && k.serial == dec.pkt_serial
                {
                    // The deinterlacer's last picture first.
                    if let Some((_, s, _, fg)) = front.as_mut()
                        && *s == k.serial
                    {
                        fg.push_eof();
                        let fotb = fg.out_time_base();
                        while fg.pull(&mut frame) {
                            let p = av::ts_to_secs(frame.raw().pts, fotb);
                            if let Some(r) = retimed.as_mut() {
                                r.give(&mut frame, p, k.serial);
                            }
                            let _ = g.push(&mut frame);
                            frame.unref();
                        }
                    }
                    front = None;
                    g.push_eof();
                    let otb = g.out_time_base();
                    while g.pull(&mut filtered) {
                        let mut p = av::ts_to_secs(filtered.raw().pts, otb);
                        if let Some(r) = retimed.as_mut() {
                            match r.take(filtered.raw().pts, otb, info.time_base) {
                                Some((own, s)) if s == k.serial => p = own,
                                _ => p = f64::NAN,
                            }
                        }
                        if !p.is_finite() {
                            filtered.unref();
                            continue;
                        }
                        let sar = frame_sar(&filtered, &info);
                        let dur = frame_duration(&filtered, otb, frame_dur);
                        let vf = VideoFrame {
                            frame: filtered.take(),
                            pts: p,
                            duration: dur,
                            serial: k.serial,
                            sar,
                            source,
                            fitted: k.chain.fits,
                        };
                        if !push(&ctx, &dec, &mut to_gpu, vf) {
                            break;
                        }
                    }
                }
                graph = None;
                // Its graph holds the CUDA device, which the decoder lets go
                // of a while after the end (`Decoder::park`).
                to_gpu.up = GpuUpload::new();
                ctx.video_finished.store(dec.finished, Ordering::Release);
                // A seek past the last picture (the sound goes on longer):
                // none will come to end it. (From MavPlayer.)
                if ctx.vq.serial() == dec.finished && ctx.frames.len() == 0 && ctx.seek_req.lock().is_none() {
                    ctx.seeking.store(false, Ordering::Release);
                }
                ctx.wake_demuxer();
                continue;
            }
            DecodeResult::Frame => {}
            DecodeResult::Restart => {
                // Reopened in software: the GPU couldn't decode it.
                ctx.update_state(|st| {
                    if let Some(video) = st.video.as_mut() {
                        video.hwdec = None;
                    }
                });
                // Decoding restarts at a keyframe: from where playback is.
                // (A DVD's navigator decides where reading goes; its short
                // GOPs bring the next keyframe soon enough.)
                #[cfg(has_dvdnav)]
                let nav = ctx.nav.lock().is_some();
                #[cfg(not(has_dvdnav))]
                let nav = false;
                if !nav {
                    // Still on the way to a seek's target: time has gone on
                    // since that was asked for, not since now (a clock driven
                    // by video starts that far past it, see demux.rs).
                    let still_seeking = ctx.seeking.load(Ordering::Acquire);
                    let asked = ctx.seek_requested_at.get();
                    ctx.request_seek(super::SeekRequest {
                        target: ctx.position(),
                        relative: false,
                        precise: true,
                        direction: 0,
                        origin: 0.0,
                        backstep: None,
                    });
                    if still_seeking {
                        ctx.seek_requested_at.set(asked);
                    }
                }
                graph = None;
                continue;
            }
        }
        let serial = dec.pkt_serial;
        let tb = info.time_base;
        let ts = frame.raw().best_effort_timestamp;
        let mut pts = av::ts_to_secs(ts, tb);
        unsafe { (*frame.0).pts = ts };

        // Exact seek: skip frames before the target (not cover art, which is
        // the picture for the whole file).
        if !info.attached_pic
            && let Some(t) = *ctx.seek_target.lock()
            && t.video == serial
            && !ctx.backstep_target.lock().is_some_and(|step| step.serial == serial)
            && pts.is_finite()
            && pts + frame_dur.max(0.001) * 0.5 < t.pts
        {
            frame.unref();
            continue;
        }
        tag_hdr(&mut frame);
        // Past the end set for it (a subclip's Out, exclusive).
        if !info.attached_pic
            && let Some(end) = ctx.end_time()
            && pts.is_finite()
            && pts + frame_dur.max(0.001) * 0.5 >= end
        {
            frame.unref();
            continue;
        }

        // Decoding keyframes only to catch up: this one is ahead of the
        // clock, so it is joined at, and every picture after it decoded.
        // (With room for it to reach the screen: 0.2 s of real time.)
        if keys_only && pts.is_finite() && pts > ctx.master_clock() + 0.2 * ctx.controls.speed() {
            ctx.skip_to_key.store(false, Ordering::Release);
        }

        if !reported_fmt {
            reported_fmt = true;
            log::debug!("startup: first video frame decoded at {:.0} ms", crate::ms_since_start());
            let (pf, cs, hdr) = (av::pix_fmt_name(frame.sw_format()), color_desc(&frame), is_hdr(&frame));
            ctx.update_state(|st| {
                if let Some(v) = st.video.as_mut() {
                    v.pix_fmt = pf;
                    v.color = cs;
                    v.hdr = hdr;
                }
            });
        }

        // Transparent pictures keep their alpha, and the screen draws their
        // backdrop (the sequence's own, else the settings') beneath them on
        // the GPU, at the screen's size whatever the picture's. Linear light
        // (EXR) is encoded for display here. Filters would drop the alpha:
        // with any, they are laid over it here instead (below).
        let mut transparent = None;
        if super::alpha::needs_compositing(&frame) {
            let backdrop = sequence_file
                .as_deref()
                .and_then(crate::image_sequence::read)
                .and_then(|s| s.backdrop)
                .unwrap_or_else(|| ctx.controls.config.lock().backdrop);
            let view = ctx.controls.config.lock().linear_view;
            let alpha = super::alpha::has_alpha(frame.format());
            compositor.apply(&mut frame, None, view);
            if alpha {
                transparent = Some((backdrop, view));
            }
        }

        {
            let g = ctx.controls.video_adjust.lock();
            if g.0 != adj_gen {
                adj_gen = g.0;
                geometry = g.1.clone();
            }
        }
        cfg_check = cfg_check.wrapping_add(1);
        let now_gen = super::media_settings::generation();
        if cfg_check.is_multiple_of(30) || info.attached_pic || now_gen != settings_gen {
            settings_gen = now_gen;
            cfg = config();
        }
        if cfg_check.is_multiple_of(30) && cfg.upscaler.needs_libplacebo() {
            // A picture that may be enlarged any moment (a grid camera made
            // large): the device stays, as opening it stalls it 0.5 s.
            super::upscale::keep_alive();
        }
        let adj = geometry.with_picture(&cfg.picture);
        saw_interlaced |= frame.raw().flags & ff::AV_FRAME_FLAG_INTERLACED as c_int != 0;
        let t = ctx.controls.decode_size();
        if t != pending_target.0 {
            pending_target = (t, Instant::now());
        }
        // A graph (or the GPU resize) is rebuilt for a new size only once the
        // window has stopped changing size; meanwhile the presenter scales.
        // (Cover art is decoded again only once it has: see `redo_cover`.)
        let rebuilds = (graph.is_some() || source.is_some() || to_gpu.active) && !info.attached_pic;
        if t != target && (!rebuilds || pending_target.1.elapsed() >= RESIZE_SETTLE || serial != target_serial) {
            target = t;
        }
        target_serial = serial;
        let try_upscale = ctx.controls.target_known.load(Ordering::Relaxed)
            && broken_upscale.as_ref().is_none_or(|k| *k != upscale::ShaderSetKey::of(&cfg));

        // A screenshot the picture shown couldn't give (see
        // `Player::screenshot`): this one as decoded, before it is resized.
        let shots = std::mem::take(&mut *ctx.screenshot_req.lock());
        let shots: Vec<_> =
            shots.into_iter().map(|(path, kind, overlay)| (path, kind, overlay, frame.clone_ref())).collect();
        let mut on_gpu = false;
        if dec.is_hw(&frame) {
            let decoded = (frame.width(), frame.height(), frame_sar(&frame, &info));
            let resize = if ctx.controls.target_known.load(Ordering::Relaxed) && dec.can_resize(&frame) {
                gpu_resize(&adj, &cfg, &info, &frame, saw_interlaced, target, try_upscale)
            } else {
                None
            };
            let resized = resize.is_some_and(|rs| dec.resize_on_gpu(&mut frame, rs));
            source = resized.then_some(decoded);
            on_gpu = true;
        } else {
            source = None;
        }
        let full_range = frame.raw().color_range == ff::AVColorRange::AVCOL_RANGE_JPEG;
        let wanted = (
            cfg.color_transform.clone(),
            cfg.creative_style.clone(),
            full_range,
            super::color::stops(cfg.log_exposure).to_bits(),
        );
        if color.as_ref().is_none_or(|(key, _)| *key != wanted) {
            let camera = ctx.camera.lock().clone();
            // The transform here, in the filters; the creative look in
            // memory, laid over each picture by the presenter.
            let resolved = super::color::resolve(
                &wanted.0,
                &super::color::Style::Off,
                camera.as_ref(),
                full_range,
                cfg.log_exposure,
                &cfg.lut_dir,
            );
            let look = wanted.1.in_memory().map(Arc::new);
            if let Some(r) = &resolved {
                log::info!("color transform: {}", r.label);
            }
            if look.is_some() {
                log::info!("creative look: {}", wanted.1.label());
            }
            let can = upscale::available() || av::filter_available("lut3d");
            if resolved.is_some() && !broken_gpu_lut {
                upscale::prewarm_device();
            }
            // What the "LUT" badge tells.
            let transform = resolved.clone().filter(|_| can);
            *ctx.transform_shown.lock() = transform.clone();
            ctx.transform_full_range.store(full_range, Ordering::Release);
            // (A look the UI holds by hand stays.)
            if !ctx.look_held.load(Ordering::Acquire) {
                *ctx.color.lock() = super::color::shown(transform, look.as_ref().map(|_| &wanted.1));
                *ctx.look.lock() = look;
                ctx.look_gen.fetch_add(1, Ordering::AcqRel);
            }
            color = Some((wanted, resolved));
        }
        let lut = color.as_ref().and_then(|(_, r)| r.as_ref()).map(|r| r.lut.as_path());
        for (path, kind, overlay, native) in shots {
            let sar = frame_sar(&frame, &info);
            let native = native.and_then(|f| {
                if !dec.is_hw(&f) {
                    return Some(f);
                }
                let mut sw = Frame::new();
                super::decoder::download_frame(&f, &mut sw).then_some(sw)
            });
            match native {
                Some(native) if kind == ScreenshotKind::Unprocessed => {
                    super::present::save_screenshot(ctx.clone(), native, sar, path, overlay, None);
                }
                Some(native) => {
                    let job = SourceShot {
                        adj: adj.clone(),
                        cfg: cfg.clone(),
                        info: info.clone(),
                        interlaced: saw_interlaced,
                        lut: lut.map(std::path::Path::to_path_buf),
                    };
                    let ctx = ctx.clone();
                    std::thread::spawn(move || job.save(ctx, native, sar, path, overlay));
                }
                None => ctx.emit(PlayerEvent::Warning("Screenshot failed".into())),
            }
        }
        let mut chain =
            build_chain(&adj, &cfg, &info, &frame, saw_interlaced, target, try_upscale, lut, !broken_gpu_lut);
        if let Some((backdrop, view)) = transparent {
            if chain.desc.is_empty() {
                *ctx.backdrop.lock() = Some(backdrop);
            } else if let Some(desc) = keeping_alpha(&chain) {
                // Filters that keep alpha: the screen still draws the
                // backdrop, at its own size, untouched by them.
                chain.desc = desc;
                *ctx.backdrop.lock() = Some(backdrop);
            } else {
                // Filters to run that drop alpha: over the backdrop here,
                // its squares as large as the screen's once fitted.
                let (w, h) = (frame.width().max(1) as usize, frame.height().max(1) as usize);
                super::alpha::set_square(Some(((w, h), ctx.controls.target_size())));
                compositor.apply(&mut frame, Some(backdrop), view);
                super::alpha::set_square(None);
                *ctx.backdrop.lock() = None;
                transparent = None;
                chain =
                    build_chain(&adj, &cfg, &info, &frame, saw_interlaced, target, try_upscale, lut, !broken_gpu_lut);
            }
        }
        to_gpu.allowed = transparent.is_none()
            && cfg.hwdec != HwDecode::Off
            && chain.upscale.is_none()
            && ctx.controls.target_known.load(Ordering::Relaxed)
            && super::present::gpu_convert_ok();
        to_gpu.target = target;
        to_gpu.quality = cfg.scale_quality;
        // A window-sized picture with no filters left to run waits in the
        // queue on the GPU, and the presenter converts it there as it
        // downloads it. Anything else is downloaded now.
        if on_gpu {
            if source.is_some()
                && chain.desc.is_empty()
                && super::present::gpu_convert_ok()
                && super::decoder::frame_device(&frame) == Some(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA)
            {
                dec.release_downloads();
            } else if !dec.download(&mut frame) {
                frame.unref();
                continue;
            }
        }

        if chain.desc.is_empty() || broken_chain.as_ref() == Some(&chain) {
            graph = None;
            let sar = frame_sar(&frame, &info);
            let dur = frame_duration(&frame, tb, frame_dur);
            let vf = VideoFrame { frame: frame.take(), pts, duration: dur, serial, sar, source, fitted: false };
            if !push(&ctx, &dec, &mut to_gpu, vf) {
                continue;
            }
            continue;
        }

        // The deinterlacer first, in a graph of its own made again at each
        // seek (cheap): it gives the picture before (one late).
        if let Some(desc) = &chain.front {
            let shape = (frame.width(), frame.height(), frame.format());
            if front.as_ref().is_none_or(|(d, s, sh, _)| d != desc || *s != serial || *sh != shape) {
                let only = Chain { desc: desc.clone(), front: None, upscale: None, gpu_lut: false, fits: false };
                front = match make_graph(&frame, &info, &only) {
                    Ok(g) => Some((desc.clone(), serial, shape, g)),
                    Err(e) => {
                        log::warn!("deinterlacing failed: {e}");
                        None
                    }
                };
            }
            if let Some((.., g)) = front.as_mut() {
                if let Err(e) = g.push(&mut frame) {
                    log::debug!("{e}");
                    front = None;
                    frame.unref();
                    continue;
                }
                frame.unref();
                let otb = g.out_time_base();
                if !g.pull(&mut frame) {
                    continue;
                }
                let p = av::ts_to_secs(frame.raw().pts, otb);
                if p.is_finite() {
                    pts = p;
                }
            }
        } else {
            front = None;
        }

        let key = GraphKey {
            w: frame.width(),
            h: frame.height(),
            fmt: frame.format(),
            chain,
            sar: unsafe { ((*frame.0).sample_aspect_ratio.num, (*frame.0).sample_aspect_ratio.den) },
            serial,
        };
        // Kept across a seek: only its serial changes.
        if let Some((k, _)) = graph.as_mut()
            && k.serial != key.serial
            && kept_across_seeks(&key.chain)
            && (GraphKey { serial: key.serial, ..k.clone() }) == key
        {
            k.serial = key.serial;
        }
        if graph.as_ref().map(|(k, _)| k != &key).unwrap_or(true) {
            let t0 = Instant::now();
            graph_works = false;
            retimed = kept_across_seeks(&key.chain).then(Retimed::default);
            graph = match make_graph(&frame, &info, &key.chain) {
                Ok(g) => {
                    if key.chain.upscale.is_some() {
                        log::debug!("upscale: graph built in {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0);
                    }
                    Some((key, g))
                }
                Err(e) if key.chain.gpu_lut => {
                    // The next frame builds it with lut3d.
                    log::warn!("color transform on the GPU failed, on the CPU instead: {e}");
                    broken_gpu_lut = true;
                    frame.unref();
                    continue;
                }
                Err(e) if key.chain.upscale.is_some() => {
                    // Play on without it; the next frame builds the rest.
                    log::warn!("GPU upscaling disabled: {e}");
                    ctx.emit(PlayerEvent::Warning(format!("GPU upscaling failed: {e}")));
                    broken_upscale = Some(upscale::ShaderSetKey::of(&cfg));
                    frame.unref();
                    continue;
                }
                Err(e) => {
                    log::warn!("video filters disabled: {e}");
                    ctx.emit(PlayerEvent::Warning(format!("Video filter error: {e}")));
                    broken_chain = Some(key.chain.clone());
                    None
                }
            };
        }
        let Some((k, g)) = graph.as_mut() else {
            let sar = frame_sar(&frame, &info);
            let dur = frame_duration(&frame, tb, frame_dur);
            let vf = VideoFrame { frame: frame.take(), pts, duration: dur, serial, sar, source, fitted: false };
            push(&ctx, &dec, &mut to_gpu, vf);
            continue;
        };
        // libplacebo times its output by frame durations: give untimed
        // frames the stream's frame rate (or a tick).
        if (k.chain.upscale.is_some() || k.chain.gpu_lut) && frame.raw().duration <= 0 {
            let d = if frame_dur > 0.0 { (frame_dur / av::q2d(tb)).round() as i64 } else { 1 };
            unsafe { (*frame.0).duration = d.max(1) };
        }
        if let Some(r) = retimed.as_mut() {
            r.give(&mut frame, pts, serial);
        }
        if let Err(e) = g.push(&mut frame) {
            log::debug!("{e}");
            // Some filters only find out what they can't do from the first
            // picture: without this none would ever be shown.
            if !graph_works && k.chain.upscale.is_none() && !k.chain.gpu_lut {
                log::warn!("video filters disabled: {e}");
                ctx.emit(PlayerEvent::Warning(format!("Video filter error: {e}")));
                broken_chain = Some(k.chain.clone());
            }
            graph = None;
            frame.unref();
            continue;
        }
        frame.unref();
        let otb = g.out_time_base();
        while g.pull(&mut filtered) {
            graph_works = true;
            let mut p = av::ts_to_secs(filtered.raw().pts, otb);
            if let Some(r) = retimed.as_mut() {
                match r.take(filtered.raw().pts, otb, tb) {
                    Some((own, s)) if s == serial => p = own,
                    // From before the seek.
                    _ => {
                        filtered.unref();
                        continue;
                    }
                }
            }
            let sar = frame_sar(&filtered, &info);
            let dur = frame_duration(&filtered, otb, frame_dur);
            let vf = VideoFrame {
                frame: filtered.take(),
                pts: if p.is_finite() { p } else { pts },
                duration: dur,
                serial,
                sar,
                source,
                fitted: k.chain.fits,
            };
            if !push(&ctx, &dec, &mut to_gpu, vf) {
                break;
            }
        }
    }
}

/// Pictures in system memory sent to the GPU to be resized there
/// ([`GpuUpload`]), as hardware-decoded ones are, rather than by the
/// presenter's swscale.
struct ToGpu {
    up: GpuUpload,
    /// Set for each decoded picture: whether this may be done (no shader
    /// upscaling, the window size known), the size and the scaling filter.
    allowed: bool,
    target: (u32, u32),
    quality: ScaleQuality,
    /// The last picture went to the GPU.
    active: bool,
}

impl ToGpu {
    fn apply(&mut self, vf: &mut VideoFrame) {
        self.active = false;
        if !self.allowed || vf.source.is_some() {
            return;
        }
        let (w, h, sar) = (vf.frame.width(), vf.frame.height(), vf.sar);
        let (dw, dh) = super::present::gpu_size(w, h, sar, self.target);
        let resize = GpuResize { w: dw, h: dh, quality: self.quality };
        if GpuUpload::worth_it(&vf.frame, resize) && self.up.run(&mut vf.frame, resize) {
            vf.source = Some((w, h, sar));
            vf.sar = 1.0;
            self.active = true;
        }
    }
}

fn push(ctx: &SessionCtx, dec: &Decoder, to_gpu: &mut ToGpu, mut vf: VideoFrame) -> bool {
    to_gpu.apply(&mut vf);
    let q = dec.queue.clone();
    let ok = ctx.frames.push(vf, |s| q.serial() != s);
    if let Some(mut st) = ctx.shared.state.try_lock()
        && ctx.is_current()
    {
        st.decoded_frames += 1;
    }
    ok
}

fn frame_sar(f: &Frame, info: &StreamInfo) -> f64 {
    let s = f.raw().sample_aspect_ratio;
    if s.num > 0 && s.den > 0 { av::q2d(s) } else { info.sar }
}

fn frame_duration(f: &Frame, tb: ff::AVRational, fallback: f64) -> f64 {
    let d = f.raw().duration;
    if d > 0 { d as f64 * av::q2d(tb) } else { fallback }
}

/// A screenshot at the video's own size with every filter (`ScreenshotKind::
/// Source`): the decoded picture filtered again as playback filters it, but
/// not fitted to the window (never enlarged), on a thread of its own so
/// playback doesn't wait for it.
struct SourceShot {
    adj: VideoAdjust,
    cfg: EngineConfig,
    info: StreamInfo,
    interlaced: bool,
    lut: Option<std::path::PathBuf>,
}

impl SourceShot {
    fn save(
        self,
        ctx: Arc<SessionCtx>,
        mut native: Frame,
        sar: f64,
        path: std::path::PathBuf,
        overlay: Option<Arc<ShotOverlay>>,
    ) {
        // No window to fit, no upscaling, the color transform on the CPU
        // (a graph of its own on the GPU takes long to build).
        let huge = (u32::MAX / 4, u32::MAX / 4);
        let chain = build_chain(
            &self.adj,
            &self.cfg,
            &self.info,
            &native,
            self.interlaced,
            huge,
            false,
            self.lut.as_deref(),
            false,
        );
        let look = ctx.look.lock().clone();
        if chain.desc.is_empty() {
            return super::present::save_screenshot(ctx, native, sar, path, overlay, look);
        }
        let filtered = make_graph(&native, &self.info, &chain).and_then(|mut g| {
            g.push(&mut native)?;
            g.push_eof();
            let mut out = Frame::new();
            if g.pull(&mut out) { Ok(out) } else { Err(anyhow::anyhow!("no picture came out")) }
        });
        match filtered {
            Ok(out) => {
                let sar = frame_sar(&out, &self.info);
                super::present::save_screenshot(ctx, out, sar, path, overlay, look);
            }
            Err(e) => {
                log::warn!("screenshot: filtering failed: {e:#}");
                ctx.emit(PlayerEvent::Warning("Screenshot failed".into()));
            }
        }
    }
}

fn make_graph(frame: &Frame, info: &StreamInfo, chain: &Chain) -> anyhow::Result<Graph> {
    let f = frame.raw();
    let sar = if f.sample_aspect_ratio.num > 0 { f.sample_aspect_ratio } else { ff::AVRational { num: 1, den: 1 } };
    let tb = info.time_base;
    let fr = if info.frame_rate.num > 0 { info.frame_rate } else { ff::AVRational { num: 25, den: 1 } };
    let args = format!(
        "video_size={}x{}:pix_fmt={}:time_base={}/{}:pixel_aspect={}/{}:frame_rate={}/{}:colorspace={}:range={}",
        f.width,
        f.height,
        f.format,
        tb.num,
        tb.den,
        sar.num,
        sar.den,
        fr.num,
        fr.den,
        f.colorspace as c_int,
        f.color_range as c_int
    );
    let threads = std::thread::available_parallelism().map(|n| n.get().min(8) as i32).unwrap_or(4);
    if chain.upscale.is_some() || chain.gpu_lut {
        upscale::build_graph(|| {
            Graph::with_setup("buffer", &args, "buffersink", &chain.desc, threads, &mut |f| {
                upscale::setup_filter(f, chain.upscale.as_ref())
            })
        })
    } else {
        Graph::new("buffer", &args, "buffersink", &chain.desc, threads)
    }
}

fn color_desc(f: &Frame) -> String {
    unsafe {
        let r = f.raw();
        let cs = av::from_cstr(ff::av_color_space_name(r.colorspace)).unwrap_or_default();
        let pr = av::from_cstr(ff::av_color_primaries_name(r.color_primaries)).unwrap_or_default();
        let trc = av::from_cstr(ff::av_color_transfer_name(r.color_trc)).unwrap_or_default();
        let range = av::from_cstr(ff::av_color_range_name(r.color_range)).unwrap_or_default();
        let known = |v: &String| !v.is_empty() && v != "unknown" && v != "reserved" && v != "unspecified";
        let mut parts: Vec<String> = [cs, pr, trc].into_iter().filter(known).collect();
        parts.dedup();
        let range = match range.as_str() {
            "tv" => "limited range",
            "pc" => "full range",
            _ => "",
        };
        match (parts.is_empty(), range.is_empty()) {
            (true, true) => String::new(),
            (true, false) => range.to_string(),
            (false, true) => parts.join("/"),
            (false, false) => format!("{} ({range})", parts.join("/")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_balance_keeps_the_brightness() {
        assert_eq!(white_balance(0.0, 0.0), None);
        let [r, g, b] = white_balance(60.0, 0.0).unwrap();
        assert!(r > 1.0 && b < 1.0);
        let [_, g2, _] = white_balance(0.0, 50.0).unwrap();
        assert!(g2 < 1.0 && g > 0.0);
        for [r, g, b] in [white_balance(100.0, -100.0).unwrap(), white_balance(-70.0, 30.0).unwrap()] {
            assert!((0.2126 * r + 0.7152 * g + 0.0722 * b - 1.0).abs() < 1e-5);
        }
    }

    fn chain(desc: &str) -> Chain {
        Chain { desc: desc.into(), front: None, upscale: None, gpu_lut: false, fits: false }
    }

    #[test]
    fn filters_keep_alpha_except_tone_mapping() {
        let kept = keeping_alpha(&chain("eq=brightness=0.1,hqdn3d,hue=h=10")).unwrap();
        assert!(kept.starts_with("eq=brightness=0.1,split[navp_c][navp_a];"));
        assert!(kept.ends_with("alphamerge,hue=h=10"));
        assert_eq!(
            keeping_alpha(&chain("libplacebo=w=1:h=1:format=yuv444p,setsar=1")).unwrap(),
            "libplacebo=w=1:h=1:format=yuva444p,setsar=1"
        );
        assert!(keeping_alpha(&chain("zscale=t=linear,tonemap=tonemap=hable,format=yuv420p")).is_none());
    }

    #[test]
    fn the_denoiser_keeps_alpha_in_a_real_graph() {
        // The graph FFmpeg builds from it takes alpha through.
        let desc = keeping_alpha(&chain("hqdn3d")).unwrap();
        let mut graph = super::super::filters::Graph::new(
            "buffer",
            "video_size=8x8:pix_fmt=yuva444p:time_base=1/25",
            "buffersink",
            &desc,
            1,
        )
        .unwrap();
        let mut frame = super::super::av::Frame::new();
        unsafe {
            let f = &mut *frame.0;
            f.width = 8;
            f.height = 8;
            f.format = ff::AVPixelFormat::AV_PIX_FMT_YUVA444P as i32;
            assert!(ff::av_frame_get_buffer(frame.0, 0) >= 0);
            for p in 0..4 {
                for y in 0..8 {
                    let row = std::slice::from_raw_parts_mut(f.data[p].offset((y * f.linesize[p]) as isize), 8);
                    row.fill(if p == 3 { (y * 30) as u8 } else { 128 });
                }
            }
            f.pts = 0;
        }
        graph.push(&mut frame).unwrap();
        let mut out = super::super::av::Frame::new();
        assert!(graph.pull(&mut out));
        assert!(super::super::alpha::has_alpha(out.format()));
        unsafe {
            let f = &*out.0;
            let a = f.data[3];
            assert_eq!(*a.offset((5 * f.linesize[3]) as isize), 150);
        }
    }
}
