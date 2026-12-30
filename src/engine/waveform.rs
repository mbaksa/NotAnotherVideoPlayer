//! Independent audio analysis for local, seekable media. The envelope is
//! measured before playback effects, gain, speed changes and audio delay.
use super::av::{self, Frame, Packet, ff};
use super::filters::Graph;
use super::packet_analysis::{BitrateAccumulator, BitrateReport, DEFAULT_BIN_MS, cache as bitrate_cache};
use super::{EngineConfig, MediaSource};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::SystemTime;

pub const BINS: usize = 4096;
pub const MAGIC: &[u8; 8] = b"NAVPWAV1";
pub const SYNC_MAGIC: &[u8; 8] = b"NAVPSYN1";
pub const SYNC_DIRECTORY: &str = "audio-sync-v1";
pub const SYNC_RATE: usize = 8000;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);
pub type Peaks = Vec<[i16; 2]>;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Key {
    #[serde(with = "crate::engine::key_path")]
    path: PathBuf,
    size: u64,
    modified: SystemTime,
    stream: usize,
    /// One channel of the stream alone (its other channels left out);
    /// none: all of them (written only when set, so the stream's own keys,
    /// and caches, stay as they were).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<usize>,
}
impl Key {
    fn new(path: &Path, stream: usize) -> anyhow::Result<Self> {
        let path = path.canonicalize()?;
        let meta = path.metadata()?;
        anyhow::ensure!(meta.is_file(), "not a regular file");
        Ok(Self { path, size: meta.len(), modified: meta.modified()?, stream, channel: None })
    }
    fn with_channel(mut self, channel: Option<usize>) -> Self {
        self.channel = channel;
        self
    }
    fn file(&self, directory: &Path) -> anyhow::Result<PathBuf> {
        let bytes = serde_json::to_vec(self)?;
        let hash = bytes.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100000001b3));
        Ok(directory.join("waveform-v1").join(format!("{hash:016x}.bin")))
    }
}

fn sync_file(key: &Key, directory: &Path) -> anyhow::Result<PathBuf> {
    let waveform = key.file(directory)?;
    Ok(directory.join(SYNC_DIRECTORY).join(waveform.file_name().unwrap()))
}

/// Open validated, timestamp-aligned little-endian mono PCM at SYNC_RATE.
/// The file cursor is at the first audio sample; the count is in samples.
pub fn open_sync_cached(path: &Path, stream: usize, directory: &Path) -> anyhow::Result<(fs::File, u64)> {
    open_sync_cached_channel(path, stream, None, directory)
}

/// [`open_sync_cached`] of one channel of the stream alone (`channel`), or
/// of all of them.
pub fn open_sync_cached_channel(
    path: &Path,
    stream: usize,
    channel: Option<usize>,
    directory: &Path,
) -> anyhow::Result<(fs::File, u64)> {
    let key = Key::new(path, stream)?.with_channel(channel);
    let mut r = fs::File::open(sync_file(&key, directory)?)?;
    let mut header = [0; 20];
    r.read_exact(&mut header)?;
    anyhow::ensure!(crate::legacy_migration::magic_is(&header[..8], SYNC_MAGIC), "invalid synchronization cache");
    let len = u32::from_le_bytes(header[8..12].try_into()?) as usize;
    let count = u64::from_le_bytes(header[12..].try_into()?);
    anyhow::ensure!(
        len <= 1024 * 1024
            && count > 0
            && count.checked_mul(2).and_then(|n| n.checked_add(20 + len as u64)) == Some(r.metadata()?.len()),
        "invalid synchronization cache length"
    );
    let mut metadata = vec![0; len];
    r.read_exact(&mut metadata)?;
    anyhow::ensure!(serde_json::from_slice::<Key>(&metadata)? == key, "stale synchronization cache");
    anyhow::ensure!(Key::new(path, stream)?.with_channel(channel) == key, "audio source changed");
    Ok((r, count))
}

/// Stream the samples to a temporary file so long takes do not need a PCM buffer in RAM.
struct SyncPcmWriter {
    writer: BufWriter<fs::File>,
    temp: SyncPcmTemp,
    data_start: u64,
    position: u64,
    count: u64,
    bytes: Vec<u8>,
}

impl SyncPcmWriter {
    fn new(file: &Path, key: &Key) -> anyhow::Result<Self> {
        let meta = serde_json::to_vec(key)?;
        let len = u32::try_from(meta.len())?;
        let parent = file.parent().ok_or_else(|| anyhow::anyhow!("invalid synchronization cache path"))?;
        super::thumbnails::cache::create_private_dir(parent)?;
        let temp = parent.join(format!(".tmp-{}-{}", std::process::id(), TEMP_ID.fetch_add(1, Ordering::Relaxed)));
        let writer = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(&temp)?);
        let mut pcm = Self {
            writer,
            temp: SyncPcmTemp(temp),
            data_start: 20 + u64::from(len),
            position: 0,
            count: 0,
            bytes: Vec::new(),
        };
        pcm.writer.write_all(SYNC_MAGIC)?;
        pcm.writer.write_all(&len.to_le_bytes())?;
        pcm.writer.write_all(&0u64.to_le_bytes())?;
        pcm.writer.write_all(&meta)?;
        Ok(pcm)
    }

    fn write_samples(&mut self, start: u64, samples: &[i16]) -> anyhow::Result<()> {
        if self.position != start {
            let offset = start
                .checked_mul(2)
                .and_then(|n| n.checked_add(self.data_start))
                .ok_or_else(|| anyhow::anyhow!("synchronization timestamp out of range"))?;
            // Seeking past EOF represents a timestamp gap as silence.
            self.writer.seek(SeekFrom::Start(offset))?;
        }
        self.bytes.clear();
        self.bytes.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
        self.writer.write_all(&self.bytes)?;
        self.position = start + samples.len() as u64;
        self.count = self.count.max(self.position);
        Ok(())
    }

    fn publish(mut self, file: &Path, key: &Key, stop: &AtomicBool) -> anyhow::Result<()> {
        anyhow::ensure!(self.count > 0, "no synchronization samples decoded");
        self.writer.seek(SeekFrom::Start(12))?;
        self.writer.write_all(&self.count.to_le_bytes())?;
        self.writer.flush()?;
        drop(self.writer);
        let _guard = super::thumbnails::cache::CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        cancelled(stop)?;
        anyhow::ensure!(Key::new(&key.path, key.stream)?.with_channel(key.channel) == *key, "audio source changed");
        fs::rename(&self.temp.0, file)?;
        Ok(())
    }
}

struct SyncPcmTemp(PathBuf);

impl Drop for SyncPcmTemp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn cancelled(stop: &AtomicBool) -> anyhow::Result<()> {
    anyhow::ensure!(!stop.load(Ordering::Relaxed), "waveform generation cancelled");
    Ok(())
}

#[derive(Default)]
pub struct Progress {
    pub generating: AtomicBool,
    pub percent: AtomicU32,
    /// The envelope so far, at each new percent (bins not reached yet are
    /// silent): for showing it as it is made.
    pub peaks: parking_lot::Mutex<Option<Peaks>>,
}

#[allow(clippy::too_many_arguments)]
pub fn load_or_generate(
    path: &Path,
    cfg: &EngineConfig,
    stream: usize,
    directory: &Path,
    force: bool,
    stop: &AtomicBool,
    progress: &Progress,
    checkpoint: &dyn Fn() -> bool,
) -> anyhow::Result<Peaks> {
    load_or_generate_with_sync(path, cfg, stream, directory, force, false, stop, progress, checkpoint)
}

#[allow(clippy::too_many_arguments)]
pub fn load_or_generate_with_sync(
    path: &Path,
    cfg: &EngineConfig,
    stream: usize,
    directory: &Path,
    force: bool,
    sync: bool,
    stop: &AtomicBool,
    progress: &Progress,
    checkpoint: &dyn Fn() -> bool,
) -> anyhow::Result<Peaks> {
    load_or_generate_channel(path, cfg, (stream, None), directory, force, sync, stop, progress, checkpoint)
}

/// [`load_or_generate_with_sync`] of one channel of the stream alone
/// (`(stream, Some(channel))`), or of all of it.
#[allow(clippy::too_many_arguments)]
pub fn load_or_generate_channel(
    path: &Path,
    cfg: &EngineConfig,
    (stream, channel): (usize, Option<usize>),
    directory: &Path,
    force: bool,
    sync: bool,
    stop: &AtomicBool,
    progress: &Progress,
    checkpoint: &dyn Fn() -> bool,
) -> anyhow::Result<Peaks> {
    cancelled(stop)?;
    let key = Key::new(path, stream)?.with_channel(channel);
    let file = key.file(directory)?;
    let active = || !stop.load(Ordering::Relaxed) && checkpoint();
    if !force
        && (!sync || open_sync_cached_channel(path, stream, channel, directory).is_ok())
        && let Ok(peaks) = load(&file, &key)
    {
        if let Err(err) = bitrate_cache::load_or_scan(path, stream, DEFAULT_BIN_MS, directory, false, active) {
            log::debug!("audio bitrate cache: {err:#}");
        }
        anyhow::ensure!(active(), "waveform generation cancelled");
        anyhow::ensure!(Key::new(path, stream)?.with_channel(channel) == key, "audio source changed");
        if let Ok(handle) = OpenOptions::new().write(true).open(&file) {
            let _ = handle.set_modified(SystemTime::now());
        }
        if sync && let Ok(handle) = OpenOptions::new().write(true).open(sync_file(&key, directory)?) {
            let _ = handle.set_modified(SystemTime::now());
        }
        return Ok(peaks);
    }
    progress.generating.store(true, Ordering::Relaxed);
    let bitrate_write = bitrate_cache::BitrateCacheWrite::prepare(path, stream, directory);
    let sync_path = sync.then(|| sync_file(&key, directory)).transpose()?;
    let pcm = sync_path.as_deref().map(|file| SyncPcmWriter::new(file, &key)).transpose()?;
    let (peaks, bitrate, pcm) = generate(path, cfg, (stream, channel), pcm, stop, progress, checkpoint)?;
    anyhow::ensure!(checkpoint(), "waveform generation cancelled");
    cancelled(stop)?;
    anyhow::ensure!(Key::new(path, stream)?.with_channel(channel) == key, "audio source changed during generation");
    if let Err(err) = bitrate_write.and_then(|cache| cache.publish(bitrate?, || !stop.load(Ordering::Relaxed))) {
        log::debug!("audio bitrate cache: {err:#}");
    }
    if let (Some(pcm), Some(file)) = (pcm, sync_path) {
        pcm.publish(&file, &key, stop)?;
    }
    match save(&file, &key, &peaks, stop) {
        Ok(()) if force => {
            if let Err(err) = super::thumbnails::cache::mark_regenerated(directory, &key.path, stream, true) {
                log::warn!("waveform generation marker: {err}");
            }
        }
        Ok(()) => {}
        Err(err) => log::debug!("waveform cache: {err}"),
    }
    cancelled(stop)?;
    anyhow::ensure!(Key::new(path, stream)?.with_channel(channel) == key, "audio source changed during generation");
    Ok(peaks)
}

/// Load a validated cached waveform without decoding the media.
pub fn load_cached(path: &Path, stream: usize, directory: &Path) -> anyhow::Result<Peaks> {
    load_cached_channel(path, stream, None, directory)
}

/// [`load_cached`] of one channel of the stream alone, or of all of it.
pub fn load_cached_channel(
    path: &Path,
    stream: usize,
    channel: Option<usize>,
    directory: &Path,
) -> anyhow::Result<Peaks> {
    let key = Key::new(path, stream)?.with_channel(channel);
    let peaks = load(&key.file(directory)?, &key)?;
    anyhow::ensure!(Key::new(path, stream)?.with_channel(channel) == key, "source changed during waveform cache read");
    Ok(peaks)
}

fn load(file: &Path, key: &Key) -> anyhow::Result<Peaks> {
    let mut r = fs::File::open(file)?;
    let mut magic = [0; 8];
    r.read_exact(&mut magic)?;
    anyhow::ensure!(crate::legacy_migration::magic_is(&magic, MAGIC), "invalid waveform format");
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    anyhow::ensure!(
        len <= 1024 * 1024 && r.metadata()?.len() == (12 + len + BINS * 4) as u64,
        "invalid waveform length"
    );
    let mut meta = vec![0; len];
    r.read_exact(&mut meta)?;
    anyhow::ensure!(&serde_json::from_slice::<Key>(&meta)? == key, "stale waveform");
    let mut data = vec![0; BINS * 4];
    r.read_exact(&mut data)?;
    let peaks: Peaks = data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| [i16::from_le_bytes([b[0], b[1]]), i16::from_le_bytes([b[2], b[3]])])
        .collect();
    anyhow::ensure!(peaks.iter().all(|p| p[0] <= p[1]), "invalid waveform peaks");
    Ok(peaks)
}

fn save(file: &Path, key: &Key, peaks: &Peaks, stop: &AtomicBool) -> anyhow::Result<()> {
    let _guard = super::thumbnails::cache::CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    cancelled(stop)?;
    let parent = file.parent().ok_or_else(|| anyhow::anyhow!("invalid waveform path"))?;
    super::thumbnails::cache::create_private_dir(parent)?;
    let temp = parent.join(format!(".tmp-{}-{}", std::process::id(), TEMP_ID.fetch_add(1, Ordering::Relaxed)));
    let mut w = OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let result = (|| -> anyhow::Result<()> {
        let meta = serde_json::to_vec(key)?;
        w.write_all(MAGIC)?;
        w.write_all(&u32::try_from(meta.len())?.to_le_bytes())?;
        w.write_all(&meta)?;
        // One write, not two small ones for each of the 4096 bins.
        let data: Vec<u8> = peaks.iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
        w.write_all(&data)?;
        w.flush()?;
        drop(w);
        cancelled(stop)?;
        anyhow::ensure!(
            Key::new(&key.path, key.stream)?.with_channel(key.channel) == *key,
            "audio source changed during generation"
        );
        fs::rename(&temp, file)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

struct Envelope {
    duration: f64,
    peaks: Peaks,
    filled: Vec<bool>,
}
impl Envelope {
    fn new(duration: f64) -> Self {
        Self { duration, peaks: vec![[0, 0]; BINS], filled: vec![false; BINS] }
    }
    fn add(&mut self, time: f64, rate: i32, channels: usize, data: &[f32]) {
        if !time.is_finite() || rate <= 0 || channels == 0 {
            return;
        }
        let frames = data.len() / channels;
        let scale = BINS as f64 / self.duration;
        let mut i = 0;
        while i < frames {
            let t = time + i as f64 / f64::from(rate);
            if t >= self.duration {
                break;
            }
            if t < 0.0 {
                i += 1;
                continue;
            }
            let bin = ((t * scale) as usize).min(BINS - 1);
            let next = (((bin + 1) as f64 / scale - time) * f64::from(rate)).ceil() as usize;
            let end = next.max(i + 1).min(frames);
            let mut lo = i16::MAX;
            let mut hi = i16::MIN;
            for &sample in &data[i * channels..end * channels] {
                let v = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
                lo = lo.min(v);
                hi = hi.max(v);
            }
            if self.filled[bin] {
                self.peaks[bin][0] = self.peaks[bin][0].min(lo);
                self.peaks[bin][1] = self.peaks[bin][1].max(hi);
            } else {
                self.peaks[bin] = [lo, hi];
                self.filled[bin] = true;
            }
            i = end;
        }
    }
}

type AudioFormat = (i32, i32, String);

struct AudioAnalysis {
    envelope: Envelope,
    graph: Option<(AudioFormat, Graph)>,
    sync_graph: Option<Graph>,
    /// The one channel analysed, if not all.
    channel: Option<usize>,
    pcm: Option<SyncPcmWriter>,
    filtered: Frame,
    next_pts: f64,
    start: f64,
}
impl AudioAnalysis {
    fn drain(&mut self) {
        let Some((_, graph)) = &mut self.graph else {
            return;
        };
        let tb = graph.out_time_base();
        while graph.pull(&mut self.filtered) {
            let raw = self.filtered.raw();
            let channels = raw.ch_layout.nb_channels;
            if channels > 0
                && channels <= 256
                && raw.nb_samples > 0
                && raw.sample_rate > 0
                && raw.format == ff::AVSampleFormat::AV_SAMPLE_FMT_FLT as i32
                && !raw.data[0].is_null()
            {
                let n = raw.nb_samples as usize * channels as usize;
                if n <= raw.linesize[0].max(0) as usize / std::mem::size_of::<f32>() {
                    let data = unsafe { std::slice::from_raw_parts(raw.data[0].cast::<f32>(), n) };
                    let time = av::ts_to_secs(raw.pts, tb) - self.start;
                    self.envelope.add(time, raw.sample_rate, channels as usize, data);
                }
            }
            self.filtered.unref();
        }
    }
    fn drain_sync(&mut self) -> anyhow::Result<()> {
        let (Some(graph), Some(pcm)) = (&mut self.sync_graph, &mut self.pcm) else {
            return Ok(());
        };
        let tb = graph.out_time_base();
        while graph.pull(&mut self.filtered) {
            let raw = self.filtered.raw();
            let time = av::ts_to_secs(raw.pts, tb) - self.start;
            let n = raw.nb_samples.max(0) as usize;
            if time.is_finite()
                && raw.format == ff::AVSampleFormat::AV_SAMPLE_FMT_S16 as i32
                && raw.ch_layout.nb_channels == 1
                && raw.sample_rate == SYNC_RATE as i32
                && !raw.data[0].is_null()
                && n <= raw.linesize[0].max(0) as usize / 2
            {
                let samples = unsafe { std::slice::from_raw_parts(raw.data[0].cast::<i16>(), n) };
                let start = (time * SYNC_RATE as f64).round() as i64;
                let skip = start.min(0).unsigned_abs() as usize;
                let pos = start.max(0) as usize;
                let limit = (self.envelope.duration * SYNC_RATE as f64).ceil() as usize;
                if skip < n && pos < limit {
                    let count = (n - skip).min(limit - pos);
                    pcm.write_samples(pos as u64, &samples[skip..skip + count])?;
                }
            }
            self.filtered.unref();
        }
        Ok(())
    }
    fn add(&mut self, frame: &mut Frame, tb: ff::AVRational, progress: &Progress) -> anyhow::Result<()> {
        let rate = frame.raw().sample_rate;
        anyhow::ensure!(rate > 0, "invalid audio sample rate");
        let layout = super::audio::layout_string(&frame.raw().ch_layout);
        let key = (rate, frame.format(), layout.clone());
        let mut pts = av::ts_to_secs(frame.raw().best_effort_timestamp, tb);
        if !pts.is_finite() {
            pts = av::ts_to_secs(frame.raw().pts, tb);
        }
        if !pts.is_finite() {
            pts = self.next_pts;
        }
        self.next_pts = pts + f64::from(frame.nb_samples()) / f64::from(rate);
        if self.graph.as_ref().is_none_or(|(old, _)| old != &key) {
            if let Some((_, graph)) = &mut self.graph {
                graph.push_eof();
            }
            self.drain();
            if let Some(graph) = &mut self.sync_graph {
                graph.push_eof();
            }
            self.drain_sync()?;
            let args = format!(
                "time_base=1/{rate}:sample_rate={rate}:sample_fmt={}:channel_layout={layout}",
                av::sample_fmt_name(frame.format())
            );
            // One channel alone: picked out first.
            let (pick, out) = match self.channel {
                Some(c) => (format!("pan=mono|c0=c{c},"), "mono".to_owned()),
                None => (String::new(), layout.clone()),
            };
            let chain = format!("{pick}aformat=sample_fmts=flt:sample_rates={rate}:channel_layouts={out}");
            self.graph = Some((key, Graph::new("abuffer", &args, "abuffersink", &chain, 1)?));
            if self.pcm.is_some() {
                let chain = format!("{pick}aformat=sample_fmts=s16:sample_rates={SYNC_RATE}:channel_layouts=mono");
                self.sync_graph = Some(Graph::new("abuffer", &args, "abuffersink", &chain, 1)?);
            }
        }
        unsafe {
            (*frame.0).pts = (pts * f64::from(rate)).round() as i64;
        }
        if let Some((_, graph)) = &mut self.graph {
            graph.push(frame)?;
        }
        self.drain();
        if let Some(graph) = &mut self.sync_graph {
            graph.push(frame)?;
        }
        self.drain_sync()?;
        let percent = ((self.next_pts - self.start) * 100.0 / self.envelope.duration).clamp(0.0, 99.0) as u32;
        if progress.percent.fetch_max(percent, Ordering::Relaxed) < percent {
            *progress.peaks.lock() = Some(self.envelope.peaks.clone());
        }
        Ok(())
    }
}

fn generate(
    path: &Path,
    cfg: &EngineConfig,
    (stream_index, channel): (usize, Option<usize>),
    pcm: Option<SyncPcmWriter>,
    stop: &AtomicBool,
    progress: &Progress,
    checkpoint: &dyn Fn() -> bool,
) -> anyhow::Result<(Peaks, anyhow::Result<BitrateReport>, Option<SyncPcmWriter>)> {
    let source = MediaSource::File(path.to_owned());
    let ic = super::demux::open_input(&source, cfg, None)?;
    let info = super::demux::build_media_info(&ic, &source);
    anyhow::ensure!(info.seekable && info.duration.is_finite() && info.duration > 0.0, "media not seekable");
    anyhow::ensure!(stream_index < ic.nb_streams(), "invalid audio stream");
    let stream = ic.stream(stream_index);
    unsafe {
        anyhow::ensure!((*(*stream).codecpar).codec_type == ff::AVMediaType::AVMEDIA_TYPE_AUDIO, "not an audio stream");
        for i in 0..ic.nb_streams() {
            if i != stream_index {
                (*ic.stream(i)).discard = ff::AVDiscard::AVDISCARD_ALL;
            }
        }
    }
    let codec = super::decoder::open_codec(stream, 1, None, None)?;
    let tb = unsafe { (*stream).time_base };
    let mut bitrate = BitrateAccumulator::new(&ic, stream_index, DEFAULT_BIN_MS);
    let mut analysis = AudioAnalysis {
        envelope: Envelope::new(info.duration),
        graph: None,
        sync_graph: None,
        channel,
        pcm,
        filtered: Frame::new(),
        next_pts: info.start_time,
        start: info.start_time,
    };
    let mut frame = Frame::new();
    let mut packet = Packet::new();
    let mut draining = false;
    loop {
        cancelled(stop)?;
        anyhow::ensure!(checkpoint(), "waveform generation cancelled");
        let r = unsafe { ff::avcodec_receive_frame(codec.ctx.0, frame.0) };
        if r >= 0 {
            analysis.add(&mut frame, tb, progress)?;
            frame.unref();
            continue;
        }
        if r == ff::AVERROR_EOF {
            break;
        }
        anyhow::ensure!(r == av::EAGAIN && !draining, "waveform decode: {}", av::err_str(r));
        loop {
            cancelled(stop)?;
            anyhow::ensure!(checkpoint(), "waveform generation cancelled");
            packet.unref();
            let r = unsafe { ff::av_read_frame(ic.0, packet.0) };
            if r == ff::AVERROR_EOF {
                av::check(unsafe { ff::avcodec_send_packet(codec.ctx.0, std::ptr::null()) }, "waveform drain")?;
                draining = true;
                break;
            }
            av::check(r, "waveform read")?;
            if packet.stream_index() == stream_index as i32 {
                if let Ok(accumulator) = &mut bitrate
                    && let Err(err) = accumulator.record(&packet)
                {
                    bitrate = Err(err);
                }
                av::check(unsafe { ff::avcodec_send_packet(codec.ctx.0, packet.0) }, "waveform packet")?;
                break;
            }
        }
    }
    if let Some((_, graph)) = &mut analysis.graph {
        graph.push_eof();
    }
    analysis.drain();
    if let Some(graph) = &mut analysis.sync_graph {
        graph.push_eof();
    }
    analysis.drain_sync()?;
    cancelled(stop)?;
    anyhow::ensure!(checkpoint(), "waveform generation cancelled");
    anyhow::ensure!(analysis.envelope.filled.iter().any(|v| *v), "no audio samples decoded");
    Ok((analysis.envelope.peaks, bitrate.and_then(BitrateAccumulator::finish), analysis.pcm))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn waveform_preserves_channel_peaks_and_media_time() {
        let mut e = Envelope::new(4.0);
        e.add(1.0, 48000, 2, &[-0.8, 0.7, -0.1, 0.1]);
        assert_eq!(e.peaks[0], [0, 0]);
        assert_eq!(e.peaks[BINS / 4], [(-0.8 * 32767.0) as i16, (0.7 * 32767.0) as i16]);
    }
    #[test]
    fn one_channel_of_a_stream_is_read_alone() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-wave-channel-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let result = (|| -> anyhow::Result<()> {
            // Stereo, 2 s: a loud left channel, a quiet right one.
            let rate = SYNC_RATE as u32;
            let frames = 2 * rate;
            let mut bytes = b"RIFF".to_vec();
            bytes.extend((36 + frames * 4).to_le_bytes());
            bytes.extend(b"WAVEfmt ");
            bytes.extend(16u32.to_le_bytes());
            bytes.extend(1u16.to_le_bytes());
            bytes.extend(2u16.to_le_bytes());
            bytes.extend(rate.to_le_bytes());
            bytes.extend((4 * rate).to_le_bytes());
            bytes.extend(4u16.to_le_bytes());
            bytes.extend(16u16.to_le_bytes());
            bytes.extend(b"data");
            bytes.extend((frames * 4).to_le_bytes());
            for i in 0..frames {
                let left: i16 = if i % 2 == 0 { 20000 } else { -20000 };
                let right: i16 = if i % 2 == 0 { 100 } else { -100 };
                bytes.extend(left.to_le_bytes());
                bytes.extend(right.to_le_bytes());
            }
            let media = root.join("stereo.wav");
            fs::write(&media, bytes)?;
            let cfg = EngineConfig::default();
            let loudest = |channel: Option<usize>| -> anyhow::Result<i16> {
                let stop = AtomicBool::new(false);
                load_or_generate_channel(
                    &media,
                    &cfg,
                    (0, channel),
                    &root,
                    false,
                    true,
                    &stop,
                    &Progress::default(),
                    &|| true,
                )?;
                let (mut file, count) = open_sync_cached_channel(&media, 0, channel, &root)?;
                let mut data = vec![0u8; count as usize * 2];
                file.read_exact(&mut data)?;
                Ok(data.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]]).saturating_abs()).max().unwrap_or(0))
            };
            let (left, right) = (loudest(Some(0))?, loudest(Some(1))?);
            assert!(left > 10_000 && right < 1_000, "{left} {right}");
            // The stream's own cache is another, and its key is as before.
            assert!(open_sync_cached(&media, 0, &root).is_err());
            let key = Key::new(&media, 0)?;
            assert!(!String::from_utf8(serde_json::to_vec(&key)?)?.contains("\"channel\""));
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }

    // Invoked by the parent test in independent test-binary processes.
    #[test]
    fn waveform_cache_concurrent_writer_child() -> anyhow::Result<()> {
        let Some(root) = std::env::var_os("NAVP_TEST_WAVEFORM_CONCURRENT_ROOT") else {
            return Ok(());
        };
        let root = std::path::PathBuf::from(root);
        let variant: i16 = std::env::var("NAVP_TEST_WAVEFORM_CONCURRENT_VARIANT")?.parse()?;
        let key = Key::new(&root.join("audio.wav"), 0)?;
        let file = key.file(&root)?;
        let peaks = vec![[-variant, variant]; BINS];
        for _ in 0..32 {
            save(&file, &key, &peaks, &AtomicBool::new(false))?;
            std::thread::yield_now();
        }
        Ok(())
    }

    #[test]
    fn waveform_cache_concurrent_process_replacement() -> anyhow::Result<()> {
        use std::process::{Command, Stdio};
        let root = std::env::temp_dir().join(format!("navp-wave-concurrent-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let result = (|| -> anyhow::Result<()> {
            let media = root.join("audio.wav");
            fs::write(&media, b"audio")?;
            let key = Key::new(&media, 0)?;
            let file = key.file(&root)?;
            save(&file, &key, &vec![[-100, 100]; BINS], &AtomicBool::new(false))?;
            let executable = std::env::current_exe()?;
            let spawn = |variant: &str| {
                Command::new(&executable)
                    .arg("waveform_cache_concurrent_writer_child")
                    .env("NAVP_TEST_WAVEFORM_CONCURRENT_ROOT", &root)
                    .env("NAVP_TEST_WAVEFORM_CONCURRENT_VARIANT", variant)
                    .stdout(Stdio::null())
                    .spawn()
            };
            let mut first = spawn("200")?;
            let mut second = match spawn("300") {
                Ok(child) => child,
                Err(error) => {
                    let _ = first.kill();
                    let _ = first.wait();
                    return Err(error.into());
                }
            };
            let validate = || -> anyhow::Result<()> {
                let peaks = load(&file, &key)?;
                anyhow::ensure!(peaks.len() == BINS, "incomplete waveform cache");
                let value = peaks[0][1];
                anyhow::ensure!([100, 200, 300].contains(&value), "unexpected waveform value");
                anyhow::ensure!(peaks.iter().all(|p| *p == [-value, value]), "mixed waveform records");
                Ok(())
            };
            let reads = (|| -> anyhow::Result<()> {
                for _ in 0..128 {
                    validate()?;
                    std::thread::yield_now();
                }
                Ok(())
            })();
            // Reap both children even when the reader detects a failure.
            let first_status = first.wait();
            let second_status = second.wait();
            reads?;
            anyhow::ensure!(first_status?.success(), "first cache writer failed");
            anyhow::ensure!(second_status?.success(), "second cache writer failed");
            validate()?;
            anyhow::ensure!(load(&file, &key)?[0][1] != 100, "cache was not replaced");
            assert_eq!(fs::read_dir(file.parent().unwrap())?.count(), 1);
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn waveform_cache_rejects_changed_media() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "navp-wave-test-{}-{}",
            std::process::id(),
            TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root)?;
        let result = (|| -> anyhow::Result<()> {
            let path = root.join("audio.wav");
            fs::write(&path, b"audio")?;
            let key = Key::new(&path, 0)?;
            let file = key.file(&root)?;
            let peaks = vec![[-1234, 2345]; BINS];
            save(&file, &key, &peaks, &AtomicBool::new(false))?;
            assert_eq!(load(&file, &key)?, peaks);
            assert_eq!(load_cached(&path, 0, &root)?, peaks);
            let original = fs::read(&file)?;
            let replacement = vec![[-4321, 1234]; BINS];
            assert!(save(&file, &key, &replacement, &AtomicBool::new(true)).is_err());
            assert_eq!(fs::read(&file)?, original);
            assert_eq!(load(&file, &key)?, peaks);
            save(&file, &key, &replacement, &AtomicBool::new(false))?;
            assert_eq!(load(&file, &key)?, replacement);
            assert_eq!(fs::read_dir(file.parent().unwrap())?.count(), 1);
            fs::write(&path, b"changed audio")?;
            assert!(load(&file, &Key::new(&path, 0)?).is_err());
            assert!(load_cached(&path, 0, &root).is_err());
            Ok(())
        })();
        let _ = fs::remove_dir_all(root);
        result
    }
}
