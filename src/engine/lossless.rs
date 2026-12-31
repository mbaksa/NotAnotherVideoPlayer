//! Cutting a file without recompression: its keyframes (where a cut can
//! start), and remuxing a stretch of it into a new file of the same kind,
//! every packet copied.

use super::av::{self, Packet, ff};
use std::os::raw::c_int;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

/// A file's keyframes, in player time (seconds from the file's start).
#[derive(Clone, Debug, Default)]
pub struct Keyframes {
    pub times: Vec<f64>,
}

impl Keyframes {
    /// The keyframe nearest `t`.
    pub fn nearest(&self, t: f64) -> Option<f64> {
        let i = self.times.partition_point(|&k| k < t);
        let after = self.times.get(i).copied();
        let before = i.checked_sub(1).and_then(|i| self.times.get(i)).copied();
        match (before, after) {
            (Some(b), Some(a)) => Some(if t - b <= a - t { b } else { a }),
            (b, a) => b.or(a),
        }
    }

    /// Where a stream-copied stretch asked for as `in_t`–`out_t` starts:
    /// In on the nearest keyframe (the next one if that is at Out or past
    /// it). Out stays: [`remux`] ends there exactly when the pictures aren't
    /// reordered, else at most a few pictures later ([`end_at`]).
    pub fn snap(&self, in_t: f64, out_t: f64) -> (f64, f64) {
        let start = match self.nearest(in_t) {
            Some(k) if k < out_t - 1e-3 => k,
            _ => self.times.iter().rev().copied().find(|&k| k < out_t - 1e-3).unwrap_or(in_t),
        };
        (start, out_t.max(start))
    }
}

/// The best video stream of `ic`, if any (not cover art).
fn video_stream(ic: &av::FormatCtx) -> Option<usize> {
    (0..ic.nb_streams()).find(|&i| unsafe {
        let st = &*ic.stream(i);
        (*st.codecpar).codec_type == ff::AVMediaType::AVMEDIA_TYPE_VIDEO
            && st.disposition & ff::AV_DISPOSITION_ATTACHED_PIC as c_int == 0
    })
}

fn start_of(ic: &av::FormatCtx) -> f64 {
    let s = ic.get().start_time;
    if s == ff::AV_NOPTS_VALUE { 0.0 } else { s as f64 / f64::from(ff::AV_TIME_BASE) }
}

/// The keyframes of `path`'s video. MP4 and MOV list them in their index
/// (read at once, their times shifted by the first picture's reorder
/// delay); anything else is read through once by the packet analysis,
/// whose cache (`cache_dir`) keeps them.
pub fn keyframes(path: &Path, cache_dir: &Path, stop: &AtomicBool) -> anyhow::Result<Keyframes> {
    let ic = super::demux::open_packet_input(path)?;
    let stream = video_stream(&ic).ok_or_else(|| anyhow::anyhow!("no video"))?;
    let start = start_of(&ic);
    let tb = unsafe { (*ic.stream(stream)).time_base };
    let secs = |ts: i64| av::ts_to_secs(ts, tb) - start;
    let mp4 = unsafe { std::ffi::CStr::from_ptr((*ic.get().iformat).name) }.to_string_lossy().contains("mp4");
    if mp4 {
        let st = ic.stream(stream);
        let count = unsafe { ff::avformat_index_get_entries_count(st) };
        if count > 0 {
            // The index has decoding times: pictures show later by the
            // first one's reorder delay.
            let delay = first_reorder_delay(&ic, stream).unwrap_or(0);
            let mut times: Vec<f64> = (0..count)
                .filter_map(|i| unsafe {
                    let e = ff::avformat_index_get_entry(st, i);
                    (!e.is_null() && (*e).flags() as c_int & ff::AVINDEX_KEYFRAME as c_int != 0)
                        .then(|| secs((*e).timestamp + delay))
                })
                .collect();
            times.sort_by(f64::total_cmp);
            times.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
            if !times.is_empty() {
                return Ok(Keyframes { times });
            }
        }
    }
    drop(ic);
    let report = super::packet_analysis::cache::load_or_scan_keyframes(path, stream, cache_dir, || {
        !stop.load(Ordering::Relaxed)
    })?
    .report;
    let mut times = report.keyframe_times();
    times.sort_by(f64::total_cmp);
    Ok(Keyframes { times })
}

/// What the keyframes' strip shows besides the places a cut can start:
/// I-frames of open GOPs (whole pictures, but those after them may lean on
/// the GOP before, so no clean start) and damaged packets, in player time.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct FrameMarks {
    pub open: Vec<f64>,
    pub damaged: Vec<f64>,
}

/// The kind of picture a video packet starts, from its first slice's NAL
/// header (H.264, HEVC).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Picture {
    /// IDR (HEVC: IDR, BLA without leading pictures): a clean start.
    Clean,
    /// An I-frame pictures after it may lean past (H.264 non-IDR I, HEVC CRA/BLA).
    Open,
    Other,
}

/// The NAL units of `data`: Annex B (start codes) or each `len_size`
/// bytes of length first.
fn nal_units(data: &[u8], len_size: usize) -> Vec<&[u8]> {
    let mut units = Vec::new();
    if data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]) {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                starts.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        for (k, &s) in starts.iter().enumerate() {
            let e = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
            units.push(&data[s..e.max(s)]);
        }
        return units;
    }
    let mut i = 0;
    while len_size > 0 && i + len_size <= data.len() {
        let n = data[i..i + len_size].iter().fold(0usize, |a, &b| (a << 8) | usize::from(b));
        i += len_size;
        if n == 0 || i + n > data.len() {
            break;
        }
        units.push(&data[i..i + n]);
        i += n;
    }
    units
}

/// Exp-Golomb numbers from the start of a slice header (emulation
/// prevention bytes skipped).
struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.bit / 8)?;
        let b = (byte >> (7 - self.bit % 8)) & 1;
        self.bit += 1;
        Some(u32::from(b))
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let mut v = 0u32;
        for _ in 0..zeros {
            v = (v << 1) | self.bit()?;
        }
        Some((1u32 << zeros) - 1 + v)
    }
}

fn unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len().min(64));
    let mut zeros = 0;
    for &b in data.iter().take(64) {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

fn picture_kind(data: &[u8], len_size: usize, hevc: bool) -> Picture {
    for nal in nal_units(data, len_size) {
        let Some(&head) = nal.first() else { continue };
        if hevc {
            let kind = (head >> 1) & 0x3f;
            if kind < 32 {
                return match kind {
                    18..=20 => Picture::Clean,
                    16 | 17 | 21 => Picture::Open,
                    _ => Picture::Other,
                };
            }
        } else {
            match head & 0x1f {
                5 => return Picture::Clean,
                1 => {
                    // first_mb_in_slice, then slice_type: I is 2 or 7 (SI 4, 9).
                    let bytes = unescape(&nal[1..]);
                    let mut bits = Bits { data: &bytes, bit: 0 };
                    let kind = bits.ue().and_then(|_| bits.ue());
                    return if matches!(kind, Some(2 | 4 | 7 | 9)) { Picture::Open } else { Picture::Other };
                }
                _ => {}
            }
        }
    }
    Picture::Other
}

/// The length of NAL lengths in `extradata` (avcC, hvcC), if it is one.
fn nal_length_size(extradata: &[u8], hevc: bool) -> usize {
    if hevc {
        if extradata.len() > 22 && extradata[0] == 1 { usize::from(extradata[21] & 3) + 1 } else { 4 }
    } else if extradata.len() > 5 && extradata[0] == 1 {
        usize::from(extradata[4] & 3) + 1
    } else {
        4
    }
}

/// The open-GOP I-frames and damaged packets of `path`'s video: every
/// packet read once (no decoding), kept in `cache_dir` by file, size and
/// change time. H.264 and HEVC pictures are told by their NAL headers
/// (an open-GOP I-frame may be among the places a cut can start, in
/// containers flagging every I-frame); other codecs' key-flagged packets
/// that aren't in `cut` (the places a cut can start) count as open.
pub fn frame_marks(path: &Path, cut: &[f64], cache_dir: &Path, stop: &AtomicBool) -> anyhow::Result<FrameMarks> {
    let meta = std::fs::metadata(path)?;
    let stamp = format!(
        "{}\u{1f}{}\u{1f}{}",
        path.display(),
        meta.len(),
        meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
    );
    let hash = stamp.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    let file = cache_dir.join("frame-marks").join(format!("v1-{hash:016x}.json"));
    if let Ok(bytes) = std::fs::read(&file)
        && let Ok(marks) = serde_json::from_slice::<FrameMarks>(&bytes)
    {
        return Ok(marks);
    }
    let ic = super::demux::open_packet_input(path)?;
    let video = video_stream(&ic).ok_or_else(|| anyhow::anyhow!("no video"))?;
    let start = start_of(&ic);
    let (tb, codec, extradata) = unsafe {
        let st = &*ic.stream(video);
        let par = &*st.codecpar;
        let extra = if par.extradata.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(par.extradata, par.extradata_size.max(0) as usize).to_vec()
        };
        (st.time_base, par.codec_id, extra)
    };
    let hevc = codec == ff::AVCodecID::AV_CODEC_ID_HEVC;
    let parsed = hevc || codec == ff::AVCodecID::AV_CODEC_ID_H264;
    let len_size = nal_length_size(&extradata, hevc);
    let mut marks = FrameMarks::default();
    let mut packet = Packet::new();
    loop {
        anyhow::ensure!(!stop.load(Ordering::Relaxed), "stopped");
        packet.unref();
        if unsafe { ff::av_read_frame(ic.0, packet.0) } < 0 {
            break;
        }
        if packet.stream_index() as usize != video {
            continue;
        }
        let ts = if packet.pts() != ff::AV_NOPTS_VALUE { packet.pts() } else { packet.dts() };
        if ts == ff::AV_NOPTS_VALUE {
            continue;
        }
        let t = av::ts_to_secs(ts, tb) - start;
        let (flags, data) = unsafe {
            let p = &*packet.0;
            let data =
                if p.data.is_null() { &[][..] } else { std::slice::from_raw_parts(p.data, p.size.max(0) as usize) };
            (p.flags, data)
        };
        if flags & ff::AV_PKT_FLAG_CORRUPT as c_int != 0 || data.is_empty() {
            marks.damaged.push(t);
        }
        let open = if parsed {
            picture_kind(data, len_size, hevc) == Picture::Open
        } else {
            flags & ff::AV_PKT_FLAG_KEY as c_int != 0 && !cut.iter().any(|&k| (k - t).abs() < 1e-3)
        };
        if open {
            marks.open.push(t);
        }
    }
    marks.open.sort_by(f64::total_cmp);
    marks.damaged.sort_by(f64::total_cmp);
    if let Some(dir) = file.parent()
        && std::fs::create_dir_all(dir).is_ok()
        && let Ok(json) = serde_json::to_vec(&marks)
    {
        let _ = std::fs::write(&file, json);
    }
    Ok(marks)
}

/// The first video packet's pts − dts (its reorder delay), in its time base.
fn first_reorder_delay(ic: &av::FormatCtx, stream: usize) -> Option<i64> {
    let mut packet = Packet::new();
    for _ in 0..256 {
        packet.unref();
        if unsafe { ff::av_read_frame(ic.0, packet.0) } < 0 {
            return None;
        }
        if packet.stream_index() == stream as i32 {
            let (pts, dts) = (packet.pts(), packet.dts());
            return (pts != ff::AV_NOPTS_VALUE && dts != ff::AV_NOPTS_VALUE).then_some(pts - dts);
        }
    }
    None
}

/// The muxer a copy of `path` goes through: the one of its own extension.
fn muxer_for(path: &Path) -> Option<*const ff::AVOutputFormat> {
    let name = av::cstr(&path.file_name()?.to_string_lossy());
    let f = unsafe { ff::av_guess_format(ptr::null(), name.as_ptr(), ptr::null()) };
    (!f.is_null()).then_some(f)
}

/// Whether `path` carries a camera's XML (Sony's NonRealTimeMeta), which a
/// copy takes along.
pub fn has_camera_xml(path: &Path) -> bool {
    super::camera_metadata::sony_xml(path).is_some()
}

/// What happens to a stream in a copy.
#[derive(Clone, Debug, PartialEq)]
pub enum Fate {
    Copied,
    /// Text subtitles the container doesn't take as they are, rewritten
    /// in one it does (FFmpeg's codec name).
    Converted(&'static str),
    LeftOut,
}

/// A stream of a copy, as the dialog lists it.
#[derive(Clone, Debug)]
pub struct Planned {
    pub label: String,
    pub fate: Fate,
}

/// Text subtitle codecs a container may take, best first.
const TEXT_CODECS: [(&str, ff::AVCodecID); 4] = [
    ("subrip", ff::AVCodecID::AV_CODEC_ID_SUBRIP),
    ("ass", ff::AVCodecID::AV_CODEC_ID_ASS),
    ("webvtt", ff::AVCodecID::AV_CODEC_ID_WEBVTT),
    ("mov_text", ff::AVCodecID::AV_CODEC_ID_MOV_TEXT),
];

fn takes(format: *const ff::AVOutputFormat, id: ff::AVCodecID) -> bool {
    unsafe { ff::avformat_query_codec(format, id, ff::FF_COMPLIANCE_NORMAL as c_int) == 1 }
}

fn is_matroska(format: *const ff::AVOutputFormat) -> bool {
    unsafe { std::ffi::CStr::from_ptr((*format).name) }.to_string_lossy().contains("matroska")
}

fn is_mov(format: *const ff::AVOutputFormat) -> bool {
    let name = unsafe { std::ffi::CStr::from_ptr((*format).name) }.to_string_lossy().into_owned();
    name == "mp4" || name == "mov"
}

/// The text codec `format` takes that this FFmpeg can write.
fn text_target(format: *const ff::AVOutputFormat) -> Option<(&'static str, ff::AVCodecID)> {
    TEXT_CODECS.into_iter().find(|&(name, id)| {
        let n = av::cstr(name);
        takes(format, id) && !unsafe { ff::avcodec_find_encoder_by_name(n.as_ptr()) }.is_null()
    })
}

/// What becomes of a stream with `par` in `format`.
fn fate(format: *const ff::AVOutputFormat, par: &ff::AVCodecParameters, disposition: c_int) -> Fate {
    use ff::AVMediaType::*;
    let id = par.codec_id;
    match par.codec_type {
        AVMEDIA_TYPE_VIDEO if disposition & ff::AV_DISPOSITION_ATTACHED_PIC as c_int != 0 => Fate::LeftOut,
        AVMEDIA_TYPE_VIDEO | AVMEDIA_TYPE_AUDIO if takes(format, id) => Fate::Copied,
        AVMEDIA_TYPE_SUBTITLE if takes(format, id) => Fate::Copied,
        AVMEDIA_TYPE_SUBTITLE => {
            let text = unsafe {
                let d = ff::avcodec_descriptor_get(id);
                !d.is_null() && (*d).props & ff::AV_CODEC_PROP_TEXT_SUB as c_int != 0
            };
            match text_target(format) {
                Some((name, _)) if text => Fate::Converted(name),
                _ => Fate::LeftOut,
            }
        }
        // Fonts and the like: Matroska keeps them.
        AVMEDIA_TYPE_ATTACHMENT if is_matroska(format) => Fate::Copied,
        _ => Fate::LeftOut,
    }
}

fn describe(par: &ff::AVCodecParameters, metadata: *const ff::AVDictionary) -> String {
    use ff::AVMediaType::*;
    let kind = match par.codec_type {
        AVMEDIA_TYPE_VIDEO => "Video",
        AVMEDIA_TYPE_AUDIO => "Sound",
        AVMEDIA_TYPE_SUBTITLE => "Subtitles",
        AVMEDIA_TYPE_ATTACHMENT => "Attachment",
        _ => "Data",
    };
    let codec = unsafe {
        let d = ff::avcodec_descriptor_get(par.codec_id);
        if d.is_null() {
            let tag = par.codec_tag.to_le_bytes();
            String::from_utf8_lossy(&tag).trim_matches('\0').to_owned()
        } else {
            std::ffi::CStr::from_ptr((*d).name).to_string_lossy().into_owned()
        }
    };
    let dict = unsafe { av::dict_all(metadata) };
    let lang =
        dict.iter().find(|(k, _)| k == "language").map(|(_, v)| format!(" · {}", super::types::language_name(v)));
    let lang = lang.filter(|l| !l.ends_with("Undetermined")).unwrap_or_default();
    format!("{kind} · {codec}{lang}")
}

/// What a copy of `src` into a file ending in `ext` holds, the subtitle
/// files `subtitles` added; an error when its video can't go there.
pub fn plan(src: &Path, ext: &str, subtitles: &[PathBuf]) -> Result<Vec<Planned>, String> {
    let format = muxer_for(Path::new(&format!("x.{ext}"))).ok_or("NAVP can't write this kind of file")?;
    let ic = super::demux::open_packet_input(src).map_err(|e| format!("{e:#}"))?;
    let video = video_stream(&ic).ok_or("it has no video")?;
    let mut list = Vec::new();
    for i in 0..ic.nb_streams() {
        let st = unsafe { &*ic.stream(i) };
        let par = unsafe { &*st.codecpar };
        let fate = fate(format, par, st.disposition);
        if i == video && fate != Fate::Copied {
            return Err(format!("its video can't go into a .{ext} file"));
        }
        list.push(Planned { label: describe(par, st.metadata), fate });
    }
    for path in subtitles {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let fate = match super::demux::open_packet_input(path) {
            Ok(sic) if sic.nb_streams() > 0 => {
                let st = unsafe { &*sic.stream(0) };
                fate(format, unsafe { &*st.codecpar }, 0)
            }
            _ => Fate::LeftOut,
        };
        list.push(Planned { label: format!("Subtitles · {name}"), fate });
    }
    Ok(list)
}

/// A subtitle file's language from its name (`Film.hr.srt`, `Film.eng.forced.srt`).
pub fn language_from_name(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_string_lossy().to_ascii_lowercase();
    let parts: Vec<&str> = stem.split(['.', '_', '-', ' ']).skip(1).collect();
    parts
        .into_iter()
        .rev()
        .find(|part| part.len() <= 3 && super::types::language_name(part) != *part)
        .and_then(language_639_2)
}

/// A language as ISO 639-2/B, which MP4 and Matroska store.
fn language_639_2(code: &str) -> Option<String> {
    let code = code.trim().to_ascii_lowercase();
    if code.len() == 3 {
        return Some(code);
    }
    let three = match code.as_str() {
        "en" => "eng",
        "fr" => "fre",
        "de" => "ger",
        "es" => "spa",
        "it" => "ita",
        "pt" => "por",
        "ru" => "rus",
        "ja" => "jpn",
        "zh" => "chi",
        "ko" => "kor",
        "nl" => "dut",
        "sv" => "swe",
        "no" => "nor",
        "da" => "dan",
        "fi" => "fin",
        "pl" => "pol",
        "cs" => "cze",
        "hu" => "hun",
        "tr" => "tur",
        "el" => "gre",
        "he" => "heb",
        "ar" => "ara",
        "hi" => "hin",
        "th" => "tha",
        "uk" => "ukr",
        "ro" => "rum",
        "bg" => "bul",
        "hr" => "hrv",
        "sr" => "srp",
        "vi" => "vie",
        "id" => "ind",
        "sl" => "slv",
        "bs" => "bos",
        "mk" => "mac",
        "sk" => "slo",
        _ => return None,
    };
    Some(three.to_owned())
}

/// How a copy's times of day move: where its stretch starts and ends in
/// the source, and whether the source's `creation_time` is its end
/// (surveillance cameras) rather than its start.
#[derive(Clone, Copy)]
struct Moved {
    from: f64,
    to: f64,
    length: f64,
    stamp_is_end: bool,
}

impl Moved {
    /// By how much a `creation_time` moves.
    fn shift(self) -> f64 {
        if self.stamp_is_end { -(self.length - self.to).max(0.0) } else { self.from }
    }
}

/// Copies `src` from `in_t` (a keyframe: see [`Keyframes::snap`]) to `out_t`
/// (player times) into `out`, whose extension decides the container. Every
/// stream it takes goes along (data streams, such as Sony's real-time
/// metadata, don't); text subtitles it doesn't take are rewritten in one
/// it does; `subtitles` (SRT, ASS, WebVTT files) are added, their language
/// from their names. Chapters, tags and the camera's XML go along, made
/// true of the stretch. The video ends at the first picture at or after
/// `out_t` before which every earlier picture is complete (exact without
/// B-frames). Returns the stretch copied (player times).
pub fn remux(
    src: &Path,
    out: &Path,
    in_t: f64,
    out_t: f64,
    subtitles: &[PathBuf],
    stop: &AtomicBool,
    progress: &dyn Fn(f64),
) -> anyhow::Result<(f64, f64)> {
    let result = copy(src, out, in_t, out_t, subtitles, stop, progress);
    if result.is_err() {
        let _ = std::fs::remove_file(out);
    }
    result
}

struct Output(*mut ff::AVFormatContext, bool);

impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            if self.1 {
                ff::avio_closep(&mut (*self.0).pb);
            }
            ff::avformat_free_context(self.0);
        }
    }
}

/// Text subtitles decoded and written again in another text codec.
struct TextConvert {
    dec: *mut ff::AVCodecContext,
    enc: *mut ff::AVCodecContext,
}

impl Drop for TextConvert {
    fn drop(&mut self) {
        unsafe {
            ff::avcodec_free_context(&mut self.dec);
            ff::avcodec_free_context(&mut self.enc);
        }
    }
}

impl TextConvert {
    fn new(par: *const ff::AVCodecParameters, tb: ff::AVRational, target: &str) -> anyhow::Result<Self> {
        unsafe {
            let decoder = ff::avcodec_find_decoder((*par).codec_id);
            anyhow::ensure!(!decoder.is_null(), "no subtitle decoder");
            let name = av::cstr(target);
            let encoder = ff::avcodec_find_encoder_by_name(name.as_ptr());
            anyhow::ensure!(!encoder.is_null(), "no {target} encoder");
            let this =
                TextConvert { dec: ff::avcodec_alloc_context3(decoder), enc: ff::avcodec_alloc_context3(encoder) };
            av::check(ff::avcodec_parameters_to_context(this.dec, par), "subtitle decoder")?;
            (*this.dec).pkt_timebase = tb;
            av::check(ff::avcodec_open2(this.dec, decoder, ptr::null_mut()), "subtitle decoder")?;
            // The encoder takes the decoder's styles (its ASS header).
            let header = (*this.dec).subtitle_header;
            let size = (*this.dec).subtitle_header_size;
            if !header.is_null() && size > 0 {
                let copy = ff::av_mallocz(size as usize + 1) as *mut u8;
                ptr::copy_nonoverlapping(header, copy, size as usize);
                (*this.enc).subtitle_header = copy;
                (*this.enc).subtitle_header_size = size;
            }
            (*this.enc).time_base = tb;
            av::check(ff::avcodec_open2(this.enc, encoder, ptr::null_mut()), "subtitle encoder")?;
            Ok(this)
        }
    }

    /// `p` in the target codec (times kept); `None` for nothing to show.
    fn convert(&mut self, p: &Packet) -> Option<Packet> {
        unsafe {
            let mut sub: ff::AVSubtitle = std::mem::zeroed();
            let mut got = 0;
            let r = ff::avcodec_decode_subtitle2(self.dec, &mut sub, &mut got, p.0);
            if r < 0 || got == 0 {
                return None;
            }
            let mut buf = vec![0u8; 1 << 16];
            let n = ff::avcodec_encode_subtitle(self.enc, buf.as_mut_ptr(), buf.len() as c_int, &sub);
            ff::avsubtitle_free(&mut sub);
            if n <= 0 {
                return None;
            }
            let out = Packet::new();
            if ff::av_new_packet(out.0, n) < 0 {
                return None;
            }
            ptr::copy_nonoverlapping(buf.as_ptr(), (*out.0).data, n as usize);
            (*out.0).pts = (*p.0).pts;
            (*out.0).dts = (*p.0).dts;
            (*out.0).duration = (*p.0).duration;
            (*out.0).flags = ff::AV_PKT_FLAG_KEY as c_int;
            Some(out)
        }
    }
}

/// A subtitle file added to a copy: its cues in order (seconds) and how
/// they are written.
struct Added {
    ic: av::FormatCtx,
    cues: std::collections::VecDeque<(Packet, f64)>,
    stream: usize,
    convert: Option<TextConvert>,
}

/// Adds the output stream for `par` (copied or converted): its index and
/// converter.
unsafe fn add_stream(
    out: *mut ff::AVFormatContext,
    format: *const ff::AVOutputFormat,
    st: &ff::AVStream,
    fate: &Fate,
    same_kind: bool,
) -> anyhow::Result<(usize, Option<TextConvert>)> {
    unsafe {
        let par = &*st.codecpar;
        let os = ff::avformat_new_stream(out, ptr::null());
        anyhow::ensure!(!os.is_null(), "stream");
        let mut convert = None;
        if let Fate::Converted(target) = fate {
            let c = TextConvert::new(st.codecpar, st.time_base, target)?;
            av::check(ff::avcodec_parameters_from_context((*os).codecpar, c.enc), "subtitle parameters")?;
            convert = Some(c);
        } else {
            av::check(ff::avcodec_parameters_copy((*os).codecpar, st.codecpar), "stream parameters")?;
            // The tag goes along only where the muxer knows it for this codec
            // (as FFmpeg's own tool decides: MP4 has no `twos` for PCM).
            let tag = par.codec_tag;
            let table = (*format).codec_tag;
            if !same_kind
                || (!table.is_null()
                    && ff::av_codec_get_id(table, tag) != par.codec_id
                    && ff::av_codec_get_tag(table, par.codec_id) != 0)
            {
                (*(*os).codecpar).codec_tag = 0;
            }
        }
        // Channels without a layout get the usual one for their count, as
        // FFmpeg's tool does (MP4 refuses PCM without one).
        let layout = &mut (*(*os).codecpar).ch_layout;
        if par.codec_type == ff::AVMediaType::AVMEDIA_TYPE_AUDIO
            && layout.order == ff::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC
            && layout.nb_channels > 0
        {
            let n = layout.nb_channels;
            ff::av_channel_layout_uninit(layout);
            ff::av_channel_layout_default(layout, n);
        }
        (*os).time_base = st.time_base;
        (*os).disposition = st.disposition;
        (*os).avg_frame_rate = st.avg_frame_rate;
        (*os).sample_aspect_ratio = st.sample_aspect_ratio;
        av::check(ff::av_dict_copy(&mut (*os).metadata, st.metadata, 0), "metadata")?;
        Ok(((*os).index as usize, convert))
    }
}

/// `creation_time` in `dict` moved by `secs`.
unsafe fn move_creation_time(dict: *mut *mut ff::AVDictionary, secs: f64) {
    let key = av::cstr("creation_time");
    unsafe {
        let e = ff::av_dict_get(*dict, key.as_ptr(), ptr::null(), 0);
        if e.is_null() {
            return;
        }
        let value = std::ffi::CStr::from_ptr((*e).value).to_string_lossy().into_owned();
        if let Some(moved) = super::clip_metadata::shift_iso(&value, secs) {
            let v = av::cstr(&moved);
            ff::av_dict_set(dict, key.as_ptr(), v.as_ptr(), 0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn copy(
    src: &Path,
    out_path: &Path,
    in_t: f64,
    out_t: f64,
    subtitles: &[PathBuf],
    stop: &AtomicBool,
    progress: &dyn Fn(f64),
) -> anyhow::Result<(f64, f64)> {
    anyhow::ensure!(out_t > in_t, "nothing to copy");
    let ic = super::demux::open_packet_input(src)?;
    let video = video_stream(&ic).ok_or_else(|| anyhow::anyhow!("no video"))?;
    let start = start_of(&ic);
    let length = {
        let d = ic.get().duration;
        if d > 0 { d as f64 / f64::from(ff::AV_TIME_BASE) } else { 0.0 }
    };
    let format = muxer_for(out_path).ok_or_else(|| anyhow::anyhow!("no muxer for {}", out_path.display()))?;
    let cpath = av::cstr(&out_path.to_string_lossy());
    let mut octx = ptr::null_mut();
    av::check(unsafe { ff::avformat_alloc_output_context2(&mut octx, format, ptr::null(), cpath.as_ptr()) }, "output")?;
    let mut out = Output(octx, false);
    // Where the stretch is, for the times of day (the end as it will be).
    let end_guess = end_at(src, out_t).unwrap_or(out_t);
    let moved =
        Moved { from: in_t, to: end_guess, length, stamp_is_end: super::audio_alignment::is_low_stream(src).is_some() };
    // Input stream → output stream, and converters.
    let mut map: Vec<Option<usize>> = vec![None; ic.nb_streams()];
    let mut converts: Vec<Option<TextConvert>> = (0..ic.nb_streams()).map(|_| None).collect();
    let same_kind =
        src.extension().map(|e| e.to_ascii_lowercase()) == out_path.extension().map(|e| e.to_ascii_lowercase());
    let mut added: Vec<Added> = Vec::new();
    unsafe {
        let o = out.0;
        av::check(ff::av_dict_copy(&mut (*o).metadata, ic.get().metadata, 0), "metadata")?;
        move_creation_time(&mut (*o).metadata, moved.shift());
        // MP4's brand tags describe the source's file, not tags to keep;
        // the same brand (Sony's XAVC) is asked of the muxer instead.
        let brand = av::dict_all(ic.get().metadata).into_iter().find(|(k, _)| k == "major_brand").map(|(_, v)| v);
        for key in ["major_brand", "minor_version", "compatible_brands", "encoder"] {
            let k = av::cstr(key);
            ff::av_dict_set(&mut (*o).metadata, k.as_ptr(), ptr::null(), 0);
        }
        if is_mov(format)
            && let Some(brand) = brand.filter(|b| b.len() == 4 && same_kind)
        {
            let (k, v) = (av::cstr("brand"), av::cstr(&brand));
            ff::av_opt_set((*o).priv_data, k.as_ptr(), v.as_ptr(), 0);
        }
        for (i, slot) in map.iter_mut().enumerate() {
            let st = &*ic.stream(i);
            let fate = fate(format, &*st.codecpar, st.disposition);
            if fate == Fate::LeftOut {
                continue;
            }
            let (index, convert) = add_stream(o, format, st, &fate, same_kind)?;
            let os = *(*o).streams.add(index);
            move_creation_time(&mut (*os).metadata, moved.shift());
            *slot = Some(index);
            converts[i] = convert;
        }
        anyhow::ensure!(map[video].is_some(), "the video can't be copied into this kind of file");
        // Subtitle files added.
        for path in subtitles {
            let sic = match super::demux::open_packet_input(path) {
                Ok(sic) if sic.nb_streams() > 0 => sic,
                _ => anyhow::bail!("can't read {}", path.display()),
            };
            let st = &*sic.stream(0);
            let fate = fate(format, &*st.codecpar, 0);
            anyhow::ensure!(fate != Fate::LeftOut, "{} can't go into this kind of file", path.display());
            let (index, convert) = add_stream(o, format, st, &fate, false)?;
            let os = *(*o).streams.add(index);
            if let Some(lang) = language_from_name(path) {
                let (k, v) = (av::cstr("language"), av::cstr(&lang));
                ff::av_dict_set(&mut (*os).metadata, k.as_ptr(), v.as_ptr(), 0);
            }
            (*os).disposition = 0;
            let tb = st.time_base;
            let mut cues = std::collections::VecDeque::new();
            let mut p = Packet::new();
            while ff::av_read_frame(sic.0, p.0) >= 0 {
                let ts = if p.pts() != ff::AV_NOPTS_VALUE { p.pts() } else { p.dts() };
                if ts != ff::AV_NOPTS_VALUE {
                    cues.push_back((p.take(), av::ts_to_secs(ts, tb)));
                }
                p.unref();
            }
            added.push(Added { ic: sic, cues, stream: index, convert });
        }
        // Chapters within the stretch, moved to its start.
        let chapters = std::slice::from_raw_parts(ic.get().chapters, ic.get().nb_chapters as usize);
        let mut kept: Vec<*mut ff::AVChapter> = Vec::new();
        for &ch in chapters {
            let tb = (*ch).time_base;
            let (a, b) = (av::ts_to_secs((*ch).start, tb) - start, av::ts_to_secs((*ch).end, tb) - start);
            if b <= in_t || a >= end_guess {
                continue;
            }
            let c = ff::av_mallocz(std::mem::size_of::<ff::AVChapter>()) as *mut ff::AVChapter;
            if c.is_null() {
                continue;
            }
            (*c).id = (*ch).id;
            (*c).time_base = ff::AVRational { num: 1, den: 1000 };
            (*c).start = ((a.max(in_t) - in_t) * 1000.0).round() as i64;
            (*c).end = ((b.min(end_guess) - in_t) * 1000.0).round() as i64;
            ff::av_dict_copy(&mut (*c).metadata, (*ch).metadata, 0);
            kept.push(c);
        }
        if !kept.is_empty() {
            let array =
                ff::av_malloc_array(kept.len(), std::mem::size_of::<*mut ff::AVChapter>()) as *mut *mut ff::AVChapter;
            if !array.is_null() {
                ptr::copy_nonoverlapping(kept.as_ptr(), array, kept.len());
                (*o).chapters = array;
                (*o).nb_chapters = kept.len() as u32;
            }
        }
        if (*format).flags & ff::AVFMT_NOFILE as c_int == 0 {
            av::check(ff::avio_open(&mut (*o).pb, cpath.as_ptr(), ff::AVIO_FLAG_WRITE as c_int), "open output")?;
            out.1 = true;
        }
        av::check(ff::avformat_write_header(o, ptr::null_mut()), "write header")?;
    }
    let vtb = unsafe { (*ic.stream(video)).time_base };
    let to_ticks = |t: f64, tb: ff::AVRational| ((t + start) * f64::from(tb.den) / f64::from(tb.num)).round() as i64;
    let secs = |p: &Packet, stream: usize| -> Option<f64> {
        let tb = unsafe { (*ic.stream(stream)).time_base };
        let ts = if p.pts() != ff::AV_NOPTS_VALUE { p.pts() } else { p.dts() };
        (ts != ff::AV_NOPTS_VALUE).then(|| av::ts_to_secs(ts, tb) - start)
    };
    // Back to the keyframe at In. Seeks in some containers (MPEG-TS) land
    // only near: further back until the first keyframe read is not after it.
    let mut probe = Packet::new();
    for back in [0.0, 1.0, 3.0, 10.0, 30.0] {
        let to = to_ticks((in_t - back).max(0.0) + 1e-4, vtb);
        av::check(unsafe { ff::av_seek_frame(ic.0, video as c_int, to, ff::AVSEEK_FLAG_BACKWARD as c_int) }, "seek")?;
        let mut landed = None;
        for _ in 0..100_000 {
            probe.unref();
            if unsafe { ff::av_read_frame(ic.0, probe.0) } < 0 {
                break;
            }
            if probe.stream_index() as usize == video && unsafe { (*probe.0).flags } & ff::AV_PKT_FLAG_KEY as c_int != 0
            {
                landed = secs(&probe, video);
                if landed.is_some() {
                    break;
                }
            }
        }
        if landed.is_some_and(|t| t <= in_t + 1e-3) || back >= 30.0 || in_t - back <= 0.0 {
            av::check(
                unsafe { ff::av_seek_frame(ic.0, video as c_int, to, ff::AVSEEK_FLAG_BACKWARD as c_int) },
                "seek",
            )?;
            break;
        }
    }
    drop(probe);
    let frame = unsafe {
        let fps = (*ic.stream(video)).avg_frame_rate;
        if fps.num > 0 { f64::from(fps.den) / f64::from(fps.num) } else { 0.04 }
    };
    // The first keyframe at or after the seek: the copy's start.
    let mut first: Option<f64> = None;
    let mut written_max = f64::NEG_INFINITY;
    // Other streams' packets read before the first keyframe (interleaved
    // a little ahead): written once the start is known, if after it.
    let mut early: Vec<(Packet, f64)> = Vec::new();
    // The video has ended: the other streams up to Out still come.
    let mut video_done = false;
    // Video packets read ahead (decoding order, picture time), to see
    // whether a picture before Out is still to come.
    let mut ahead: std::collections::VecDeque<(Packet, f64)> = Default::default();
    // More than any reorder depth.
    const AHEAD: usize = 32;
    let mut packet = Packet::new();
    let mut last_progress = -1.0;
    // Writes `p` of input stream `stream` (`tb` its time base) into output
    // stream `os`, `origin` becoming 0; a cue begun before it starts there.
    let put = |p: &mut Packet, tb: ff::AVRational, os: usize, origin: f64| -> anyhow::Result<()> {
        unsafe {
            let ost = *(*out.0).streams.add(os);
            let shift = ((origin + start) * f64::from(tb.den) / f64::from(tb.num)).round() as i64;
            let q = p.0;
            if (*q).pts != ff::AV_NOPTS_VALUE {
                (*q).pts -= shift;
            }
            if (*q).dts != ff::AV_NOPTS_VALUE {
                (*q).dts -= shift;
            }
            if (*ost).codecpar.as_ref().is_some_and(|c| c.codec_type == ff::AVMediaType::AVMEDIA_TYPE_SUBTITLE)
                && (*q).pts != ff::AV_NOPTS_VALUE
                && (*q).pts < 0
            {
                (*q).duration = ((*q).duration + (*q).pts).max(1);
                (*q).pts = 0;
                (*q).dts = 0;
            }
            ff::av_packet_rescale_ts(q, tb, (*ost).time_base);
            (*q).stream_index = os as c_int;
            (*q).pos = -1;
            av::check(ff::av_interleaved_write_frame(out.0, q), "write")?;
        }
        Ok(())
    };
    let mut write = |p: &mut Packet, stream: usize, origin: f64, ic: &av::FormatCtx| -> anyhow::Result<()> {
        let tb = unsafe { (*ic.stream(stream)).time_base };
        let os = map[stream].expect("mapped");
        match converts[stream].as_mut() {
            Some(c) => match c.convert(p) {
                Some(mut q) => put(&mut q, tb, os, origin),
                None => Ok(()),
            },
            None => put(p, tb, os, origin),
        }
    };
    // Added subtitles' cues up to `until` (player seconds; their files
    // count from 0, as the player shows them).
    let mut flush_added = |until: f64, origin: f64, end: f64| -> anyhow::Result<()> {
        for a in added.iter_mut() {
            let tb = unsafe { (*a.ic.stream(0)).time_base };
            while a.cues.front().is_some_and(|(_, t)| *t <= until) {
                let (mut p, t) = a.cues.pop_front().expect("cue");
                let dur = av::ts_to_secs(unsafe { (*p.0).duration }, tb);
                if t + dur <= origin || t >= end {
                    continue;
                }
                // Their times are the player's; the packets' are the file's (from 0).
                let shift = (start * f64::from(tb.den) / f64::from(tb.num)).round() as i64;
                unsafe {
                    if (*p.0).pts != ff::AV_NOPTS_VALUE {
                        (*p.0).pts += shift;
                    }
                    if (*p.0).dts != ff::AV_NOPTS_VALUE {
                        (*p.0).dts += shift;
                    }
                }
                match a.convert.as_mut() {
                    Some(c) => {
                        if let Some(mut q) = c.convert(&p) {
                            put(&mut q, tb, a.stream, origin)?;
                        }
                    }
                    None => put(&mut p, tb, a.stream, origin)?,
                }
            }
        }
        Ok(())
    };
    loop {
        anyhow::ensure!(!stop.load(Ordering::Relaxed), "export cancelled");
        packet.unref();
        if unsafe { ff::av_read_frame(ic.0, packet.0) } < 0 {
            break;
        }
        let stream = packet.stream_index() as usize;
        if map.get(stream).copied().flatten().is_none() {
            continue;
        }
        let Some(t) = secs(&packet, stream) else { continue };
        let is_video = stream == video;
        let key = unsafe { (*packet.0).flags } & ff::AV_PKT_FLAG_KEY as c_int != 0;
        if first.is_none() {
            if !is_video {
                if early.len() < 4096 && t >= in_t - 1.0 {
                    early.push((packet.take(), t));
                }
                continue;
            }
            // Nothing before the keyframe at In.
            if !key || t < in_t - 1e-3 {
                continue;
            }
            first = Some(t);
            for (mut p, pt) in std::mem::take(&mut early) {
                if pt >= t - 1e-6 && pt < out_t - 1e-6 {
                    let s = p.stream_index() as usize;
                    write(&mut p, s, t, &ic)?;
                }
            }
        }
        let origin = first.expect("start");
        flush_added(t.min(end_guess), origin, end_guess)?;
        if !is_video {
            if t >= origin - 1e-6 && t < out_t - 1e-6 {
                write(&mut packet, stream, origin, &ic)?;
            }
            if video_done && t >= out_t + 1.0 {
                break;
            }
            continue;
        }
        if video_done {
            continue;
        }
        // Leading pictures of an open GOP show before the start: left out.
        if t < origin - 1e-6 {
            continue;
        }
        ahead.push_back((packet.take(), t));
        if ahead.len() > AHEAD {
            video_done = video_until(&mut ahead, out_t, AHEAD, &mut |p, t| {
                written_max = written_max.max(t);
                write(p, video, origin, &ic)
            })?;
            let done = ((t - origin) / (out_t - origin).max(1e-3)).clamp(0.0, 1.0);
            if done - last_progress >= 0.005 {
                last_progress = done;
                progress(done);
            }
        }
    }
    if !video_done && let Some(origin) = first {
        video_until(&mut ahead, out_t, 0, &mut |p, t| {
            written_max = written_max.max(t);
            write(p, video, origin, &ic)
        })?;
    }
    let origin = first.ok_or_else(|| anyhow::anyhow!("no keyframe in the stretch"))?;
    let end = written_max + frame;
    flush_added(f64::INFINITY, origin, end)?;
    av::check(unsafe { ff::av_write_trailer(out.0) }, "write trailer")?;
    drop(out);
    // The camera's XML, made true of the stretch.
    if let Some((xml, embedded)) = super::camera_metadata::sony_xml(src) {
        let fps = 1.0 / frame;
        let first_picture = (origin * fps).round() as i64;
        let pictures = ((end - origin) * fps).round() as i64;
        let shift = Moved { from: origin, to: end, ..moved }.shift();
        if let Some(cut) = super::clip_metadata::cut_sony_xml(&xml, first_picture, pictures, shift) {
            let result = if embedded && is_mov(format) {
                super::clip_metadata::append_sony_box(out_path, &cut)
            } else {
                std::fs::write(super::clip_metadata::sidecar_path(out_path), cut)
            };
            if let Err(e) = result {
                log::warn!("lossless copy: camera metadata not written: {e}");
            }
        }
    }
    progress(1.0);
    Ok((origin, end))
}

/// Where a copy cut at `out_t` really ends (see [`remux`]): the end of the
/// last picture it holds. Reads the packets around Out.
pub fn end_at(path: &Path, out_t: f64) -> anyhow::Result<f64> {
    let ic = super::demux::open_packet_input(path)?;
    let video = video_stream(&ic).ok_or_else(|| anyhow::anyhow!("no video"))?;
    let start = start_of(&ic);
    let (tb, frame) = unsafe {
        let st = &*ic.stream(video);
        let fps = st.avg_frame_rate;
        (st.time_base, if fps.num > 0 { f64::from(fps.den) / f64::from(fps.num) } else { 0.04 })
    };
    let to = (((out_t - 2.0).max(0.0) + start) * f64::from(tb.den) / f64::from(tb.num)).round() as i64;
    av::check(unsafe { ff::av_seek_frame(ic.0, video as c_int, to, ff::AVSEEK_FLAG_BACKWARD as c_int) }, "seek")?;
    let mut times = Vec::new();
    let mut packet = Packet::new();
    while times.len() < 2000 {
        packet.unref();
        if unsafe { ff::av_read_frame(ic.0, packet.0) } < 0 {
            break;
        }
        if packet.stream_index() as usize != video {
            continue;
        }
        let ts = if packet.pts() != ff::AV_NOPTS_VALUE { packet.pts() } else { packet.dts() };
        if ts == ff::AV_NOPTS_VALUE {
            continue;
        }
        let t = av::ts_to_secs(ts, tb) - start;
        times.push(t);
        if t > out_t + 2.0 && times.len() > AHEAD_MIN {
            break;
        }
    }
    // The first place in decoding order after which every picture shows at
    // Out or later; the pictures before it end the copy.
    let cut = (0..=times.len()).find(|&i| times[i..].iter().all(|&t| t >= out_t - 1e-6)).unwrap_or(times.len());
    let last = times[..cut].iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Ok(if last.is_finite() { last + frame } else { out_t })
}

const AHEAD_MIN: usize = 32;

/// Writes video packets from the front of `ahead` (decoding order) while
/// more than `keep` are held, until the place where every picture not yet
/// written shows at Out or later: the video's end, `true`. Every earlier
/// picture is then complete (exact at Out without reordering; with it, the
/// first such place after Out).
fn video_until(
    ahead: &mut std::collections::VecDeque<(Packet, f64)>,
    out_t: f64,
    keep: usize,
    write: &mut dyn FnMut(&mut Packet, f64) -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    while ahead.len() > keep {
        if ahead.iter().all(|(_, t)| *t >= out_t - 1e-6) {
            ahead.clear();
            return Ok(true);
        }
        let (mut p, t) = ahead.pop_front().expect("held");
        write(&mut p, t)?;
    }
    Ok(false)
}

/// A copy's file name beside nothing yet: `<stem> - <in>–<out>.<ext>`.
pub fn suggested_name(src: &Path, in_t: f64, out_t: f64) -> PathBuf {
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = src.extension().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let t = |s: f64| {
        let s = s.max(0.0);
        format!("{:02}.{:02}.{:02}", (s / 3600.0) as u64, (s / 60.0) as u64 % 60, s as u64 % 60)
    };
    PathBuf::from(format!("{stem} - {}-{}.{ext}", t(in_t), t(out_t)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_told_by_their_nal_headers() {
        let nal = |b: &[u8]| [&[0, 0, 0, b.len() as u8][..], b].concat();
        // H.264: IDR; non-IDR I (slice_type 7); P (5), after an AUD.
        assert_eq!(picture_kind(&nal(&[0x65, 0x88]), 4, false), Picture::Clean);
        assert_eq!(picture_kind(&[nal(&[0x09, 0x10]), nal(&[0x41, 0x88])].concat(), 4, false), Picture::Open);
        assert_eq!(picture_kind(&nal(&[0x41, 0x98]), 4, false), Picture::Other);
        // Annex B as in MPEG-TS.
        assert_eq!(picture_kind(&[0, 0, 0, 1, 0x41, 0x88], 4, false), Picture::Open);
        // HEVC: IDR_W_RADL (19), CRA (21), TRAIL_R (1).
        assert_eq!(picture_kind(&nal(&[0x26, 0x01]), 4, true), Picture::Clean);
        assert_eq!(picture_kind(&nal(&[0x2a, 0x01]), 4, true), Picture::Open);
        assert_eq!(picture_kind(&nal(&[0x02, 0x01]), 4, true), Picture::Other);
    }

    #[test]
    fn keyframes_put_in_on_the_nearest_and_leave_out() {
        let k = Keyframes { times: vec![0.0, 2.0, 4.0, 6.0] };
        assert_eq!(k.nearest(2.9), Some(2.0));
        assert_eq!(k.nearest(3.1), Some(4.0));
        assert_eq!(k.nearest(9.0), Some(6.0));
        assert_eq!(k.snap(2.9, 5.3), (2.0, 5.3));
        // In never at or past Out.
        assert_eq!(k.snap(3.9, 4.0), (2.0, 4.0));
    }

    /// NAVP_LOSSLESS_SRC, NAVP_LOSSLESS_OUT, NAVP_LOSSLESS_IN/_TO (seconds).
    #[test]
    #[ignore]
    fn a_real_lossless_cut() -> anyhow::Result<()> {
        let src = PathBuf::from(std::env::var("NAVP_LOSSLESS_SRC")?);
        let out = PathBuf::from(std::env::var("NAVP_LOSSLESS_OUT")?);
        let a: f64 = std::env::var("NAVP_LOSSLESS_IN")?.parse()?;
        let b: f64 = std::env::var("NAVP_LOSSLESS_TO")?.parse()?;
        let cache = out.with_extension("cache");
        let stop = AtomicBool::new(false);
        let t0 = std::time::Instant::now();
        let fast = keyframes(&src, &cache, &stop)?;
        eprintln!("index: {} keyframes in {:?}", fast.times.len(), t0.elapsed());
        let ic = super::super::demux::open_packet_input(&src)?;
        let stream = video_stream(&ic).unwrap();
        drop(ic);
        let scanned = super::super::packet_analysis::cache::load_or_scan_keyframes(&src, stream, &cache, || true)?
            .report
            .keyframe_times();
        eprintln!("scan: {} keyframes", scanned.len());
        for (f, s) in fast.times.iter().zip(&scanned).take(6) {
            eprintln!("  {f:.4} {s:.4}");
        }
        let t0 = std::time::Instant::now();
        let marks = frame_marks(&src, &fast.times, &cache, &stop)?;
        eprintln!(
            "marks: {} open-GOP I-frames, {} damaged, in {:?}; first open {:?}",
            marks.open.len(),
            marks.damaged.len(),
            t0.elapsed(),
            &marks.open[..marks.open.len().min(4)]
        );
        let (i, o) = fast.snap(a, b);
        eprintln!("asked {a}–{b}, snapped {i:.4}–{o:.4}");
        let t0 = std::time::Instant::now();
        let subs: Vec<PathBuf> =
            std::env::var("NAVP_LOSSLESS_SUBS").map(|s| vec![PathBuf::from(s)]).unwrap_or_default();
        let got = remux(&src, &out, i, o, &subs, &stop, &|_| {})?;
        eprintln!("copied {:.4}–{:.4} in {:?}", got.0, got.1, t0.elapsed());
        let camera =
            super::super::camera_metadata::read_for_media(&out, &super::super::camera_metadata::candidates(&out));
        eprintln!("camera: {:?}", camera.map(|c| (c.capture_gamma, c.capture_gamut, c.timecode, c.embedded)));
        Ok(())
    }
}
