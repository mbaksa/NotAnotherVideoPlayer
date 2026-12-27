//! Decoded pictures of an image sequence kept in memory, by frame number,
//! so stepping, seeking and looping through it don't decode its files again.
//!
//! One sequence at a time (the one playing), across sessions, so a loop's
//! next pass and a reopened sequence find its pictures. The limit is the
//! user's (Preferences → Video); when full, the pictures farthest from the
//! playhead give way. A thread per session fills it in the background from
//! the playhead on (`prefill`), and the video decoder takes pictures from
//! it instead of decoding them (`Decoder::cache`). The pictures are kept as
//! decoded, before filters, so a new window size, LUT or filter keeps them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ffmpeg_sys_next as ff;
use parking_lot::Mutex;

use super::SessionCtx;
use super::av::{self, Frame};

/// Megabytes to keep; 0 keeps nothing.
static LIMIT: AtomicUsize = AtomicUsize::new(256 << 20);

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

struct Cache {
    /// The sequence's file (its OTIO).
    key: PathBuf,
    /// Pictures by frame number (from 0).
    frames: BTreeMap<i64, Frame>,
    bytes: usize,
    /// Frames in the sequence, and whether it loops (for distances).
    count: i64,
    looped: bool,
}

impl Cache {
    /// How far frame `i` is from `near`: across the loop's end too.
    fn distance(&self, i: i64, near: i64) -> i64 {
        let d = (i - near).abs();
        if self.looped && self.count > 0 { d.min(self.count - d) } else { d }
    }
}

pub fn set_limit_mb(mb: u32) {
    let bytes = (mb as usize) << 20;
    LIMIT.store(bytes, Ordering::Relaxed);
    let mut cache = CACHE.lock();
    if bytes == 0 {
        *cache = None;
    } else if let Some(c) = cache.as_mut() {
        // Farthest from the middle of what is kept: no playhead here.
        while c.bytes > bytes {
            let Some((&i, _)) = c.frames.iter().next_back() else { break };
            if let Some(f) = c.frames.remove(&i) {
                c.bytes -= frame_bytes(&f);
            }
        }
    }
}

fn limit() -> usize {
    LIMIT.load(Ordering::Relaxed)
}

/// The bytes a decoded picture holds.
fn frame_bytes(f: &Frame) -> usize {
    let raw = f.raw();
    raw.buf.iter().filter(|b| !b.is_null()).map(|&b| unsafe { (*b).size }).sum()
}

/// Lets go of the pictures unless they are `key`'s (another file plays).
pub fn keep_only(key: Option<&Path>) {
    let mut cache = CACHE.lock();
    if cache.as_ref().is_some_and(|c| Some(c.key.as_path()) != key) {
        *cache = None;
    }
}

/// Frame `i` of `key`, if kept.
pub fn get(key: &Path, i: i64) -> Option<Frame> {
    let cache = CACHE.lock();
    let c = cache.as_ref().filter(|c| c.key == key)?;
    c.frames.get(&i)?.clone_ref()
}

fn contains(key: &Path, i: i64) -> bool {
    CACHE.lock().as_ref().is_some_and(|c| c.key == key && c.frames.contains_key(&i))
}

/// Keeps frame `i` of `key` (a reference to it), making room by dropping
/// the pictures farthest from `near`. False if it is itself the farthest
/// and there is no room: everything kept is nearer.
pub fn insert(key: &Path, count: i64, looped: bool, i: i64, frame: &Frame, near: i64) -> bool {
    let limit = limit();
    if limit == 0 || !frame.raw().hw_frames_ctx.is_null() || i < 0 {
        return false;
    }
    let size = frame_bytes(frame);
    if size == 0 || size > limit {
        return false;
    }
    let mut guard = CACHE.lock();
    if guard.as_ref().is_none_or(|c| c.key != key) {
        *guard = Some(Cache { key: key.to_path_buf(), frames: BTreeMap::new(), bytes: 0, count, looped });
    }
    let c = guard.as_mut().expect("just set");
    c.count = count;
    c.looped = looped;
    if c.frames.contains_key(&i) {
        return true;
    }
    while c.bytes + size > limit {
        let far = c.frames.keys().copied().max_by_key(|&k| c.distance(k, near));
        match far {
            Some(k) if c.distance(k, near) > c.distance(i, near) => {
                if let Some(f) = c.frames.remove(&k) {
                    c.bytes -= frame_bytes(&f);
                }
            }
            _ => return false,
        }
    }
    let Some(r) = frame.clone_ref() else { return false };
    c.frames.insert(i, r);
    c.bytes += size;
    true
}

/// The runs of frames kept for `key`, first and last of each.
pub fn runs(key: &Path) -> Vec<(i64, i64)> {
    let cache = CACHE.lock();
    let Some(c) = cache.as_ref().filter(|c| c.key == key) else { return Vec::new() };
    let mut out: Vec<(i64, i64)> = Vec::new();
    for &i in c.frames.keys() {
        match out.last_mut() {
            Some(run) if run.1 + 1 == i => run.1 = i,
            _ => out.push((i, i)),
        }
    }
    out
}

/// Pictures and bytes kept (for Preferences).
pub fn usage() -> (usize, usize) {
    CACHE.lock().as_ref().map_or((0, 0), |c| (c.frames.len(), c.bytes))
}

/// Fills the cache from the playhead on, for as long as the session lives:
/// the next picture not kept, forward (round the loop's end), then back.
/// Stops for a while once nothing nearer than what is kept would fit.
pub fn prefill(ctx: Arc<SessionCtx>, key: PathBuf, seq: crate::image_sequence::ImageSequence) {
    let count = seq.count as i64;
    let rate = seq.rate;
    while ctx.alive() {
        let pace = || std::thread::sleep(Duration::from_millis(250));
        if limit() == 0 || count == 0 {
            pace();
            continue;
        }
        let near = ((ctx.position() * rate + 1e-3).floor() as i64).clamp(0, count - 1);
        let mut order = (near..count).chain(0..near);
        let next = order.find(|&i| !contains(&key, i));
        let Some(i) = next else {
            pace();
            continue;
        };
        let Some(frame) = decode_picture(&seq.frame_path(seq.first + i as u64)) else {
            pace();
            continue;
        };
        if !insert(&key, count, seq.looped, i, &frame, near) {
            pace();
        }
    }
}

/// One picture file, decoded in software.
fn decode_picture(path: &Path) -> Option<Frame> {
    unsafe {
        let mut ic: *mut ff::AVFormatContext = ptr::null_mut();
        let url = av::cstr(&format!("file:{}", path.to_string_lossy()));
        if ff::avformat_open_input(&mut ic, url.as_ptr(), ptr::null(), ptr::null_mut()) < 0 {
            return None;
        }
        let input = av::FormatCtx(ic);
        if ff::avformat_find_stream_info(ic, ptr::null_mut()) < 0 || input.nb_streams() == 0 {
            return None;
        }
        let stream = input.stream(0);
        let dec = super::decoder::open_software((*stream).codecpar, (*stream).time_base).ok()?;
        let mut pkt = av::Packet::new();
        let frame = Frame::new();
        while ff::av_read_frame(ic, pkt.0) >= 0 {
            if pkt.stream_index() == 0 {
                ff::avcodec_send_packet(dec.0, pkt.0);
            }
            pkt.unref();
            if ff::avcodec_receive_frame(dec.0, frame.0) >= 0 {
                return Some(frame);
            }
        }
        ff::avcodec_send_packet(dec.0, ptr::null());
        (ff::avcodec_receive_frame(dec.0, frame.0) >= 0).then_some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_wraps_round_a_loop() {
        let c = Cache { key: PathBuf::new(), frames: BTreeMap::new(), bytes: 0, count: 75, looped: true };
        assert_eq!(c.distance(74, 0), 1);
        assert_eq!(c.distance(30, 0), 30);
        let c = Cache { looped: false, ..c };
        assert_eq!(c.distance(74, 0), 74);
    }
}
