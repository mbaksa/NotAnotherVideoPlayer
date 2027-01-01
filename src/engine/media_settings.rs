//! Settings for one file in particular, over the player's own: the UI
//! resolves them for each file it plays (the file, its folders, its camera in
//! a sequence, then the general setting; see `crate::media_overrides`) and
//! installs the resolver here, so every session finds its file's, including
//! gapless next items and a sequence's cameras.

use super::types::{Deinterlace, EngineConfig};
use std::path::Path;
use std::sync::Arc;

/// Values set for a file (or inherited from above it); `None` for each
/// leaves the player's setting.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaSettings {
    pub deinterlace: Option<Deinterlace>,
    pub color: Option<super::color::ColorTransform>,
    /// A creative look after the transform.
    pub style: Option<super::color::Style>,
    /// Exposure compensation for log footage, in stops.
    pub exposure: Option<f32>,
    /// Color and enhancement of the picture.
    pub picture: Option<super::types::PictureAdjust>,
    /// How loud it plays.
    pub leveling: Option<super::loudness::Leveling>,
}

impl MediaSettings {
    /// `cfg` with these over it.
    pub fn apply(&self, cfg: &mut EngineConfig) {
        if let Some(d) = self.deinterlace {
            cfg.deinterlace = d;
        }
        if let Some(c) = &self.color {
            cfg.color_transform = c.clone();
        }
        if let Some(s) = &self.style {
            cfg.creative_style = s.clone();
        }
        if let Some(ev) = self.exposure {
            cfg.log_exposure = ev;
        }
        if let Some(p) = &self.picture {
            cfg.picture = p.clone();
        }
        if let Some(l) = self.leveling {
            cfg.leveling = l;
        }
    }
}

type Resolver = Arc<dyn Fn(&Path) -> MediaSettings + Send + Sync>;

static RESOLVER: parking_lot::RwLock<Option<Resolver>> = parking_lot::RwLock::new(None);

/// Installs the UI's resolver (cheap: it is asked again every second or so
/// while a file plays, so changes apply without reopening it).
pub fn set_resolver(resolver: Resolver) {
    *RESOLVER.write() = Some(resolver);
    changed();
}

static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Tells the sessions that what `resolve` gives may have changed, so they
/// read it again at their next picture (else they do every 30 pictures).
pub fn changed() {
    GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Counts `changed` calls.
pub fn generation() -> u64 {
    GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

/// The settings for `path` (nothing without a resolver).
pub fn resolve(path: &Path) -> MediaSettings {
    let resolver = RESOLVER.read().clone();
    resolver.map(|r| r(path)).unwrap_or_default()
}
