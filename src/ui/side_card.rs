//! The card beside the playlist while scrubbing its items: the picture (or
//! the sound's waveform) at the pointer, the file's formats, and its bit
//! rate. In the player's window it sits over the picture, left of the
//! playlist; in the playlist's own window, left of the playlist (over the
//! collection panel) when it fits there whole, else above or below the row
//! at the window's left edge.

use super::player::PlayerView;
use super::render::{audio_zoom_preview, playlist_side_display_dimensions};
use super::widgets::format_time;
use crate::settings::PlaylistThumbnails;
use gpui::{
    AnyElement, Bounds, Context, Hsla, IntoElement, ParentElement, Pixels, Styled, Window, canvas, deferred, div,
    point, px, size,
};

/// Where the card is drawn, which decides the room it has.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Place {
    /// The player's window: over the picture.
    Picture,
    /// The playlist's own window.
    PlaylistWindow,
}

/// How the card lies vertically in a spot.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Align {
    /// Level with the row, kept inside the spot.
    Row(Pixels),
    /// Against the spot's bottom (above the row).
    Bottom,
    /// Against the spot's top (below the row).
    Top,
}

/// Room for the card: it goes against the right side (beside the playlist)
/// or the left one (the playlist window's edge).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Spot {
    left: Pixels,
    right: Pixels,
    top: Pixels,
    bottom: Pixels,
    align: Align,
    to_right: bool,
}

impl Spot {
    fn available(&self) -> (f32, f32) {
        (f32::from(self.right - self.left), f32::from(self.bottom - self.top - px(4.)))
    }

    fn origin(&self, width: Pixels, height: Pixels) -> gpui::Point<Pixels> {
        let x = if self.to_right { self.right - width } else { self.left };
        let lowest = (self.bottom - height - px(4.)).max(self.top);
        let y = match self.align {
            Align::Row(y) => y.clamp(self.top, lowest),
            Align::Bottom => lowest,
            Align::Top => self.top,
        };
        point(x, y)
    }
}

/// The spots in the playlist's window, best first: beside the playlist,
/// above the row, below it.
fn playlist_window_spots(area: Bounds<Pixels>, playlist: Bounds<Pixels>, row: Bounds<Pixels>) -> [Spot; 3] {
    let (left, right) = (area.left() + px(4.), area.right() - px(4.));
    [
        Spot {
            left,
            right: playlist.left() - px(6.),
            top: area.top() + px(4.),
            bottom: area.bottom(),
            align: Align::Row(row.top()),
            to_right: true,
        },
        Spot { left, right, top: area.top() + px(4.), bottom: row.top(), align: Align::Bottom, to_right: false },
        Spot { left, right, top: row.bottom() + px(4.), bottom: area.bottom(), align: Align::Top, to_right: false },
    ]
}

impl PlayerView {
    /// The playlist row under `pos`, whole (not only its top).
    fn playlist_row_bounds_at(&self, pos: gpui::Point<Pixels>) -> Option<Bounds<Pixels>> {
        self.playlist_row_bounds.borrow().iter().rev().find_map(|(_, row)| row.contains(&pos).then_some(*row))
    }

    /// The card's layer for the window `place` names, if anything is
    /// scrubbed or hovered there. Call it before the playlist is rendered
    /// (it clears and measures its rows again).
    pub(super) fn side_card(
        &mut self,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let t = self.theme;
        // The playlist's window shows it while the playlist is there.
        if (place == Place::PlaylistWindow) != self.playlist_detached() {
            return None;
        }
        let scrub_bitrate = self.playlist_bitrate_target(window, cx).and_then(|(request, fraction, row_top)| {
            self.playlist_bitrate.preview(&request).map(|preview| (preview, fraction, row_top))
        });
        let mode = super::playlist_thumbnails::PlaylistPreviews::mode(&self.settings);
        let static_side_row = if mode == PlaylistThumbnails::InlineSide
            && window.is_window_hovered()
            && self.playlist_pan.is_none()
            && self.drag.is_none()
        {
            self.playlist_item_at(window.mouse_position())
        } else {
            None
        };
        let side_thumbnails = mode.side();
        if !self.playlist_shown()
            || self.dialog.is_some()
            || self.menu.as_ref().is_some_and(|m| m.playlist_context)
            || self.editing_volume
            || cx.has_active_drag()
            || !(side_thumbnails || scrub_bitrate.is_some())
        {
            return None;
        }
        let audio = self.cache_badges.audio_hover.as_ref().filter(|_| side_thumbnails).and_then(|h| {
            if !h.bounds.contains(&window.mouse_position())
                || !self.playlist.items.iter().any(|it| {
                    it.id == h.entry.id()
                        && super::cache_badges::Entry::new(it, &self.settings).as_ref() == Some(&h.entry)
                })
            {
                return None;
            }
            let peaks = self.cache_badges.audio_peaks(&h.entry)?;
            Some((
                None,
                Some((peaks, h.duration, h.fraction)),
                format_time(h.duration * f64::from(h.fraction)),
                h.bounds.top(),
            ))
        });
        let side = audio
            .or_else(|| {
                if !side_thumbnails {
                    return None;
                }
                let h = self.playlist_previews.hover.as_ref()?;
                if !self.playlist.items.iter().any(|it| it.id == h.id) {
                    return None;
                }
                let time = h.duration * f64::from(h.fraction);
                let preview = self
                    .thumbnails
                    .scrub_playlist(&h.key.path, h.key.spec(), time)
                    .or_else(|| self.playlist_previews.scrub(&h.key, time).cloned())?;
                Some((Some(preview.clone()), None, format_time(preview.time), h.bounds.top()))
            })
            .or_else(|| {
                let (id, row_top) = static_side_row?;
                let item = self.playlist.items.iter().find(|item| item.id == id)?;
                let key = super::playlist_thumbnails::Key::new(item, &self.settings)?;
                let duration = item.duration?;
                let target = key.representative_time(&self.settings, duration, item.thumbnail_selection);
                let default = duration * crate::engine::thumbnails::representative_fraction(&key.path);
                let preview = self
                    .thumbnails
                    .for_playlist(&key.path, key.spec(), target)
                    .or_else(|| self.playlist_previews.cached_representative(&key, target, default))?;
                Some((Some(preview.clone()), None, format_time(preview.time), row_top))
            });
        // The hovered file's codecs and formats, under its picture.
        let hovered_path = scrub_bitrate
            .is_some()
            .then(|| self.playlist_bitrate_target(window, cx).map(|(r, _, _)| r.path().to_path_buf()))
            .flatten()
            .or_else(|| {
                let id = self
                    .cache_badges
                    .audio_hover
                    .as_ref()
                    .filter(|h| h.bounds.contains(&window.mouse_position()))
                    .map(|h| h.entry.id())
                    .or_else(|| self.playlist_previews.hover.as_ref().map(|h| h.id))
                    .or(static_side_row.map(|(id, _)| id))?;
                match &self.playlist.items.iter().find(|it| it.id == id)?.source {
                    crate::engine::MediaSource::File(p) => Some(p.clone()),
                    _ => None,
                }
            });
        let facts: Vec<String> = hovered_path
            .as_deref()
            .and_then(crate::engine::probe::cached_summary)
            .map(|(video, audio)| video.into_iter().chain(audio).collect())
            .unwrap_or_default();
        let row_top = scrub_bitrate.as_ref().map(|(_, _, y)| *y).or_else(|| side.as_ref().map(|s| s.3))?;
        let display = self.settings.playlist_side_display;
        // Where it may go, from bounds measured in this render's layout.
        let spots: Box<dyn Fn(Bounds<Pixels>) -> Vec<Spot>> = match place {
            Place::Picture => {
                let video_bounds = self.video_bounds.clone();
                let control_bounds = self.control_bounds.clone();
                let fullscreen_controls = window.is_fullscreen() && self.controls_visible();
                let viewport = f32::from(window.viewport_size().width);
                let playlist_overlay_width = if self.playlist_autohide() {
                    if self.collection_panel.open {
                        px(self.collection_region_width(viewport))
                    } else {
                        px(self.settings.playlist_width.clamp(120., (viewport - 120.).max(120.)))
                    }
                } else {
                    px(0.)
                };
                Box::new(move |area| {
                    let video = video_bounds.get();
                    let bottom = (if fullscreen_controls { control_bounds.get().top() } else { video.bottom() })
                        .min(area.bottom());
                    vec![Spot {
                        left: video.left().max(area.left()) + px(4.),
                        right: (video.right() - playlist_overlay_width).min(area.right()) - px(6.),
                        top: video.top().max(area.top()) + px(4.),
                        bottom,
                        align: Align::Row(row_top),
                        to_right: true,
                    }]
                })
            }
            Place::PlaylistWindow => {
                let playlist = self.playlist_bounds.get();
                let row = self.playlist_row_bounds_at(window.mouse_position()).unwrap_or_else(|| {
                    Bounds::new(point(playlist.left(), row_top), size(playlist.size.width, px(28.)))
                });
                Box::new(move |area| playlist_window_spots(area, playlist, row).to_vec())
            }
        };
        // Prepaint after the normal layout so the limit includes the actual
        // visualization height, including adaptive sizing and fullscreen.
        Some(
            deferred(
                canvas(
                    move |area, window, cx| {
                        // The card in `available` room, and whether it is whole there.
                        let card = |(available_width, available_height): (f32, f32)| {
                            let bitrate = scrub_bitrate.as_ref().filter(|(preview, _, _)| {
                                available_width >= 110. && available_height >= preview.height() + 6.
                            });
                            // Without its time line when the picture above has one.
                            let bitrate_height = bitrate
                                .map_or(0., |(preview, _, _)| preview.height() - side.as_ref().map_or(0., |_| 18.));
                            let mut whole = bitrate.is_some() == scrub_bitrate.is_some();
                            let image = side.as_ref().and_then(|(preview, audio, label, _)| {
                                let native = preview.as_ref().map(|p| (p.width, p.height));
                                let fitted = playlist_side_display_dimensions(
                                    display,
                                    native,
                                    (available_width, available_height - bitrate_height - facts.len() as f32 * 15.),
                                );
                                whole &= fitted.is_some()
                                    && fitted == playlist_side_display_dimensions(display, native, (1e6, 1e6));
                                let (width, height) = fitted?;
                                if width < 54. || height < 16. {
                                    return None;
                                }
                                let content = if let Some((peaks, duration, fraction)) = audio {
                                    audio_zoom_preview(peaks.clone(), *duration, *fraction, t.accent, width, height)
                                } else {
                                    preview.as_ref()?.element(width, height)
                                };
                                Some((content, label.clone(), width, height))
                            });
                            if image.is_none() && bitrate.is_none() {
                                return None;
                            }
                            let bitrate_time = image.is_none();
                            let bitrate_height = bitrate
                                .map_or(0., |(preview, _, _)| preview.height() - if bitrate_time { 0. } else { 18. });
                            let image_width = image.as_ref().map_or(0., |(_, _, width, _)| width + 6.);
                            let bitrate_width = bitrate.map_or(0., |_| available_width.min(246.));
                            // Room for the facts' longest line (about 6 px a character).
                            let facts_width =
                                facts.iter().map(|l| l.chars().count() as f32 * 6.2 + 12.).fold(0., f32::max);
                            let width = px(image_width.max(bitrate_width).max(facts_width.min(available_width)));
                            let facts_height = facts.len() as f32 * 15.;
                            let height =
                                px(6. + bitrate_height + facts_height + image.as_ref().map_or(0., |(_, _, _, h)| *h));
                            let mut card = div()
                                .w(width)
                                .h(height)
                                .flex()
                                .flex_col()
                                .items_center()
                                .p(px(3.))
                                .rounded(px(5.))
                                .bg(Hsla { a: 1.0, ..t.popup })
                                .shadow_md();
                            // The time over the picture's bottom right corner.
                            if let Some((content, label, w, h)) = image {
                                card = card.child(
                                    div().relative().flex_none().w(px(w)).h(px(h)).child(content).child(
                                        div()
                                            .absolute()
                                            .right(px(3.))
                                            .bottom(px(3.))
                                            .px(px(4.))
                                            .rounded(px(3.))
                                            .bg(gpui::hsla(0., 0., 0., 0.6))
                                            .text_size(px(11.))
                                            .text_color(gpui::white())
                                            .child(label),
                                    ),
                                );
                            }
                            for line in &facts {
                                card = card.child(
                                    div()
                                        .h(px(15.))
                                        .w_full()
                                        .flex_none()
                                        .truncate()
                                        .text_center()
                                        .text_size(px(11.))
                                        .text_color(t.text_dim)
                                        .child(line.clone()),
                                );
                            }
                            if let Some((preview, fraction, _)) = bitrate {
                                card = card.child(preview.element(*fraction, bitrate_time, t));
                            }
                            Some((card, width, height, whole))
                        };
                        // The first spot it fits whole, else the one with the largest card.
                        let mut best: Option<(gpui::Div, Pixels, Pixels, Spot)> = None;
                        for spot in spots(area) {
                            let (available_width, available_height) = spot.available();
                            if available_width <= 0. || available_height <= 0. {
                                continue;
                            }
                            let Some((element, width, height, whole)) = card(spot.available()) else { continue };
                            if whole {
                                best = Some((element, width, height, spot));
                                break;
                            }
                            if best.as_ref().is_none_or(|(_, w, h, _)| {
                                f32::from(*w) * f32::from(*h) < f32::from(width) * f32::from(height)
                            }) {
                                best = Some((element, width, height, spot));
                            }
                        }
                        let (card, width, height, spot) = best?;
                        let mut element = card.into_any_element();
                        element.prepaint_as_root(
                            spot.origin(width, height),
                            size(gpui::AvailableSpace::Definite(width), gpui::AvailableSpace::Definite(height)),
                            window,
                            cx,
                        );
                        Some(element)
                    },
                    |_, element, window, cx| {
                        if let Some(mut element) = element {
                            element.paint(window, cx);
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .with_priority(5)
            .into_any_element(),
        )
    }

    /// Whether `window` is the player's while the playlist has a window of
    /// its own: the pointer over the playlist is not this window's to read.
    pub(super) fn playlist_elsewhere(&self, window: &Window) -> bool {
        self.playlist_detached() && window.window_handle().window_id() == self.windows.main.window_id()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn playlist_window_tries_beside_then_above_then_below() {
        let area = rect(0., 0., 600., 800.);
        let playlist = rect(300., 0., 300., 800.);
        let row = rect(300., 400., 300., 28.);
        let [beside, above, below] = playlist_window_spots(area, playlist, row);
        // Beside: the collection panel's width, level with the row.
        assert_eq!(beside.available().0, 290.);
        assert_eq!(beside.origin(px(200.), px(100.)), point(px(94.), px(400.)));
        // Above: ending over the row, at the window's left edge.
        assert_eq!(above.origin(px(200.), px(100.)), point(px(4.), px(296.)));
        // Below: starting under it.
        assert_eq!(below.origin(px(200.), px(100.)), point(px(4.), px(432.)));
    }

    #[test]
    fn a_row_near_the_bottom_keeps_the_card_inside() {
        let spot =
            playlist_window_spots(rect(0., 0., 600., 500.), rect(300., 0., 300., 500.), rect(300., 480., 300., 20.))[0];
        assert_eq!(spot.origin(px(200.), px(100.)).y, px(396.));
    }
}
