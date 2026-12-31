//! Cover art the user gives a sound file: shown for it in the playlist,
//! its item panel and while it plays, over any picture the file carries.
//! Kept in NAVP's data folder (`cover-art/`), never beside the file, as a
//! picture of at most `SIDE` pixels a side and a note of the file's path.

use super::player::PlayerView;
use super::thumbnails::Preview;
use crate::engine::thumbnails::Thumbnail;
use gpui::{Context, RenderImage, Window};
use image::{DynamicImage, ImageFormat, ImageReader};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The largest side kept (it is shown large while the music plays).
const SIDE: u32 = 1024;
const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;

fn folder() -> PathBuf {
    crate::data_dir::data_dir().join("cover-art")
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_owned())
}

/// The name its files go under: FNV-1a of the path's bytes.
fn stem(path: &Path) -> String {
    let bytes = absolute(path).into_os_string().into_encoded_bytes();
    let hash = bytes.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100000001b3));
    format!("{hash:016x}")
}

/// The picture's file for `path` (JPEG or PNG), when it is this path's
/// (its note names it: two paths may share a name).
fn stored(path: &Path) -> Option<PathBuf> {
    let dir = folder();
    let stem = stem(path);
    let note = fs::read(dir.join(format!("{stem}.path"))).ok()?;
    if note != absolute(path).into_os_string().into_encoded_bytes() {
        return None;
    }
    ["jpg", "png"].into_iter().map(|ext| dir.join(format!("{stem}.{ext}"))).find(|file| file.is_file())
}

/// Reads an image file the user chose, as a picture of at most `SIDE` a side.
fn read_image(file: &Path) -> anyhow::Result<DynamicImage> {
    let mut bytes = Vec::new();
    fs::File::open(file)?.take(MAX_INPUT_BYTES + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= MAX_INPUT_BYTES, "The image is larger than 64 MiB");
    let format = image::guess_format(&bytes)?;
    anyhow::ensure!(
        matches!(format, ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP),
        "Only JPEG, PNG and WebP images can be cover art"
    );
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode()?;
    anyhow::ensure!(image.width() > 0 && image.height() > 0, "The image is empty");
    Ok(if image.width() > SIDE || image.height() > SIDE { image.thumbnail(SIDE, SIDE) } else { image })
}

/// Keeps `image` as `path`'s cover art.
fn save(path: &Path, image: &DynamicImage) -> anyhow::Result<()> {
    let dir = folder();
    fs::create_dir_all(&dir)?;
    let stem = stem(path);
    let alpha = image.color().has_alpha() && image.to_rgba8().pixels().any(|p| p[3] != 255);
    let (ext, other) = if alpha { ("png", "jpg") } else { ("jpg", "png") };
    let mut bytes = Vec::new();
    if alpha {
        image.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)?;
    } else {
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90).encode_image(&image.to_rgb8())?;
    }
    let write = |name: String, data: &[u8]| -> std::io::Result<()> {
        let tmp = dir.join(format!("{name}.tmp"));
        fs::write(&tmp, data)?;
        fs::rename(&tmp, dir.join(name))
    };
    write(format!("{stem}.{ext}"), &bytes)?;
    write(format!("{stem}.path"), &absolute(path).into_os_string().into_encoded_bytes())?;
    let _ = fs::remove_file(dir.join(format!("{stem}.{other}")));
    Ok(())
}

fn remove(path: &Path) -> std::io::Result<()> {
    let dir = folder();
    let stem = stem(path);
    for ext in ["jpg", "png", "path"] {
        match fs::remove_file(dir.join(format!("{stem}.{ext}"))) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    Ok(())
}

/// The largest side of a file's own cover as shown in rows and panels
/// (a playlist of albums keeps one per track; playing shows it whole).
const EMBEDDED_SIDE: u32 = 256;

/// The cover the file carries, made small (BGRA).
fn load_embedded(path: &Path) -> Option<Preview> {
    let bytes = crate::engine::probe::embedded_cover(path)?;
    let image = image::load_from_memory(&bytes).ok()?;
    let image = if image.width().max(image.height()) > EMBEDDED_SIDE {
        image.thumbnail(EMBEDDED_SIDE, EMBEDDED_SIDE)
    } else {
        image
    };
    Some(preview(&image))
}

/// The picture as shown (BGRA).
fn load(path: &Path) -> Option<Preview> {
    let file = stored(path)?;
    let image = ImageReader::open(file).ok()?.with_guessed_format().ok()?.decode().ok()?;
    Some(preview(&image))
}

fn preview(image: &DynamicImage) -> Preview {
    let mut pixels = image.to_rgba8();
    for p in pixels.pixels_mut() {
        p.0.swap(0, 2);
    }
    Preview::from_bgra(Thumbnail { time: 0., image: pixels })
}

/// The covers read so far (`None`: the file has none of the user's).
#[derive(Default)]
pub(super) struct CoverArts {
    known: HashMap<PathBuf, Option<Preview>>,
    /// Asked for while drawing (`&self`), so behind a cell.
    reading: std::cell::RefCell<HashSet<PathBuf>>,
    /// The covers files carry (`None`: none), small, for rows and panels.
    embedded: HashMap<PathBuf, Option<Preview>>,
    reading_embedded: std::cell::RefCell<HashSet<PathBuf>>,
}

/// The band under a cover for its title, one line or two.
pub(super) const TITLE_BAND: f32 = 52.;
pub(super) const TITLE_BAND_TWO_LINES: f32 = 76.;

impl CoverArts {
    /// Its picture as shown, if known.
    pub(super) fn get(&self, path: &Path) -> Option<&Preview> {
        self.known.get(path)?.as_ref()
    }
}

impl PlayerView {
    /// `path`'s cover art, read in the background the first time it is asked
    /// for (the view is drawn again when it comes).
    pub(super) fn cover_art(&self, path: &Path, cx: &mut Context<Self>) -> Option<Preview> {
        if let Some(known) = self.cover_arts.known.get(path) {
            return known.clone();
        }
        if self.cover_arts.reading.borrow_mut().insert(path.to_owned()) {
            let path = path.to_owned();
            let executor = cx.background_executor().clone();
            cx.spawn(async move |this, cx| {
                let read = executor
                    .spawn({
                        let path = path.clone();
                        async move { load(&path) }
                    })
                    .await;
                let _ = this.update(cx, |v, cx| {
                    v.cover_arts.reading.borrow_mut().remove(&path);
                    let found = read.is_some();
                    v.cover_arts.known.insert(path, read);
                    if found {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        None
    }

    /// The cover a sound file's row and panel show: the user's, else the
    /// one the file carries (read in the background the first time).
    pub(super) fn row_cover_art(&self, path: &Path, cx: &mut Context<Self>) -> Option<Preview> {
        // The user's first; while it isn't known yet, nothing (not the
        // file's own for a moment, then the user's).
        match self.cover_arts.known.get(path) {
            Some(Some(user)) => return Some(user.clone()),
            Some(None) => {}
            None => return self.cover_art(path, cx),
        }
        if let Some(known) = self.cover_arts.embedded.get(path) {
            return known.clone();
        }
        if self.cover_arts.reading_embedded.borrow_mut().insert(path.to_owned()) {
            let path = path.to_owned();
            let executor = cx.background_executor().clone();
            cx.spawn(async move |this, cx| {
                let read = executor
                    .spawn({
                        let path = path.clone();
                        async move { load_embedded(&path) }
                    })
                    .await;
                let _ = this.update(cx, |v, cx| {
                    v.cover_arts.reading_embedded.borrow_mut().remove(&path);
                    let found = read.is_some();
                    v.cover_arts.embedded.insert(path, read);
                    if found {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        None
    }

    /// Sets `path`'s cover art from an image file.
    pub(super) fn set_cover_art_file(&mut self, path: PathBuf, image: PathBuf, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let done = executor
                .spawn({
                    let path = path.clone();
                    async move {
                        let image = read_image(&image)?;
                        save(&path, &image)?;
                        anyhow::Ok(preview(&image))
                    }
                })
                .await;
            let _ = this.update(cx, |v, cx| match done {
                Ok(preview) => {
                    // The old one is shown until this one replaces it.
                    if let Some(Some(old)) = v.cover_arts.known.insert(path, Some(preview)) {
                        v.retired.push_back((old.image.id, super::player::RETIRE_AFTER));
                    }
                    v.osd("Cover art set", cx);
                    cx.notify();
                }
                Err(err) => v.osd(format!("Could not set the cover art - {err:#}"), cx),
            });
        })
        .detach();
    }

    pub(super) fn prompt_cover_art_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose cover art (JPEG, PNG or WebP)".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = rx.await else { return };
            let Some(image) = paths.pop() else { return };
            let _ = this.update(cx, |v, cx| v.set_cover_art_file(path, image, cx));
        })
        .detach();
    }

    pub(super) fn clear_cover_art(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        match remove(&path) {
            Ok(()) => {
                if let Some(Some(old)) = self.cover_arts.known.insert(path, None) {
                    self.retired.push_back((old.image.id, super::player::RETIRE_AFTER));
                }
                self.osd("Cover art cleared", cx);
            }
            Err(err) => self.osd(format!("Could not clear the cover art - {err}"), cx),
        }
        cx.notify();
    }

    /// The picture to show: the user's cover art while its sound file plays
    /// (over the file's own cover, or none), else the frame. With its size,
    /// shape and padding.
    pub(super) fn shown_picture(&self) -> (Option<Arc<RenderImage>>, (u32, u32), f64, u32) {
        if self.cover_hidden() {
            return (None, self.frame_size, self.frame_shape, self.frame_pad);
        }
        if let Some(cover) = self.playing_cover_art() {
            let size = cover.size(0);
            let (w, h) = (size.width.0.max(1) as u32, size.height.0.max(1) as u32);
            return (Some(cover), (w, h), f64::from(w) / f64::from(h), 0);
        }
        (self.frame.clone(), self.frame_size, self.frame_shape, self.frame_pad)
    }

    /// Sound alone plays (no sequence): its picture is a cover.
    fn sound_alone(&self) -> bool {
        self.sequence.is_none()
            && self.player.is_active()
            && self.player.with_state(|s| s.media.as_ref().is_some_and(|m| !m.has_video()))
    }

    /// Sound alone plays: its title and the line under it (artist - album).
    pub(super) fn sound_title(&self) -> Option<(String, Option<String>)> {
        if !self.sound_alone() {
            return None;
        }
        self.player.with_state(|st| {
            let m = st.media.as_ref();
            let title = m
                .and_then(|m| m.title.clone())
                .or_else(|| st.source.as_ref().map(|s| s.display_name()))
                .unwrap_or_default();
            let sub = m
                .map(|m| [m.artist.clone(), m.album.clone()].into_iter().flatten().collect::<Vec<_>>().join(" - "))
                .filter(|s| !s.is_empty());
            Some((title, sub))
        })
    }

    /// The band under a sound file's cover kept for its title (logical
    /// pixels, 0: none): a cover shows and its title goes under it.
    pub(super) fn cover_title_band(&self) -> f32 {
        if !self.settings.cover_art_title || self.shown_picture().0.is_none() {
            return 0.;
        }
        let band = match self.sound_title() {
            Some((_, Some(_))) => TITLE_BAND_TWO_LINES,
            Some((_, None)) => TITLE_BAND,
            None => return 0.,
        };
        // In fullscreen the controls float over the picture's bottom: the
        // title stays above them, shown or not (so it never moves).
        if self.in_fullscreen && !self.controls_beside() { band + self.fullscreen_overlay_h() } else { band }
    }

    /// The cover art is not to be shown (`CoverArtView::Hide`).
    pub(super) fn cover_hidden(&self) -> bool {
        self.settings.cover_art_view == crate::settings::CoverArtView::Hide && self.sound_alone()
    }

    /// While sound alone plays with a cover shown over a blurred fill: the
    /// cover blurred (made once per picture), else none.
    pub(super) fn cover_backdrop(&mut self) -> Option<Arc<RenderImage>> {
        let (frame, size, _, pad) = self.shown_picture();
        let wanted = self.settings.cover_art_view == crate::settings::CoverArtView::Blurred && self.sound_alone();
        let Some(cover) = frame.filter(|_| wanted) else {
            if let Some((old, _)) = self.cover_blur.take() {
                self.retired.push_back((old.id, super::player::RETIRE_AFTER));
            }
            return None;
        };
        if let Some((blurred, from)) = &self.cover_blur
            && *from == cover.id
        {
            return Some(blurred.clone());
        }
        let made = cover
            .as_bytes(0)
            .and_then(|bytes| super::glass::blurred(bytes, size.0, size.1, pad, None))
            .and_then(|(pixels, w, h)| image::RgbaImage::from_raw(w, h, pixels))
            .map(|img| Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(img)])));
        if let Some((old, _)) = self.cover_blur.take() {
            self.retired.push_back((old.id, super::player::RETIRE_AFTER));
        }
        self.cover_blur = made.clone().map(|b| (b, cover.id));
        made
    }

    /// While a sound file with the user's cover art plays: that picture, to
    /// show instead of the frames (none, or the file's own cover).
    pub(super) fn playing_cover_art(&self) -> Option<Arc<RenderImage>> {
        if self.sequence.is_some() {
            return None;
        }
        let path = self.player.with_state(|s| match (&s.source, &s.media) {
            (Some(crate::engine::MediaSource::File(path)), Some(media)) if !media.has_video() => Some(path.clone()),
            _ => None,
        })?;
        self.cover_arts.get(&path).map(|p| p.image.clone())
    }

    /// Reads the playing sound file's cover art if not yet known.
    pub(super) fn ask_playing_cover_art(&self, cx: &mut Context<Self>) {
        let path = self.player.with_state(|s| match (&s.source, &s.media) {
            (Some(crate::engine::MediaSource::File(path)), Some(media)) if !media.has_video() => Some(path.clone()),
            _ => None,
        });
        if let Some(path) = path {
            self.cover_art(&path, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_with_the_same_name_keep_their_own_note() {
        let a = Path::new("/music/a.flac");
        let b = Path::new("/music/b.flac");
        assert_ne!(stem(a), stem(b));
        assert_eq!(stem(a), stem(Path::new("/music/a.flac")));
    }
}
