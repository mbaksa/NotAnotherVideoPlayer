//! The subtitles on screen, made into pictures for a screenshot
//! (`ShotOverlay`), placed as fractions of the picture: the engine draws
//! them over the picture it saves, whatever its size.

use super::subtitle_bitmap;
use super::subtitle_fonts;
use super::subtitle_style;
use crate::engine::{OverlayItem, ShotOverlay, SubContent};
use crate::settings::SubStyle;
use crate::ui::player::PlayerView;
use gpui::Context;
use std::sync::Arc;

/// The tallest the subtitles are drawn for (a screenshot larger than that
/// gets them enlarged a little).
const MAX_HEIGHT: f32 = 4320.0;

impl PlayerView {
    /// The subtitles shown now, as on screen: their size relative to the
    /// picture, the same font, style and distance from its bottom. Ones the
    /// screen shows below the picture (in a black bar) go inside it. `None`
    /// when none show.
    pub(in crate::ui) fn screenshot_overlay(&mut self, cx: &mut Context<Self>) -> Option<Arc<ShotOverlay>> {
        let dvd_nav = self.player.with_state(|s| s.dvd.is_some());
        if !(self.subs_visible() || dvd_nav) || !self.player.is_active() {
            return None;
        }
        let mut subs = Vec::new();
        self.player.subtitles_at(self.player.position() - self.sub_delay, &mut subs);
        if subs.is_empty() {
            return None;
        }
        let shape = self.frame_shape as f32;
        let rect = super::video_rect(self.video_bounds.get(), self.frame_shape, self.aspect, self.picture_zoom());
        let shown_h = f32::from(rect.size.height);
        if shape <= 0.0 || shown_h <= 0.0 {
            return None;
        }
        // Drawn at about the video's own height.
        let (vw, vh) =
            self.player.with_state(|s| s.video.as_ref().map(|v| (v.width as f32, v.height as f32))).unwrap_or((0., 0.));
        let long = vw.max(vh).max(shown_h);
        let h = (if shape >= 1.0 { long / shape } else { long }).clamp(100.0, MAX_HEIGHT);
        let w = h * shape;
        let mut items = Vec::new();
        let canvas = self.player.subtitle_canvas();
        let mut lines: Vec<String> = Vec::new();
        for ev in &subs {
            match &ev.content {
                SubContent::Text(t) => {
                    lines.extend(t.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned));
                }
                // Placed on their canvas, which covers the picture.
                SubContent::Bitmap(bitmaps) => {
                    for b in bitmaps.iter() {
                        let (cw, ch) = if b.canvas_w > 0 {
                            (b.canvas_w, b.canvas_h)
                        } else if canvas.0 > 0 {
                            canvas
                        } else {
                            (vw as u32, vh as u32)
                        };
                        if cw == 0 || ch == 0 {
                            continue;
                        }
                        let mut rgba = b.bgra.clone();
                        for px in rgba.as_chunks_mut::<4>().0 {
                            px.swap(0, 2);
                        }
                        items.push(OverlayItem {
                            x: b.x as f32 / cw as f32,
                            y: b.y as f32 / ch as f32,
                            w: b.w as f32 / cw as f32,
                            h: b.h as f32 / ch as f32,
                            width: b.w,
                            height: b.h,
                            rgba,
                        });
                    }
                }
            }
        }
        if !lines.is_empty() {
            self.text_overlay(&lines, (w, h), shown_h, &mut items, cx);
        }
        (!items.is_empty()).then(|| Arc::new(ShotOverlay { items }))
    }

    /// Text lines laid out as `text_subtitles` lays them out on screen, for
    /// a picture of `size`, the screen's picture being `shown_h` high.
    fn text_overlay(
        &mut self,
        lines: &[String],
        (w, h): (f32, f32),
        shown_h: f32,
        items: &mut Vec<OverlayItem>,
        cx: &mut Context<Self>,
    ) {
        // The size on screen, relative to the picture.
        let k = h / shown_h.max(100.0);
        let font = subtitle_style::font_size(shown_h, self.settings.sub_scale) * k;
        let line_height = subtitle_style::line_height(font);
        let distance = h * self.settings.sub_margin;
        let style = self.settings.sub_style;
        let weight = self.settings.sub_font_weight.clamp(100, 900);
        let family = subtitle_fonts::resolve_family(&self.settings.sub_font_family, cx);
        let outline = style == SubStyle::Outline;
        let gap =
            font * if outline { subtitle_style::OUTLINE_LINE_GAP_FACTOR } else { subtitle_style::LINE_GAP_FACTOR };
        let pad = subtitle_bitmap::padding(font, 1.0) as f32;
        // Each line's picture and the height of its row.
        let mut rows = Vec::new();
        for line in lines {
            let Some((rgba, iw, ih)) = subtitle_bitmap::render_line_rgba(line, &family, weight, font, w * 0.9, outline)
            else {
                continue;
            };
            if outline {
                let row = (ih as f32 - 2.0 * pad).max(line_height);
                rows.push((rgba, iw, ih, row));
            } else {
                let (boxed, bw, bh) = boxed(&rgba, iw, ih, font, pad);
                rows.push((boxed, bw, bh, bh as f32));
            }
        }
        // From the bottom up.
        let mut bottom = h - distance;
        for (rgba, iw, ih, row) in rows.into_iter().rev() {
            let top = bottom - row;
            // An outlined line's picture reaches its padding above its row.
            let y = if outline { top - pad } else { top };
            let x = (w - iw as f32) / 2.0;
            items.push(OverlayItem {
                x: x / w,
                y: y / h,
                w: iw as f32 / w,
                h: ih as f32 / h,
                width: iw,
                height: ih,
                rgba,
            });
            bottom = top - gap;
        }
    }
}

/// A line of white text (with its padding around it) on the dark rounded box
/// the Box style draws, padded as on screen.
fn boxed(text: &[u8], tw: u32, th: u32, font: f32, pad: f32) -> (Vec<u8>, u32, u32) {
    // The text picture's own padding stands for part of the box's.
    let px = (font * subtitle_style::BOX_HORIZONTAL_PADDING_FACTOR - pad).max(0.0).round() as u32;
    let line = subtitle_style::line_height(font);
    let inner_h = line + 2.0 * font * subtitle_style::BOX_VERTICAL_PADDING_FACTOR;
    let (bw, bh) = (tw + 2 * px, (inner_h.round() as u32).max(th.saturating_sub(2 * pad as u32)).max(1));
    let radius = (font / 12.0).max(2.0);
    let mut out = vec![0u8; (bw * bh * 4) as usize];
    for y in 0..bh {
        for x in 0..bw {
            // The box: black at 0xb0, its corners rounded.
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let cx = fx.clamp(radius, bw as f32 - radius);
            let cy = fy.clamp(radius, bh as f32 - radius);
            let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let box_a = (radius + 0.5 - d).clamp(0.0, 1.0) * (0xb0 as f32 / 255.0);
            // The text, centred in it.
            let tx = x as i32 - px as i32;
            let ty = y as i32 - (bh as i32 - th as i32) / 2;
            let ta = if tx >= 0 && ty >= 0 && (tx as u32) < tw && (ty as u32) < th {
                text[((ty as u32 * tw + tx as u32) * 4 + 3) as usize] as f32 / 255.0
            } else {
                0.0
            };
            let a = ta + box_a * (1.0 - ta);
            let i = ((y * bw + x) * 4) as usize;
            let v = if a > 0.0 { (ta / a * 255.0).round() as u8 } else { 0 };
            out[i..i + 3].fill(v);
            out[i + 3] = (a * 255.0).round() as u8;
        }
    }
    (out, bw, bh)
}
