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

/// Whether `path` can be cut without recompression: a container FFmpeg
/// writes too, with a video stream it takes as it is. The reason if not.
pub fn can_copy(path: &Path) -> Result<(), String> {
    let format = muxer_for(path).ok_or("NAVP can't write this kind of file")?;
    let ic = super::demux::open_packet_input(path).map_err(|e| format!("{e:#}"))?;
    let stream = video_stream(&ic).ok_or("it has no video")?;
    let id = unsafe { (*(*ic.stream(stream)).codecpar).codec_id };
    if unsafe { ff::avformat_query_codec(format, id, ff::FF_COMPLIANCE_NORMAL as c_int) } == 0 {
        return Err("its video can't go into a file of its own kind".into());
    }
    Ok(())
}

/// Copies `src` from `in_t` (a keyframe: see [`Keyframes::snap`]) to `out_t`
/// (player times) into `out`, a file of the same kind; every stream FFmpeg
/// can write there goes along (data streams, such as timecode, don't).
/// The video ends at the first picture at or after `out_t` before which
/// every earlier picture is complete (exact without B-frames). Returns the
/// stretch copied (player times).
pub fn remux(
    src: &Path,
    out: &Path,
    in_t: f64,
    out_t: f64,
    stop: &AtomicBool,
    progress: &dyn Fn(f64),
) -> anyhow::Result<(f64, f64)> {
    let result = copy(src, out, in_t, out_t, stop, progress);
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

fn copy(
    src: &Path,
    out_path: &Path,
    in_t: f64,
    out_t: f64,
    stop: &AtomicBool,
    progress: &dyn Fn(f64),
) -> anyhow::Result<(f64, f64)> {
    anyhow::ensure!(out_t > in_t, "nothing to copy");
    let ic = super::demux::open_packet_input(src)?;
    let video = video_stream(&ic).ok_or_else(|| anyhow::anyhow!("no video"))?;
    let start = start_of(&ic);
    let format = muxer_for(out_path).ok_or_else(|| anyhow::anyhow!("no muxer for {}", out_path.display()))?;
    let cpath = av::cstr(&out_path.to_string_lossy());
    let mut octx = ptr::null_mut();
    av::check(unsafe { ff::avformat_alloc_output_context2(&mut octx, format, ptr::null(), cpath.as_ptr()) }, "output")?;
    let mut out = Output(octx, false);
    // Input stream → output stream.
    let mut map: Vec<Option<usize>> = vec![None; ic.nb_streams()];
    let same_kind =
        src.extension().map(|e| e.to_ascii_lowercase()) == out_path.extension().map(|e| e.to_ascii_lowercase());
    unsafe {
        av::check(ff::av_dict_copy(&mut (*out.0).metadata, ic.get().metadata, 0), "metadata")?;
        for (i, slot) in map.iter_mut().enumerate() {
            let st = &*ic.stream(i);
            let par = &*st.codecpar;
            let kind = par.codec_type;
            let wanted = matches!(
                kind,
                ff::AVMediaType::AVMEDIA_TYPE_VIDEO
                    | ff::AVMediaType::AVMEDIA_TYPE_AUDIO
                    | ff::AVMediaType::AVMEDIA_TYPE_SUBTITLE
            ) && st.disposition & ff::AV_DISPOSITION_ATTACHED_PIC as c_int == 0;
            if !wanted || ff::avformat_query_codec(format, par.codec_id, ff::FF_COMPLIANCE_NORMAL as c_int) == 0 {
                continue;
            }
            let os = ff::avformat_new_stream(out.0, ptr::null());
            anyhow::ensure!(!os.is_null(), "stream");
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
            // Channels without a layout get the usual one for their count, as
            // FFmpeg's tool does (MP4 refuses PCM without one).
            let layout = &mut (*(*os).codecpar).ch_layout;
            if kind == ff::AVMediaType::AVMEDIA_TYPE_AUDIO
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
            *slot = Some((*os).index as usize);
        }
        anyhow::ensure!(map[video].is_some(), "the video can't be copied into this kind of file");
        if (*format).flags & ff::AVFMT_NOFILE as c_int == 0 {
            av::check(ff::avio_open(&mut (*out.0).pb, cpath.as_ptr(), ff::AVIO_FLAG_WRITE as c_int), "open output")?;
            out.1 = true;
        }
        av::check(ff::avformat_write_header(out.0, ptr::null_mut()), "write header")?;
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
    let write = |p: &mut Packet, stream: usize, origin: f64, ic: &av::FormatCtx| -> anyhow::Result<()> {
        unsafe {
            let ist = &*ic.stream(stream);
            let os = map[stream].expect("mapped");
            let ost = *(*out.0).streams.add(os);
            let shift = ((origin + start) * f64::from(ist.time_base.den) / f64::from(ist.time_base.num)).round() as i64;
            if (*p.0).pts != ff::AV_NOPTS_VALUE {
                (*p.0).pts -= shift;
            }
            if (*p.0).dts != ff::AV_NOPTS_VALUE {
                (*p.0).dts -= shift;
            }
            ff::av_packet_rescale_ts(p.0, ist.time_base, (*ost).time_base);
            (*p.0).stream_index = os as c_int;
            (*p.0).pos = -1;
            av::check(ff::av_interleaved_write_frame(out.0, p.0), "write")?;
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
    av::check(unsafe { ff::av_write_trailer(out.0) }, "write trailer")?;
    progress(1.0);
    Ok((origin, written_max + frame))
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
        let (i, o) = fast.snap(a, b);
        eprintln!("asked {a}–{b}, snapped {i:.4}–{o:.4}");
        let t0 = std::time::Instant::now();
        let got = remux(&src, &out, i, o, &stop, &|_| {})?;
        eprintln!("copied {:.4}–{:.4} in {:?}", got.0, got.1, t0.elapsed());
        Ok(())
    }
}
