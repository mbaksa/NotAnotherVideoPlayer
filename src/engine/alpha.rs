//! Pictures with transparency (PNGs with alpha, videos with an alpha
//! channel) laid over a backdrop as they are decoded: black, white, a
//! checkerboard or a color (`Backdrop`). Done before filters and the GPU,
//! which would drop the alpha channel; the picture memory
//! (`picture_cache`) keeps them as decoded, so a new backdrop is drawn
//! without decoding them again.

use std::ffi::c_void;
use std::os::raw::c_int;
use std::ptr;

use ffmpeg_sys_next as ff;

use super::av::{self, Frame};
use super::types::{Backdrop, LinearView};

/// The settings' backdrop, for thumbnails (playback takes it from its config).
static DEFAULT: parking_lot::Mutex<Backdrop> = parking_lot::Mutex::new(Backdrop::Checkerboard);

static VIEW: parking_lot::Mutex<LinearView> = parking_lot::Mutex::new(LinearView::AgX);

pub fn set_default(backdrop: Backdrop, view: LinearView) {
    *DEFAULT.lock() = backdrop;
    *VIEW.lock() = view;
}

/// The settings' view of linear light, for thumbnails.
pub fn default_view() -> LinearView {
    *VIEW.lock()
}

/// The backdrop `path`'s pictures are laid over: an image sequence's own,
/// else the settings'.
pub fn backdrop_for(path: &std::path::Path) -> Backdrop {
    crate::image_sequence::read(path).and_then(|s| s.backdrop).unwrap_or_else(|| *DEFAULT.lock())
}

/// What a thumbnail cache records of the backdrop: an image sequence's (so
/// its thumbnails are made again when it changes); nothing for other files,
/// whose thumbnails would otherwise all be made again for the few with alpha.
pub fn thumbnail_key(path: &std::path::Path) -> String {
    // Thumbnails keep their alpha (the backdrop is laid under them when
    // they are shown), so only the view of linear light counts.
    if crate::image_sequence::read(path).is_some() { format!("alpha {:?}", default_view()) } else { String::new() }
}

/// A thumbnail (RGBA, straight alpha) laid over `backdrop`, in place, where
/// it is transparent: for what shows pictures without drawing a backdrop
/// beneath them (playlist rows, cards, sequence lanes).
pub fn flatten(pixels: &mut [u8], w: u32, h: u32, backdrop: Backdrop) {
    let (w, h) = (w as usize, h as usize);
    if pixels.len() < w * h * 4 || !any_transparent(pixels) {
        return;
    }
    blend(pixels, w * 4, w, h, backdrop);
}

/// `flatten` for BGRA pixels.
pub fn flatten_bgra(pixels: &mut [u8], w: u32, h: u32, backdrop: Backdrop) {
    let backdrop = match backdrop {
        Backdrop::Color(c) => Backdrop::Color((c & 0x00ff00) | ((c >> 16) & 0xff) | ((c & 0xff) << 16)),
        other => other,
    };
    flatten(pixels, w, h, backdrop);
}

/// Whether RGBA or BGRA `pixels` are transparent anywhere.
pub fn any_transparent(pixels: &[u8]) -> bool {
    pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 255)
}

/// Whether pictures in the pixel format named `name` can be transparent.
pub fn named_has_alpha(name: &str) -> bool {
    let name = av::cstr(name);
    has_alpha(unsafe { ff::av_get_pix_fmt(name.as_ptr()) } as c_int)
}

/// Whether pictures in `fmt` can be transparent.
pub fn has_alpha(fmt: c_int) -> bool {
    unsafe {
        let d = ff::av_pix_fmt_desc_get(std::mem::transmute::<c_int, ff::AVPixelFormat>(fmt));
        !d.is_null()
            && (*d).flags & ff::AV_PIX_FMT_FLAG_ALPHA as u64 != 0
            && (*d).flags & ff::AV_PIX_FMT_FLAG_HWACCEL as u64 == 0
    }
}

/// Whether pictures in `fmt` hold linear light as floats (EXR): they need
/// encoding for display, which swscale doesn't do.
fn is_float(fmt: c_int) -> bool {
    unsafe {
        let d = ff::av_pix_fmt_desc_get(std::mem::transmute::<c_int, ff::AVPixelFormat>(fmt));
        !d.is_null() && (*d).flags & ff::AV_PIX_FMT_FLAG_FLOAT as u64 != 0
    }
}

/// Whether a picture needs `Compositor::apply`: transparent, or linear
/// floats (EXR) to be encoded for display.
pub fn needs_compositing(frame: &Frame) -> bool {
    let fmt = frame.format();
    has_alpha(fmt) || is_float(fmt) || frame.raw().color_trc == ff::AVColorTransferCharacteristic::AVCOL_TRC_LINEAR
}

/// Linear light to sRGB, 8 bits, by table.
const SRGB_STEPS: usize = 16384;

fn srgb_table() -> &'static [u8] {
    static TABLE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        (0..SRGB_STEPS)
            .map(|i| {
                let l = i as f64 / (SRGB_STEPS - 1) as f64;
                let v = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
                (v * 255.0).round().clamp(0.0, 255.0) as u8
            })
            .collect()
    })
}

fn srgb_to_linear(v: u8) -> f32 {
    let v = v as f32 / 255.0;
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// Lays pictures with alpha over a backdrop (one per video thread).
pub struct Compositor {
    sws: *mut ff::SwsContext,
    key: (c_int, c_int, c_int),
}

// SAFETY: used by one thread at a time.
unsafe impl Send for Compositor {}

impl Drop for Compositor {
    fn drop(&mut self) {
        unsafe { ff::sws_freeContext(self.sws) };
    }
}

impl Default for Compositor {
    fn default() -> Self {
        Self { sws: ptr::null_mut(), key: (0, 0, 0) }
    }
}

impl Compositor {
    /// `frame` laid over `backdrop` as opaque RGBA, if it has alpha.
    /// Without a backdrop the alpha stays (the screen draws the backdrop
    /// beneath it, on the GPU): linear light is still encoded for display,
    /// as straight-alpha RGBA, and anything else is left as it is.
    /// The pictures it came from stay as they were.
    pub fn apply(&mut self, frame: &mut Frame, backdrop: Option<Backdrop>, view: LinearView) -> bool {
        let fmt = frame.format();
        let linear = is_float(fmt) || frame.raw().color_trc == ff::AVColorTransferCharacteristic::AVCOL_TRC_LINEAR;
        if (!has_alpha(fmt) || backdrop.is_none()) && !linear {
            return false;
        }
        let (w, h) = (frame.width(), frame.height());
        if w <= 0 || h <= 0 {
            return false;
        }
        // Planar floats (what FFmpeg's EXR decoder gives; swscale can't read
        // half floats) are read here.
        if linear && let Some(out) = planar_float(frame, backdrop, view) {
            frame.unref();
            let mut out = out;
            unsafe { ff::av_frame_move_ref(frame.0, out.0) };
            out.unref();
            return true;
        }
        unsafe {
            let rgba = ff::AVPixelFormat::AV_PIX_FMT_RGBA;
            // Linear light is converted as floats and encoded here.
            let wanted = if linear { ff::AVPixelFormat::AV_PIX_FMT_RGBAF32LE } else { rgba };
            let key = (w, h, fmt);
            if self.sws.is_null() || self.key != key {
                ff::sws_freeContext(self.sws);
                self.sws = ptr::null_mut();
                let ctx = ff::sws_alloc_context();
                if ctx.is_null() {
                    return false;
                }
                let set = |k: &str, v: i64| {
                    let k = av::cstr(k);
                    ff::av_opt_set_int(ctx as *mut c_void, k.as_ptr(), v, 0);
                };
                set("srcw", w as i64);
                set("srch", h as i64);
                set("src_format", fmt as i64);
                set("dstw", w as i64);
                set("dsth", h as i64);
                set("dst_format", wanted as i64);
                set("sws_flags", ff::SwsFlags::SWS_POINT as i64);
                if ff::sws_init_context(ctx, ptr::null_mut(), ptr::null_mut()) < 0 {
                    ff::sws_freeContext(ctx);
                    log::warn!("cannot lay {} pictures over a backdrop", av::pix_fmt_name(fmt));
                    return false;
                }
                self.sws = ctx;
                self.key = key;
            }
            let out = Frame::new();
            (*out.0).format = wanted as c_int;
            (*out.0).width = w;
            (*out.0).height = h;
            if ff::av_frame_get_buffer(out.0, 0) < 0 {
                return false;
            }
            let src = frame.raw();
            let r = ff::sws_scale(
                self.sws,
                src.data.as_ptr() as *const *const u8,
                src.linesize.as_ptr(),
                0,
                h,
                (*out.0).data.as_ptr(),
                (*out.0).linesize.as_ptr(),
            );
            if r <= 0 {
                return false;
            }
            let out = if linear {
                let encoded = Frame::new();
                (*encoded.0).format = rgba as c_int;
                (*encoded.0).width = w;
                (*encoded.0).height = h;
                if ff::av_frame_get_buffer(encoded.0, 0) < 0 {
                    return false;
                }
                let (src_stride, dst_stride) = ((*out.0).linesize[0] as usize, (*encoded.0).linesize[0] as usize);
                let floats = std::slice::from_raw_parts((*out.0).data[0], src_stride * h as usize);
                let bytes = std::slice::from_raw_parts_mut((*encoded.0).data[0], dst_stride * h as usize);
                encode_linear(
                    floats,
                    src_stride,
                    bytes,
                    dst_stride,
                    w as usize,
                    h as usize,
                    has_alpha(fmt),
                    backdrop,
                    view,
                );
                encoded
            } else {
                let stride = (*out.0).linesize[0] as usize;
                let pixels = std::slice::from_raw_parts_mut((*out.0).data[0], stride * h as usize);
                if let Some(backdrop) = backdrop {
                    blend(pixels, stride, w as usize, h as usize, backdrop);
                }
                out
            };
            ff::av_frame_copy_props(out.0, frame.0);
            (*out.0).color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_IEC61966_2_1;
            (*out.0).colorspace = ff::AVColorSpace::AVCOL_SPC_RGB;
            (*out.0).color_range = ff::AVColorRange::AVCOL_RANGE_JPEG;
            let mut out = out;
            frame.unref();
            ff::av_frame_move_ref(frame.0, out.0);
            out.unref();
        }
        true
    }
}

/// The backdrop's two colors (the checkerboard's squares; one color twice).
pub fn backdrop_colors(backdrop: Backdrop) -> ([u8; 3], [u8; 3]) {
    let color = |c: u32| [(c >> 16) as u8, (c >> 8) as u8, c as u8];
    match backdrop {
        Backdrop::Black => ([0; 3], [0; 3]),
        Backdrop::White => ([255; 3], [255; 3]),
        Backdrop::Checkerboard => ([0x99; 3], [0x66; 3]),
        Backdrop::Color(c) => (color(c), color(c)),
    }
}

const AGX_MIN_EV: f32 = -12.473_93;
const AGX_MAX_EV: f32 = 4.026_069;
const AGX_INSET: [[f32; 3]; 3] = [
    [0.842_479_06, 0.078_433_6, 0.079_223_745],
    [0.042_328_242, 0.878_468_6, 0.079_166_13],
    [0.042_375_654, 0.078_433_6, 0.879_143],
];
const AGX_OUTSET: [[f32; 3]; 3] = [
    [1.196_879, -0.098_020_88, -0.099_029_74],
    [-0.052_896_85, 1.151_903_1, -0.098_961_18],
    [-0.052_971_635, -0.098_043_45, 1.151_073_7],
];

fn mul3(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

/// AgX's curve for one channel (after the inset matrix): log2 encoded
/// between its exposures, then its sigmoid.
fn agx_curve(x: f32) -> f32 {
    let x = (x.max(1e-10).log2().clamp(AGX_MIN_EV, AGX_MAX_EV) - AGX_MIN_EV) / (AGX_MAX_EV - AGX_MIN_EV);
    let (x2, x4) = (x * x, x * x * x * x);
    15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x - 0.00232
}

/// Blender's AgX view transform (the "minimal AgX" fit of its curve):
/// linear Rec.709 light to display sRGB, 0–1.
#[cfg_attr(not(test), allow(dead_code))]
fn agx(c: [f32; 3]) -> [f32; 3] {
    // The curve's output is display-encoded already (its 2.2 power and the
    // screen's sRGB nearly cancel).
    mul3(&AGX_OUTSET, mul3(&AGX_INSET, c).map(agx_curve)).map(|x| x.clamp(0.0, 1.0))
}

/// [`agx_curve`] by table: a float's bits from its exponent and its top
/// `AGX_BITS` mantissa bits pick an entry (the curve goes by log2, which
/// those follow), the rest of the mantissa interpolates. Within 1e-4 of the
/// curve, about five times faster than log2 and the polynomial.
struct AgxTable {
    entries: Vec<f32>,
    /// The first entry's bits (shifted), and the curve's ends.
    base: u32,
    low: f32,
    high: f32,
}

const AGX_BITS: u32 = 8;
const AGX_SHIFT: u32 = 23 - AGX_BITS;

impl AgxTable {
    fn get() -> &'static Self {
        static TABLE: std::sync::OnceLock<AgxTable> = std::sync::OnceLock::new();
        TABLE.get_or_init(|| {
            let (lo, hi) = (AGX_MIN_EV.exp2(), AGX_MAX_EV.exp2());
            let base = lo.to_bits() >> AGX_SHIFT;
            let last = (hi.to_bits() >> AGX_SHIFT) + 1;
            let entries = (base..=last).map(|k| agx_curve(f32::from_bits(k << AGX_SHIFT))).collect();
            Self { entries, base, low: lo, high: hi }
        })
    }

    #[inline]
    fn curve(&self, x: f32) -> f32 {
        if x.is_nan() || x <= self.low {
            return self.entries[0];
        }
        if x >= self.high {
            return agx_curve(self.high);
        }
        let bits = x.to_bits();
        let i = ((bits >> AGX_SHIFT) - self.base) as usize;
        let frac = (bits & ((1 << AGX_SHIFT) - 1)) as f32 / (1 << AGX_SHIFT) as f32;
        let (a, b) = (self.entries[i], self.entries[i + 1]);
        a + (b - a) * frac
    }

    /// [`agx`] with the curve by table.
    #[inline]
    fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        mul3(&AGX_OUTSET, mul3(&AGX_INSET, c).map(|x| self.curve(x))).map(|x| x.clamp(0.0, 1.0))
    }
}

/// Linear-light RGBA floats (EXR: alpha premultiplied, as OpenEXR stores
/// it) over the backdrop, encoded for display, opaque. Standard: laid over
/// in linear light and encoded as sRGB; AgX: the color (alpha taken out)
/// through AgX, then laid over as a straight-alpha image is.
#[allow(clippy::too_many_arguments)]
fn encode_linear(
    floats: &[u8],
    src_stride: usize,
    bytes: &mut [u8],
    dst_stride: usize,
    w: usize,
    h: usize,
    alpha: bool,
    backdrop: Option<Backdrop>,
    view: LinearView,
) {
    let read = |y: usize, row: &mut [[f32; 4]]| {
        let src = &floats[y * src_stride..y * src_stride + w * 16];
        for (x, px) in row.iter_mut().enumerate() {
            let p = &src[x * 16..x * 16 + 16];
            *px = [0, 1, 2, 3].map(|i| f32::from_le_bytes([p[i * 4], p[i * 4 + 1], p[i * 4 + 2], p[i * 4 + 3]]));
        }
    };
    encode_rows(read, bytes, dst_stride, w, h, alpha, backdrop, view);
}

/// As [`encode_linear`], with each row's RGBA floats from `read`, called
/// on the worker threads (so reading the source runs in parallel too).
#[allow(clippy::too_many_arguments)]
fn encode_rows(
    read: impl Fn(usize, &mut [[f32; 4]]) + Sync,
    bytes: &mut [u8],
    dst_stride: usize,
    w: usize,
    h: usize,
    alpha: bool,
    backdrop: Option<Backdrop>,
    view: LinearView,
) {
    let table = srgb_table();
    // No backdrop: straight alpha kept, for the screen to lay over its own.
    let keep = backdrop.is_none();
    let (a8, b8) = backdrop_colors(backdrop.unwrap_or(Backdrop::Black));
    let lin = |c: [u8; 3]| c.map(srgb_to_linear);
    let (a, b) = (lin(a8), lin(b8));
    let size = square(w, h);
    let encode = |v: f32| table[((v.clamp(0.0, 1.0) * (SRGB_STEPS - 1) as f32) + 0.5) as usize];
    let threads = std::thread::available_parallelism().map(|n| n.get().min(16)).unwrap_or(4);
    let rows_each = h.div_ceil(threads).max(1);
    let read = &read;
    let agx_table = AgxTable::get();
    std::thread::scope(|s| {
        for (chunk_index, chunk) in bytes.chunks_mut(dst_stride * rows_each).enumerate() {
            s.spawn(move || {
                let mut src = vec![[0f32; 4]; w];
                for (r, row) in chunk.chunks_mut(dst_stride).enumerate() {
                    let y = chunk_index * rows_each + r;
                    if y >= h {
                        break;
                    }
                    read(y, &mut src);
                    for x in 0..w {
                        let p = src[x];
                        let f = |i: usize| p[i];
                        let alpha_v = if alpha { f(3).clamp(0.0, 1.0) } else { 1.0 };
                        let checker = (x / size + y / size).is_multiple_of(2);
                        let o = &mut row[x * 4..x * 4 + 4];
                        // Values are 0..1 here, so adding a half and truncating
                        // rounds (`round` is a libm call on baseline x86-64).
                        let byte = |v: f32| (v * 255.0 + 0.5) as u8;
                        let unpremultiply = if alpha_v > 0.0 { 1.0 / alpha_v } else { 0.0 };
                        if keep {
                            // EXR color is premultiplied: taken out here.
                            let color = |c: usize| f(c) * unpremultiply;
                            match view {
                                LinearView::Standard => {
                                    for (c, o) in o[..3].iter_mut().enumerate() {
                                        *o = encode(color(c));
                                    }
                                }
                                LinearView::AgX => {
                                    let shown = agx_table.apply([color(0), color(1), color(2)]);
                                    for (o, v) in o[..3].iter_mut().zip(shown) {
                                        *o = byte(v);
                                    }
                                }
                            }
                            o[3] = byte(alpha_v);
                            continue;
                        }
                        match view {
                            LinearView::Standard => {
                                let bg = if checker { a } else { b };
                                for c in 0..3 {
                                    o[c] = encode(f(c) + bg[c] * (1.0 - alpha_v));
                                }
                            }
                            LinearView::AgX => {
                                let bg = if checker { a8 } else { b8 };
                                let shown = if alpha_v > 0.0 {
                                    agx_table.apply([f(0), f(1), f(2)].map(|v| v * unpremultiply))
                                } else {
                                    [0.0; 3]
                                };
                                for c in 0..3 {
                                    let v = shown[c] * alpha_v + bg[c] as f32 / 255.0 * (1.0 - alpha_v);
                                    o[c] = byte(v.clamp(0.0, 1.0));
                                }
                            }
                        }
                        o[3] = 255;
                    }
                }
            });
        }
    });
}

/// Every half float's value, made once.
fn half_table() -> &'static [f32] {
    static TABLE: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| (0..=u16::MAX).map(half).collect())
}

/// IEEE half float to f32.
fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((bits >> 10) & 0x1f) as i32;
    let mant = (bits & 0x3ff) as f32;
    match exp {
        0 => sign * mant * 2f32.powi(-24),
        31 => {
            if mant == 0.0 {
                sign * f32::INFINITY
            } else {
                0.0
            }
        }
        e => sign * (1.0 + mant / 1024.0) * 2f32.powi(e - 15),
    }
}

/// A planar float picture (`gbrp(a)f16le`, `gbrp(a)f32le`: planes G, B, R,
/// A) to linear RGBA floats, then over the backdrop and encoded as
/// `encode_linear` does. `None` for other formats.
fn planar_float(frame: &Frame, backdrop: Option<Backdrop>, view: LinearView) -> Option<Frame> {
    use ff::AVPixelFormat::*;
    let fmt: ff::AVPixelFormat = unsafe { std::mem::transmute(frame.format()) };
    let (bytes, alpha) = match fmt {
        AV_PIX_FMT_GBRPF16LE => (2, false),
        AV_PIX_FMT_GBRAPF16LE => (2, true),
        AV_PIX_FMT_GBRPF32LE => (4, false),
        AV_PIX_FMT_GBRAPF32LE => (4, true),
        _ => return None,
    };
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let raw = frame.raw();
    let planes = if alpha { 4 } else { 3 };
    // Each row read on the worker threads, half floats by table.
    let halves = half_table();
    let base: [usize; 4] = [2usize, 0, 1, 3].map(|plane| raw.data[plane] as usize);
    let strides: [usize; 4] = [2usize, 0, 1, 3].map(|plane| raw.linesize[plane] as usize);
    let read = move |y: usize, row: &mut [[f32; 4]]| {
        for i in 0..planes {
            let line = unsafe { std::slice::from_raw_parts((base[i] + y * strides[i]) as *const u8, w * bytes) };
            if bytes == 2 {
                for (px, b) in row.iter_mut().zip(line.as_chunks::<2>().0) {
                    px[i] = halves[u16::from_le_bytes(*b) as usize];
                }
            } else {
                for (px, b) in row.iter_mut().zip(line.as_chunks::<4>().0) {
                    px[i] = f32::from_le_bytes(*b);
                }
            }
        }
        if planes == 3 {
            for px in row.iter_mut() {
                px[3] = 1.0;
            }
        }
    };
    unsafe {
        let out = Frame::new();
        (*out.0).format = AV_PIX_FMT_RGBA as c_int;
        (*out.0).width = w as c_int;
        (*out.0).height = h as c_int;
        if ff::av_frame_get_buffer(out.0, 0) < 0 {
            return None;
        }
        let dst_stride = (*out.0).linesize[0] as usize;
        let dst = std::slice::from_raw_parts_mut((*out.0).data[0], dst_stride * h);
        encode_rows(read, dst, dst_stride, w, h, alpha, backdrop, view);
        ff::av_frame_copy_props(out.0, frame.0);
        (*out.0).color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_IEC61966_2_1;
        (*out.0).colorspace = ff::AVColorSpace::AVCOL_SPC_RGB;
        (*out.0).color_range = ff::AVColorRange::AVCOL_RANGE_JPEG;
        Some(out)
    }
}

/// The screen's checkerboard squares, in device pixels (the UI sets it).
static SCREEN_SQUARE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(24);

thread_local! {
    /// This thread's pictures' squares, when set (`set_square`).
    static SQUARE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// The checkerboard squares the screen draws beneath transparent pictures,
/// in device pixels.
pub fn set_screen_square(px: u32) {
    SCREEN_SQUARE.store(px.max(1), std::sync::atomic::Ordering::Relaxed);
}

/// The squares this thread lays pictures `w`×`h` over while they are
/// shown fitted into `shown` (device pixels): as large on screen as the
/// squares the screen draws, whatever the picture's size. `None`: back to
/// the default.
pub fn set_square(picture: Option<((usize, usize), (u32, u32))>) {
    let size = picture.map(|((w, h), (tw, th))| {
        let fit = (tw as f32 / w.max(1) as f32).min(th as f32 / h.max(1) as f32);
        let screen = SCREEN_SQUARE.load(std::sync::atomic::Ordering::Relaxed) as f32;
        ((screen / fit.max(1e-3)).round() as usize).max(1)
    });
    SQUARE.set(size);
}

/// The checkerboard's squares: the thread's (`set_square`), else about 24
/// across the shorter side.
fn square(w: usize, h: usize) -> usize {
    SQUARE.get().unwrap_or((w.min(h) / 24).max(8))
}

/// Straight (not premultiplied) alpha over the backdrop, in place; the
/// result is opaque.
fn blend(pixels: &mut [u8], stride: usize, w: usize, h: usize, backdrop: Backdrop) {
    let (a, b) = backdrop_colors(backdrop);
    let size = square(w, h);
    let threads =
        if w * h < 200_000 { 1 } else { std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4) };
    let rows_each = h.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (chunk_index, chunk) in pixels.chunks_mut(stride * rows_each).enumerate() {
            s.spawn(move || {
                for (r, row) in chunk.chunks_mut(stride).enumerate() {
                    let y = chunk_index * rows_each + r;
                    for x in 0..w {
                        let p = &mut row[x * 4..x * 4 + 4];
                        let alpha = p[3] as u32;
                        if alpha == 255 {
                            continue;
                        }
                        let bg = if (x / size + y / size).is_multiple_of(2) { a } else { b };
                        for c in 0..3 {
                            p[c] = ((p[c] as u32 * alpha + bg[c] as u32 * (255 - alpha) + 127) / 255) as u8;
                        }
                        p[3] = 255;
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_transparent_blue_over_white() {
        let mut px = vec![0, 0, 255, 128, 10, 20, 30, 255, 200, 0, 0, 0, 0, 0, 0, 0];
        blend(&mut px, 8, 2, 2, Backdrop::White);
        assert_eq!(&px[0..4], &[127, 127, 255, 255]);
        assert_eq!(&px[4..8], &[10, 20, 30, 255]);
        assert_eq!(&px[8..12], &[255, 255, 255, 255]);
    }

    #[test]
    fn linear_light_is_encoded_for_display() {
        // Linear 0.214 is sRGB 127; half-covered white
        // (premultiplied 0.5) over black is linear 0.5, sRGB 188.
        let px: Vec<u8> =
            [0.214f32, 0.214, 0.214, 1.0, 0.5, 0.5, 0.5, 0.5].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut out = vec![0u8; 8];
        encode_linear(&px, 32, &mut out, 8, 2, 1, true, Some(Backdrop::Black), LinearView::Standard);
        assert_eq!(&out, &[127, 127, 127, 255, 188, 188, 188, 255]);
        // Kept transparent: the color with its alpha (white, half covered).
        encode_linear(&px, 32, &mut out, 8, 2, 1, true, None, LinearView::Standard);
        assert_eq!(&out, &[127, 127, 127, 255, 255, 255, 255, 128]);
        // AgX: mid grey (0.18) near the middle, and 1.0 well short of white.
        // The table follows the curve closely everywhere.
        let table = AgxTable::get();
        let mut worst = 0f32;
        for i in 0..200_000 {
            let x = (i as f32 / 10_000. - 14.).exp2();
            worst = worst.max((table.curve(x) - agx_curve(x)).abs());
        }
        assert!(worst < 1e-4, "{worst}");
        let grey = agx([0.18; 3])[0];
        assert!((0.42..0.52).contains(&grey), "{grey}");
        assert!(agx([1.0; 3])[0] < 0.85);
    }

    #[test]
    fn half_floats() {
        assert_eq!(half(0x3c00), 1.0);
        assert_eq!(half(0x3800), 0.5);
        assert_eq!(half(0x0000), 0.0);
        assert!((half(0x3266) - 0.2).abs() < 1e-3);
    }

    #[test]
    fn backdrops_as_text() {
        for b in [Backdrop::Black, Backdrop::White, Backdrop::Checkerboard, Backdrop::Color(0x12abef)] {
            assert_eq!(Backdrop::from_text(&b.to_text()), Some(b));
        }
        assert_eq!(super::super::types::parse_hex_color("#fff"), Some(0xffffff));
        assert_eq!(super::super::types::parse_hex_color("zz0000"), None);
    }
}
