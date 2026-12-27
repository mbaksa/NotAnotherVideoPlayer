//! Pictures of a sequence (`.otio`), put together from the pictures already
//! cached for its cameras' files: no file is decoded for them.

use super::cache::{self, HoverCache};
use super::{Thumbnail, ThumbnailFrequency, ThumbnailPolicy, ThumbnailResolution, ThumbnailSpec};
use crate::engine::EngineConfig;
use crate::engine::types::MediaSource;
use crate::sequence::Sequence;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// The best pictures there are of a file, made by anything before.
pub(crate) enum SourcePictures {
    /// A filmstrip.
    Filmstrip(HoverCache),
    /// Only the one picture the playlist shows for it (RGBA).
    Single(Thumbnail),
}

/// A filmstrip as `policy` asks for, else any filmstrip of the file, else the
/// one picture the playlist shows for it.
pub(crate) fn best_cached(
    path: &Path,
    stream: usize,
    duration: f64,
    policy: ThumbnailPolicy,
    directory: &Path,
    stop: &AtomicBool,
) -> Option<SourcePictures> {
    let filmstrip = |policy: ThumbnailPolicy| {
        let spec = policy.spec(stream, duration).ok()?;
        cache::with_compatible_cache(path, spec, directory, stop, |spec| HoverCache::load(path, spec, directory, stop))
            .ok()
    };
    // Any filmstrip satisfies the lowest recipe.
    let lowest = ThumbnailPolicy { frequency: ThumbnailFrequency::Low, resolution: ThumbnailResolution::Low, ..policy };
    if let Some(cache) = filmstrip(policy).or_else(|| filmstrip(lowest)) {
        return Some(SourcePictures::Filmstrip(cache));
    }
    let target = duration * super::representative_fraction(path);
    let resolutions = [
        policy.resolution,
        ThumbnailResolution::Standard,
        ThumbnailResolution::High,
        ThumbnailResolution::Low,
        ThumbnailResolution::VeryHigh,
        ThumbnailResolution::Ultra,
    ];
    resolutions.into_iter().find_map(|resolution| {
        let (width, height) = resolution.dimensions();
        let spec = ThumbnailSpec { stream, count: 1, width, height, frame_sampling: policy.frame_sampling };
        let (time, jpeg) = cache::representative_jpeg(path, spec, directory, target).ok()?;
        cache::decode_representative(jpeg, spec, time).ok().map(SourcePictures::Single)
    })
}

/// What a sequence's pictures were made of.
pub(crate) struct Composed {
    /// Every camera file had a filmstrip: nothing more can be gained by
    /// putting them together again.
    pub complete: bool,
}

/// The pictures of a sequence at `spec`'s sample times: at each, the first
/// camera (in the sequence's order) that recorded then, its cached picture
/// nearest that moment. Times no camera recorded are left out. Fails if no
/// camera's file has any picture cached.
pub(crate) fn compose(
    path: &Path,
    cfg: &EngineConfig,
    spec: ThumbnailSpec,
    directory: &Path,
    stop: &AtomicBool,
    progress: &super::GenerationProgress,
    mut publish: impl FnMut(Thumbnail) -> anyhow::Result<()>,
) -> anyhow::Result<Composed> {
    spec.validate()?;
    let sequence = Sequence::load(path)?;
    let duration = sequence.duration();
    anyhow::ensure!(duration > 0.0, "empty sequence");
    let clips: Vec<Vec<&crate::sequence::Clip>> =
        sequence.tracks.iter().filter(|t| t.video && t.enabled).map(|t| t.clips.iter().collect()).collect();
    let resolution = [
        ThumbnailResolution::Low,
        ThumbnailResolution::Standard,
        ThumbnailResolution::High,
        ThumbnailResolution::VeryHigh,
        ThumbnailResolution::Ultra,
    ]
    .into_iter()
    .find(|r| r.dimensions() == (spec.width, spec.height))
    .unwrap_or_default();
    let policy =
        ThumbnailPolicy { frequency: ThumbnailFrequency::Low, resolution, frame_sampling: spec.frame_sampling };
    let mut files: HashMap<PathBuf, Option<SourcePictures>> = HashMap::new();
    let mut complete = true;
    let mut read = |file: &Path, files: &mut HashMap<PathBuf, Option<SourcePictures>>| -> anyhow::Result<()> {
        super::cancelled(stop)?;
        if !files.contains_key(file) {
            let source = MediaSource::File(file.to_path_buf());
            let probe = crate::engine::probe::cached_playlist(&source, cfg)
                .filter(|p| p.duration > 0.0)
                .or_else(|| crate::engine::probe::probe(&source, cfg));
            let pictures = probe.and_then(|p| best_cached(file, p.video_stream?, p.duration, policy, directory, stop));
            if !matches!(pictures, Some(SourcePictures::Filmstrip(_))) {
                complete = false;
            }
            files.insert(file.to_path_buf(), pictures);
        }
        Ok(())
    };
    // The clip under `t` of each camera, in order.
    let under = |t: f64| clips.iter().filter_map(move |track| track.iter().find(|c| t >= c.start && t < c.end()));
    let mut targets: Vec<f64> = if spec.count == 1 {
        // The playlist's picture: snapped into the nearest recording.
        let target = duration * super::representative_fraction(path);
        let nearest = clips
            .iter()
            .flatten()
            .map(|c| target.clamp(c.start, (c.end() - 0.001).max(c.start)))
            .min_by(|a, b| (a - target).abs().total_cmp(&(b - target).abs()));
        vec![nearest.unwrap_or(target)]
    } else {
        (0..spec.count).map(|i| duration * (f64::from(i) + 0.5) / f64::from(spec.count)).collect()
    };
    targets.retain(|&t| under(t).next().is_some());
    progress.set_total(targets.len() as u32);
    let mut published = 0;
    for (n, &t) in targets.iter().enumerate() {
        progress.set_done(n as u32);
        let mut picture = None;
        let mut single = None;
        for clip in under(t) {
            read(&clip.path, &mut files)?;
            match files.get(&clip.path) {
                Some(Some(SourcePictures::Filmstrip(cache))) => {
                    let at = clip.file_time(t);
                    let nearest = cache
                        .sample_times()
                        .enumerate()
                        .min_by(|a, b| (a.1 - at).abs().total_cmp(&(b.1 - at).abs()))
                        .map(|(i, _)| i);
                    if let Some(i) = nearest
                        && let Ok(found) = cache.decode_at(i, stop)
                    {
                        picture = Some(found.image);
                        break;
                    }
                }
                Some(Some(SourcePictures::Single(found))) if single.is_none() => single = Some(found.image.clone()),
                _ => {}
            }
        }
        let Some(image) = picture.or(single) else { continue };
        let image = fit(image, spec.width, spec.height);
        publish(Thumbnail { time: t, image })?;
        published += 1;
    }
    progress.set_done(targets.len() as u32);
    drop(read);
    anyhow::ensure!(published > 0, "no pictures are cached for this sequence's cameras");
    Ok(Composed { complete })
}

/// Scaled to fit within `width` × `height`, keeping its shape.
fn fit(image: image::RgbaImage, width: u32, height: u32) -> image::RgbaImage {
    let (w, h) = image.dimensions();
    if w <= width && h <= height {
        return image;
    }
    let scale = (width as f32 / w as f32).min(height as f32 / h as f32);
    let (nw, nh) = (((w as f32 * scale).round() as u32).max(1), ((h as f32 * scale).round() as u32).max(1));
    image::imageops::resize(&image, nw.min(width), nh.min(height), image::imageops::FilterType::Triangle)
}
