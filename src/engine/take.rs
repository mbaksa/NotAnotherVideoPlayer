//! Takes of several files: field recorders (Zoom, Tascam, Sound Devices)
//! write each input of one recording to a file of its own beside the
//! others (`ZOOM0001_Tr1.WAV`, `_Tr2`, `_TrLR`; `TASCAM_0001S12.wav`,
//! `S34`; `T01_1.WAV`, `_2`). They are one recording: the same start on
//! the recorder's clock (BWF `bext` time reference), the same length, the
//! same sample rate and format.
//!
//! Such a take is opened as one file with all their channels (the stereo
//! mix first, then the inputs in order): its lead file stands for it, and
//! the engine reads it through [`TakeIo`], which interleaves the files'
//! samples into raw PCM for FFmpeg. The other files are left out of
//! playlists ([`hidden`]); opened alone they are what they are.
use std::collections::HashMap;
use std::ffi::c_int;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use super::av::{IoSource, ff};

/// What a recorder wrote in a WAV file's `bext` chunk (EBU Tech 3285).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bext {
    /// The device (`ZOOM Handy Recorder H6`).
    pub originator: String,
    /// `2026-10-06`.
    pub date: String,
    /// `11:16:02`.
    pub time: String,
    /// The first sample's place on the recorder's clock, in samples since midnight.
    pub time_reference: u64,
}

/// A WAV file's layout: what FFmpeg needs to read its samples raw.
#[derive(Clone, Debug)]
pub struct Wav {
    float: bool,
    channels: u16,
    rate: u32,
    bits: u16,
    block: u64,
    data_offset: u64,
    /// Whole frames of samples.
    frames: u64,
    pub bext: Option<Bext>,
}

/// One file of a take.
#[derive(Clone, Debug)]
pub struct Member {
    pub path: PathBuf,
    /// What its name adds to the take's (`Tr1`, `TrLR`, `S12`, `1`).
    pub suffix: String,
    wav: Wav,
    size: u64,
}

#[derive(Debug)]
pub struct Take {
    /// The name its files share (`ZOOM0001`).
    pub name: String,
    /// The mix first (`LR`, `MS`), then the inputs in order; the first is
    /// the lead, which stands for the take.
    pub members: Vec<Member>,
    frames: u64,
}

impl Take {
    pub fn lead(&self) -> &Path {
        &self.members[0].path
    }

    pub fn channels(&self) -> usize {
        self.members.iter().map(|m| m.wav.channels as usize).sum()
    }

    pub fn bext(&self) -> Option<&Bext> {
        self.members[0].wav.bext.as_ref()
    }

    /// Each channel's name, by the file it comes from: `Tr1`, `TrLR L`.
    pub fn channel_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for m in &self.members {
            match m.wav.channels {
                1 => names.push(m.suffix.clone()),
                2 => names.extend(["L", "R"].map(|side| format!("{} {side}", m.suffix))),
                n => names.extend((1..=n).map(|i| format!("{} {i}", m.suffix))),
            }
        }
        names
    }

    /// FFmpeg's raw PCM demuxer for the samples.
    pub fn demuxer(&self) -> &'static str {
        let w = &self.members[0].wav;
        match (w.float, w.bits) {
            (true, 64) => "f64le",
            (true, _) => "f32le",
            (false, 16) => "s16le",
            (false, 24) => "s24le",
            (false, _) => "s32le",
        }
    }

    pub fn rate(&self) -> u32 {
        self.members[0].wav.rate
    }

    /// The channels' places. Inputs are put in front and around rather than
    /// on the LFE channel, which a stereo downmix leaves out.
    pub fn layout(&self) -> String {
        match self.channels() {
            1 => "mono".into(),
            2 => "stereo".into(),
            3 => "3.0".into(),
            4 => "4.0".into(),
            5 => "5.0".into(),
            6 => "6.0".into(),
            7 => "7.0".into(),
            8 => "octagonal".into(),
            n => format!("{n}c"),
        }
    }

    /// Its files' sizes together: caches keyed by the lead's size don't take
    /// the lead's own (one channel) for the take's.
    pub fn size(&self) -> u64 {
        self.members.iter().map(|m| m.size).sum()
    }

    pub fn open_io(&self) -> anyhow::Result<Box<dyn IoSource>> {
        let files = self
            .members
            .iter()
            .map(|m| Ok((File::open(&m.path)?, m.wav.clone())))
            .collect::<std::io::Result<Vec<_>>>()?;
        let block = self.members.iter().map(|m| m.wav.block).sum();
        Ok(Box::new(TakeIo {
            files,
            block,
            frames: self.frames,
            pos: 0,
            cache: Vec::new(),
            first: 0,
            scratch: Vec::new(),
        }))
    }
}

/// The take `path` leads (stands for), if it leads one.
pub fn read(path: &Path) -> Option<Arc<Take>> {
    find(path).filter(|take| take.lead() == path)
}

/// Whether `path` is a take's file other than its lead: a playlist shows the
/// take once, by its lead.
pub fn hidden(path: &Path) -> bool {
    find(path).is_some_and(|take| take.lead() != path)
}

/// `len` (the file's size) for cache keys: a take's lead counts its files
/// together.
pub fn stamp_len(path: &Path, len: u64) -> u64 {
    read(path).map_or(len, |take| take.size())
}

type Memo = HashMap<PathBuf, (Option<SystemTime>, Option<Arc<Take>>)>;
static MEMO: parking_lot::Mutex<Option<Memo>> = parking_lot::Mutex::new(None);

/// The take `path` belongs to, remembered while the file is unchanged.
pub fn find(path: &Path) -> Option<Arc<Take>> {
    // The name first: most files are no take's, and that costs no look at the disk.
    let (base, _, style) = split_name(path)?;
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if let Some((when, take)) = MEMO.lock().as_ref().and_then(|m| m.get(path).cloned())
        && when == modified
    {
        return take;
    }
    let take = gather(path, base, style).map(Arc::new);
    let mut memo = MEMO.lock();
    let memo = memo.get_or_insert_with(HashMap::new);
    if memo.len() > 4096 {
        memo.clear();
    }
    if let Some(take) = &take {
        for m in &take.members {
            let when = std::fs::metadata(&m.path).and_then(|m| m.modified()).ok();
            memo.insert(m.path.clone(), (when, Some(take.clone())));
        }
    }
    memo.insert(path.to_path_buf(), (modified, take.clone()));
    take
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Style {
    /// `_Tr1`, `_TrLR` (Zoom).
    Track,
    /// `_1` (Sound Devices, others).
    Number,
    /// `S12`, `S3` right after the take's number (Tascam).
    Pair,
}

/// A WAV file's name split into the take's and its own part.
fn split_name(path: &Path) -> Option<(String, String, Style)> {
    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("wav") {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    if let Some((base, suffix)) = stem.rsplit_once('_')
        && !base.is_empty()
    {
        if suffix.len() > 2
            && suffix[..2].eq_ignore_ascii_case("tr")
            && suffix[2..].chars().all(|c| c.is_ascii_alphanumeric())
        {
            return Some((base.to_owned(), suffix.to_owned(), Style::Track));
        }
        if (1..=2).contains(&suffix.len()) && suffix.chars().all(|c| c.is_ascii_digit()) {
            return Some((base.to_owned(), suffix.to_owned(), Style::Number));
        }
    }
    // TASCAM_0001S12: an S and one or two digits after the take's number.
    let bytes = stem.as_bytes();
    let s = stem.rfind(['S', 's'])?;
    let digits = &stem[s + 1..];
    (s > 0
        && bytes[s - 1].is_ascii_digit()
        && (1..=2).contains(&digits.len())
        && digits.chars().all(|c| c.is_ascii_digit()))
    .then(|| (stem[..s].to_owned(), stem[s..].to_owned(), Style::Pair))
}

/// The files beside `path` that make one take with it, if they do.
fn gather(path: &Path, base: String, style: Style) -> Option<Take> {
    let dir = path.parent()?;
    let mut members = Vec::new();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        let Some((b, suffix, s)) = split_name(&p) else { continue };
        if b != base || s != style || !p.is_file() {
            continue;
        }
        let Ok(wav) = read_wav(&p) else { continue };
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        members.push(Member { path: p, suffix, wav, size });
    }
    // One recording: one start on the recorder's clock, one format, one length
    // (within a tenth of a second: a file may end a block early).
    let own = members.iter().find(|m| m.path == path)?.wav.clone();
    let bext = own.bext.clone()?;
    members.retain(|m| {
        m.wav.bext.as_ref().is_some_and(|b| b.time_reference == bext.time_reference && b.date == bext.date)
            && m.wav.rate == own.rate
            && m.wav.bits == own.bits
            && m.wav.float == own.float
            && m.wav.frames.abs_diff(own.frames) <= u64::from(own.rate) / 10
    });
    let frames = members.iter().map(|m| m.wav.frames).min()?;
    if members.len() < 2 || frames == 0 {
        return None;
    }
    members.sort_by_key(|m| rank(&m.suffix));
    Some(Take { name: base, members, frames })
}

/// The mixes first (`LR`, then `MS`), then the inputs by number.
fn rank(suffix: &str) -> (u8, u32, String) {
    let lower = suffix.to_ascii_lowercase();
    let own = lower.strip_prefix("tr").unwrap_or(&lower);
    let mix = match own {
        "lr" => 0,
        "ms" => 1,
        _ => 2,
    };
    let digits: String = own.chars().filter(char::is_ascii_digit).collect();
    (mix, digits.parse().unwrap_or(u32::MAX), lower)
}

/// The layout of a WAV (or RF64) file, from its chunks.
pub fn read_wav(path: &Path) -> anyhow::Result<Wav> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut head = [0u8; 12];
    f.read_exact(&mut head)?;
    let rf64 = &head[..4] == b"RF64" || &head[..4] == b"BW64";
    anyhow::ensure!((&head[..4] == b"RIFF" || rf64) && &head[8..] == b"WAVE", "not a WAV file");
    let mut pos = 12u64;
    let mut fmt: Option<(bool, u16, u32, u16, u16)> = None;
    let mut bext = None;
    let mut big_data = None;
    for _ in 0..64 {
        let mut chunk = [0u8; 8];
        f.seek(SeekFrom::Start(pos))?;
        if f.read_exact(&mut chunk).is_err() {
            break;
        }
        let id = &chunk[..4];
        let size = u64::from(u32::from_le_bytes(chunk[4..].try_into()?));
        match id {
            b"ds64" => {
                let mut body = [0u8; 24];
                f.read_exact(&mut body)?;
                big_data = Some(u64::from_le_bytes(body[8..16].try_into()?));
            }
            b"fmt " => {
                let mut body = [0u8; 40];
                let n = f.read(&mut body)?;
                anyhow::ensure!(n >= 16, "short fmt chunk");
                let tag = u16::from_le_bytes([body[0], body[1]]);
                let channels = u16::from_le_bytes([body[2], body[3]]);
                let rate = u32::from_le_bytes(body[4..8].try_into()?);
                let block = u16::from_le_bytes([body[12], body[13]]);
                let bits = u16::from_le_bytes([body[14], body[15]]);
                // WAVE_FORMAT_EXTENSIBLE: the format is the sub-format GUID's first two bytes.
                let tag = if tag == 0xFFFE && n >= 26 { u16::from_le_bytes([body[24], body[25]]) } else { tag };
                fmt = Some((tag == 3, channels, rate, bits, block));
                anyhow::ensure!(tag == 1 || tag == 3, "not PCM");
            }
            b"bext" => {
                let mut body = vec![0u8; 346];
                f.read_exact(&mut body)?;
                let text = |range: std::ops::Range<usize>| {
                    String::from_utf8_lossy(&body[range]).trim_end_matches(['\0', ' ']).trim().to_owned()
                };
                bext = Some(Bext {
                    originator: text(256..288),
                    date: text(320..330),
                    time: text(330..338),
                    time_reference: u64::from_le_bytes(body[338..346].try_into()?),
                });
            }
            b"data" => {
                let (float, channels, rate, bits, block) = fmt.ok_or_else(|| anyhow::anyhow!("no fmt chunk"))?;
                let block = u64::from(block);
                anyhow::ensure!(
                    channels > 0
                        && rate > 0
                        && block == u64::from(channels) * u64::from(bits) / 8
                        && match float {
                            true => bits == 32 || bits == 64,
                            false => matches!(bits, 16 | 24 | 32),
                        },
                    "unsupported sample format"
                );
                let data_offset = pos + 8;
                let size = match big_data {
                    Some(big) if rf64 && size == 0xFFFF_FFFF => big,
                    _ => size,
                };
                // A recording cut short (the battery ran out) says more than it has.
                let size = size.min(len.saturating_sub(data_offset));
                return Ok(Wav { float, channels, rate, bits, block, data_offset, frames: size / block, bext });
            }
            _ => {}
        }
        pos += 8 + size + (size & 1);
    }
    anyhow::bail!("no data chunk")
}

/// Raw PCM of a take's files, their samples interleaved frame by frame.
struct TakeIo {
    files: Vec<(File, Wav)>,
    /// Bytes of one frame of the take (all channels).
    block: u64,
    frames: u64,
    pos: u64,
    /// Interleaved frames from `first` on.
    cache: Vec<u8>,
    first: u64,
    scratch: Vec<u8>,
}

/// Frames read from each file at a time.
const CHUNK: u64 = 8192;

impl TakeIo {
    fn len(&self) -> u64 {
        self.frames * self.block
    }

    fn fill(&mut self, frame: u64) -> std::io::Result<()> {
        let n = CHUNK.min(self.frames - frame);
        self.cache.clear();
        self.cache.resize((n * self.block) as usize, 0);
        let mut at = 0usize;
        for (file, wav) in &mut self.files {
            let bytes = (n * wav.block) as usize;
            self.scratch.clear();
            self.scratch.resize(bytes, 0);
            file.seek(SeekFrom::Start(wav.data_offset + frame * wav.block))?;
            // A file a little shorter than the take: silence after its end.
            let mut got = 0;
            while got < bytes {
                match file.read(&mut self.scratch[got..])? {
                    0 => break,
                    k => got += k,
                }
            }
            let block = wav.block as usize;
            for (i, sample) in self.scratch.chunks_exact(block).enumerate() {
                let to = i * self.block as usize + at;
                self.cache[to..to + block].copy_from_slice(sample);
            }
            at += block;
        }
        self.first = frame;
        Ok(())
    }
}

impl IoSource for TakeIo {
    fn read(&mut self, buf: &mut [u8]) -> c_int {
        if self.pos >= self.len() {
            return 0;
        }
        let frame = self.pos / self.block;
        let cached = self.cache.len() as u64 / self.block;
        if !(self.first..self.first + cached).contains(&frame)
            && let Err(e) = self.fill(frame)
        {
            log::warn!("reading a take failed: {e}");
            return ff::AVERROR(5); // EIO
        }
        let off = (self.pos - self.first * self.block) as usize;
        let n = buf.len().min(self.cache.len() - off);
        buf[..n].copy_from_slice(&self.cache[off..off + n]);
        self.pos += n as u64;
        n as c_int
    }

    fn seek(&mut self, offset: i64, whence: c_int) -> i64 {
        let len = self.len() as i64;
        let target = match whence & !(ff::AVSEEK_FORCE as c_int) {
            w if w == ff::AVSEEK_SIZE as c_int => return len,
            0 => offset,
            1 => self.pos as i64 + offset,
            2 => len + offset,
            _ => return -1,
        };
        if target < 0 {
            return -1;
        }
        self.pos = (target as u64).min(len as u64);
        self.pos as i64
    }

    fn seekable(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A WAV file as a field recorder writes it: `bext`, then the samples.
    fn wav(path: &Path, channels: u16, samples: &[i16], time_reference: u64) {
        let mut bext = vec![0u8; 602];
        bext[256..275].copy_from_slice(b"ZOOM Handy Recorder");
        bext[320..330].copy_from_slice(b"2026-10-06");
        bext[330..338].copy_from_slice(b"11:16:02");
        bext[338..346].copy_from_slice(&time_reference.to_le_bytes());
        let mut fmt = Vec::new();
        fmt.extend(1u16.to_le_bytes());
        fmt.extend(channels.to_le_bytes());
        fmt.extend(48_000u32.to_le_bytes());
        fmt.extend((48_000 * 2 * u32::from(channels)).to_le_bytes());
        fmt.extend((2 * channels).to_le_bytes());
        fmt.extend(16u16.to_le_bytes());
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut body = b"WAVE".to_vec();
        for (id, chunk) in [(b"bext", &bext), (b"fmt ", &fmt), (b"data", &data)] {
            body.extend(id);
            body.extend((chunk.len() as u32).to_le_bytes());
            body.extend(chunk);
        }
        let mut file = b"RIFF".to_vec();
        file.extend((body.len() as u32).to_le_bytes());
        file.extend(body);
        std::fs::write(path, file).unwrap();
    }

    fn all(io: &mut dyn IoSource) -> Vec<i16> {
        let mut out = Vec::new();
        let mut buf = [0u8; 7];
        loop {
            let n = io.read(&mut buf);
            if n <= 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
        out.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect()
    }

    #[test]
    fn a_recorders_files_of_one_recording_are_one_take_with_their_channels() {
        let dir = std::env::temp_dir().join(format!("navp-take-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tr = |n: &str| dir.join(format!("ZOOM0001_{n}.WAV"));
        wav(&tr("Tr2"), 1, &[20, 21, 22], 1000);
        wav(&tr("Tr1"), 1, &[10, 11, 12], 1000);
        wav(&tr("TrLR"), 2, &[1, 2, 3, 4, 5, 6], 1000);
        // Another recording's file of the same name: not of the take.
        wav(&dir.join("ZOOM0002_Tr1.WAV"), 1, &[0, 0, 0], 5000);
        let take = read(&tr("TrLR")).expect("the mix leads the take");
        assert_eq!(take.name, "ZOOM0001");
        assert_eq!(take.channels(), 4);
        assert_eq!(take.channel_names(), ["TrLR L", "TrLR R", "Tr1", "Tr2"]);
        assert_eq!((take.demuxer(), take.layout().as_str()), ("s16le", "4.0"));
        assert!(read(&tr("Tr1")).is_none() && hidden(&tr("Tr1")) && hidden(&tr("Tr2")));
        assert!(!hidden(&tr("TrLR")) && find(&dir.join("ZOOM0002_Tr1.WAV")).is_none());
        let mut io = take.open_io().unwrap();
        assert_eq!(all(io.as_mut()), [1, 2, 10, 20, 3, 4, 11, 21, 5, 6, 12, 22]);
        // Into the middle of the second frame (8 bytes a frame).
        assert_eq!(io.seek(10, 0), 10);
        assert_eq!(all(io.as_mut()), [4, 11, 21, 5, 6, 12, 22]);
        assert_eq!(io.seek(0, ff::AVSEEK_SIZE as c_int), 24);

        // A file of another start isn't of the take: two left.
        wav(&tr("Tr2"), 1, &[20, 21, 22], 1001);
        MEMO.lock().take();
        let take = read(&tr("TrLR")).unwrap();
        assert_eq!(take.channels(), 3);
        assert!(!hidden(&tr("Tr2")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_of_takes_files() {
        let split = |name: &str| split_name(Path::new(name)).map(|(b, s, _)| (b, s));
        assert_eq!(split("ZOOM0001_Tr1.WAV"), Some(("ZOOM0001".into(), "Tr1".into())));
        assert_eq!(split("ZOOM0001_TrLR.wav"), Some(("ZOOM0001".into(), "TrLR".into())));
        assert_eq!(split("TASCAM_0001S12.wav"), Some(("TASCAM_0001".into(), "S12".into())));
        assert_eq!(split("T01_2.WAV"), Some(("T01".into(), "2".into())));
        assert_eq!(split("song.wav"), None);
        assert_eq!(split("ZOOM0001_Tr1.mp3"), None);
        assert_eq!(split("R_20260205-110659.wav"), None);
    }
}

#[cfg(test)]
mod real {
    /// `NAVP_TAKE=/path/ZOOM0001_Tr1.WAV cargo test --release a_real_take -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn a_real_take() {
        let path = std::path::PathBuf::from(std::env::var("NAVP_TAKE").unwrap());
        let take = super::read(&path).expect("a take");
        println!("{} · {} channels {:?} · {:?}", take.name, take.channels(), take.channel_names(), take.bext());
        let info = crate::engine::probe::sequence_media(&path, &Default::default()).expect("probed").1;
        println!("{:.3} s · {:?}", info.duration, info.metadata);
        println!("group: {:?}", crate::engine::audio_alignment::sync_track(&path, &info));
        let source = crate::engine::audio_alignment::probe_source_for_test(path.clone());
        println!("starts at {:?} s (wall clock)", source.map(|s| s.0 as f64 / 8000.));
        for t in info.tracks_of(crate::engine::TrackKind::Audio) {
            println!("audio: {} ch @ {}", t.channels, t.sample_rate);
        }
    }
}
