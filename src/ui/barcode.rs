//! Timeline visualizations derived from cached BGRA samples, not full video analysis.
use super::player::PlayerView;
use super::theme::Theme;
use crate::engine::thumbnails::Thumbnail;
use crate::engine::thumbnails::barcode_cache::{Analysis, Barcode, Sample, brightness};
use crate::engine::thumbnails::tone::ToneBands;
use crate::settings::TimelineVisualization as Mode;
use gpui::{AnyElement, Bounds, canvas, div, fill, point, prelude::*, px, rgb, size};
use image::{Rgba, RgbaImage};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) const WIDTH: u32 = 480;
const HEIGHT: u32 = 32;

/// Stable cache IDs, independent of enum order and user-facing labels.
pub(super) fn cache_key(
    mode: Mode,
    samples: u64,
    duration: f64,
) -> Option<crate::engine::thumbnails::barcode_cache::Key> {
    let (id, height) = match mode {
        Mode::BarcodeAverage => (1, 1),
        Mode::BarcodeCompressed => (2, HEIGHT),
        Mode::Luma => (3, 1),
        Mode::LumaRange => (4, HEIGHT),
        Mode::Saturation => (5, 1),
        Mode::DominantColors => (6, HEIGHT),
        Mode::VisualComplexity => (7, 1),
        Mode::FrameDifference => (8, 1),
        Mode::ToneColors => (9, HEIGHT),
        // 10: fixed bands; 12: the frame's own thirds only; 13: any colour.
        Mode::OrangeTeal => (14, 1),
        Mode::ColorCast => (11, 1),
        Mode::ColorContrast => (15, 2),
        _ => return None,
    };
    Some(crate::engine::thumbnails::barcode_cache::Key::new(samples, duration, id, WIDTH, height))
}

fn luma(p: &Rgba<u8>) -> u8 {
    brightness([p[2], p[1], p[0]])
}

fn gray(v: u8) -> Rgba<u8> {
    Rgba([v, v, v, 255])
}

fn mean(pixels: impl Iterator<Item = Rgba<u8>>) -> Rgba<u8> {
    let mut sum = [0u64; 3];
    let mut n = 0u64;
    for p in pixels {
        for c in 0..3 {
            sum[c] += u64::from(p[c]);
        }
        n += 1;
    }
    Rgba([(sum[0] / n.max(1)) as u8, (sum[1] / n.max(1)) as u8, (sum[2] / n.max(1)) as u8, 255])
}

fn percentile(hist: &[u32; 256], n: u32, percent: u32) -> u8 {
    let rank = (n.saturating_sub(1) * percent) / 100;
    let mut sum = 0;
    for (i, count) in hist.iter().enumerate() {
        sum += count;
        if sum > rank {
            return i as u8;
        }
    }
    0
}

pub(super) fn column(mode: Mode, image: &RgbaImage, previous: Option<&RgbaImage>) -> RgbaImage {
    let height = match mode {
        Mode::BarcodeCompressed | Mode::LumaRange | Mode::DominantColors | Mode::ToneColors => HEIGHT,
        Mode::ColorContrast => 2,
        _ => 1,
    };
    let mut out = RgbaImage::new(1, height);
    let n = image.width() * image.height();
    if n == 0 {
        return out;
    }
    match mode {
        Mode::BarcodeAverage => out.put_pixel(0, 0, mean(image.pixels().copied())),
        Mode::BarcodeCompressed => {
            return image::imageops::resize(image, 1, HEIGHT, image::imageops::FilterType::Triangle);
        }
        Mode::Luma => {
            let sum: u64 = image.pixels().map(|p| u64::from(luma(p))).sum();
            out.put_pixel(0, 0, gray((sum / u64::from(n)) as u8));
        }
        Mode::LumaRange => {
            let mut hist = [0u32; 256];
            for p in image.pixels() {
                hist[luma(p) as usize] += 1;
            }
            let lo = percentile(&hist, n, 5);
            let mid = percentile(&hist, n, 50);
            let hi = percentile(&hist, n, 95);
            for y in 0..HEIGHT {
                let level = ((HEIGHT - 1 - y) * 255 / (HEIGHT - 1)) as u8;
                let value = if level.abs_diff(mid) <= 4 {
                    255
                } else if level >= lo && level <= hi {
                    145
                } else {
                    20
                };
                out.put_pixel(0, y, gray(value));
            }
        }
        Mode::Saturation => {
            let sum: u64 = image
                .pixels()
                .map(|p| {
                    let max = p[0].max(p[1]).max(p[2]);
                    let min = p[0].min(p[1]).min(p[2]);
                    if max == 0 { 0 } else { 255 * u64::from(max - min) / u64::from(max) }
                })
                .sum();
            out.put_pixel(0, 0, gray((sum / u64::from(n)) as u8));
        }
        Mode::DominantColors => {
            // Quantized RGB histogram; use actual mean of each populated bucket.
            let mut buckets = [(0u64, [0u64; 3]); 512];
            for p in image.pixels() {
                let i = ((p[0] as usize >> 5) << 6) | ((p[1] as usize >> 5) << 3) | (p[2] as usize >> 5);
                buckets[i].0 += 1;
                for (sum, value) in buckets[i].1.iter_mut().zip(p.0) {
                    *sum += u64::from(value);
                }
            }
            buckets.sort_unstable_by_key(|b| std::cmp::Reverse(b.0));
            let top = &buckets[..4];
            let total: u64 = top.iter().map(|b| b.0).sum();
            for y in 0..HEIGHT {
                let target = u64::from(y) * total / u64::from(HEIGHT);
                let mut sum = 0;
                for (count, colors) in top {
                    sum += count;
                    if sum > target {
                        out.put_pixel(
                            0,
                            y,
                            Rgba([
                                (colors[0] / *count) as u8,
                                (colors[1] / *count) as u8,
                                (colors[2] / *count) as u8,
                                255,
                            ]),
                        );
                        break;
                    }
                }
            }
        }
        Mode::VisualComplexity => {
            let small = image::imageops::resize(image, 64, 36, image::imageops::FilterType::Triangle);
            let mut sum = 0u64;
            for y in 0..35 {
                for x in 0..63 {
                    let v = luma(small.get_pixel(x, y));
                    sum += u64::from(v.abs_diff(luma(small.get_pixel(x + 1, y))))
                        + u64::from(v.abs_diff(luma(small.get_pixel(x, y + 1))));
                }
            }
            out.put_pixel(0, 0, gray((sum * 4 / (35 * 63 * 2)).min(255) as u8));
        }
        Mode::FrameDifference => {
            let value = previous.map_or(0, |prev| {
                let a = image::imageops::resize(prev, 32, 18, image::imageops::FilterType::Triangle);
                let b = image::imageops::resize(image, 32, 18, image::imageops::FilterType::Triangle);
                let sum: u64 = a
                    .pixels()
                    .zip(b.pixels())
                    .map(|(a, b)| (0..3).map(|c| u64::from(a[c].abs_diff(b[c]))).sum::<u64>())
                    .sum();
                (sum / (32 * 18 * 3)) as u8
            });
            out.put_pixel(0, 0, gray(value));
        }
        Mode::ToneColors | Mode::OrangeTeal | Mode::ColorCast | Mode::ColorContrast => {
            // Samples are BGRA.
            let mut bands = ToneBands::default();
            for p in image.pixels() {
                bands.add([p[2], p[1], p[0]]);
            }
            let bgra = |[r, g, b]: [u8; 3]| Rgba([b, g, r, 255]);
            match mode {
                Mode::ToneColors => {
                    for (y, row) in bands.rows(HEIGHT as usize).into_iter().enumerate() {
                        out.put_pixel(0, y as u32, row.map_or(Rgba([0, 0, 0, 0]), bgra));
                    }
                }
                Mode::OrangeTeal => out.put_pixel(0, 0, gray(bands.orange_teal())),
                Mode::ColorContrast => {
                    for (y, color) in bands.contrast().into_iter().enumerate() {
                        out.put_pixel(0, y as u32, bgra(color));
                    }
                }
                _ => out.put_pixel(0, 0, bgra(bands.cast())),
            }
        }
        Mode::None | Mode::Filmstrip | Mode::Waveform | Mode::FilmstripWaveform | Mode::Bitrate => {}
    }
    out
}

/// Keep only analysis columns and, for frame difference, the previous frame.
pub(super) fn build_incremental(
    mode: Mode,
    samples: impl Iterator<Item = Thumbnail>,
    duration: f64,
    stop: &AtomicBool,
) -> Option<Barcode> {
    build_incremental_checked(mode, samples.map(Ok), duration, stop)
}

pub(super) fn build_incremental_checked(
    mode: Mode,
    samples: impl Iterator<Item = anyhow::Result<Thumbnail>>,
    duration: f64,
    stop: &AtomicBool,
) -> Option<Barcode> {
    let mut columns = Vec::new();
    let mut previous = None;
    for sample in samples {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let sample = sample.ok()?;
        columns.push((sample.time, column(mode, &sample.image, previous.as_ref())));
        if mode == Mode::FrameDifference {
            previous = Some(sample.image);
        }
    }
    let height = columns.first().map_or(1, |(_, image)| image.height());
    let mut out = RgbaImage::new(WIDTH, height);
    for x in 0..WIDTH {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let time = duration * (f64::from(x) + 0.5) / f64::from(WIDTH);
        if let Some((_, image)) = columns.iter().min_by(|(a, _), (b, _)| (a - time).abs().total_cmp(&(b - time).abs()))
        {
            for y in 0..height {
                out.put_pixel(x, y, *image.get_pixel(0, y));
            }
        }
    }
    let samples = columns
        .iter()
        .enumerate()
        .map(|(index, (time, column))| {
            let [b, g, r, _] = column.get_pixel(0, 0).0;
            Sample::from_pixel(mode, *time, [r, g, b], index != 0)
        })
        .collect();
    Some(Barcode { image: out, analysis: Some(Analysis::new(samples)) })
}

#[cfg(test)]
fn build(mode: Mode, thumbnails: &[Thumbnail], duration: f64) -> RgbaImage {
    build_incremental(
        mode,
        thumbnails.iter().map(|t| Thumbnail { time: t.time, image: t.image.clone() }),
        duration,
        &AtomicBool::new(false),
    )
    .unwrap()
    .image
}

/// Scale the display raster without mixing neighboring analysis samples.
pub(super) fn display_raster(image: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    image::imageops::resize(image, width, height, image::imageops::FilterType::Nearest)
}

// Keep the peak and its color together when several cache columns share a bar.
/// How many columns of data each bar of a one-row visualization takes: a
/// power of two, the smallest giving bars at least `min_pitch` wide across
/// `width`. Each bar keeps its stretch of the data while the width changes
/// (bars only grow or shrink), and where the grouping has to change, pairs
/// of bars become one (or one two), rather than every bar taking another
/// stretch at each few pixels.
pub(super) fn span_for(columns: usize, width: f32, min_pitch: f32) -> usize {
    let mut span = 1usize;
    while span < columns && columns as f32 / span as f32 * min_pitch > width {
        span *= 2;
    }
    span
}

/// The ranges of columns, one per bar, `span` columns each.
pub(super) fn bars_of(columns: usize, span: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
    let span = span.max(1);
    (0..columns.div_ceil(span)).map(move |i| i * span..((i + 1) * span).min(columns))
}

#[cfg(test)]
fn stable_bars(columns: usize, width: f32, min_pitch: f32) -> impl Iterator<Item = std::ops::Range<usize>> {
    bars_of(columns, span_for(columns, width, min_pitch))
}

/// The grouping of a bar view, decided before it paints (from the width it
/// last painted at), so that where it changes the old bars fade out over
/// the new ones in the same frame.
#[derive(Default)]
pub(super) struct BarSpan {
    width: Option<f32>,
    span: Option<usize>,
    /// The grouping before the last change, and since when it fades out.
    fading: Option<(usize, std::time::Instant)>,
}

pub(super) type SharedBarSpan = std::rc::Rc<std::cell::RefCell<BarSpan>>;

/// The old bars fading out over the new ones.
const BAR_FADE: std::time::Duration = std::time::Duration::from_millis(180);

impl BarSpan {
    /// Records the width painted. True when it changed (paint again).
    pub(super) fn measure(&mut self, width: f32) -> bool {
        let changed = self.width != Some(width);
        self.width = Some(width);
        changed
    }

    /// The grouping for `columns` at the width last painted.
    pub(super) fn span(&mut self, columns: usize, min_pitch: f32) -> Option<usize> {
        let width = self.width.filter(|w| *w > 0.0)?;
        let span = span_for(columns, width, min_pitch);
        if let Some(old) = self.span
            && old != span
        {
            self.fading = Some((old, std::time::Instant::now()));
        }
        self.span = Some(span);
        Some(span)
    }

    /// The grouping fading out, and its opacity, while it does.
    pub(super) fn fading(&mut self) -> Option<(usize, f32)> {
        let (span, since) = self.fading?;
        let t = since.elapsed().as_secs_f32() / BAR_FADE.as_secs_f32();
        if t >= 1.0 {
            self.fading = None;
            return None;
        }
        Some((span, 1.0 - t))
    }
}

#[cfg(test)]
/// The brightest sample of `columns`, if any is set.
fn bar_sample(image: &RgbaImage, columns: std::ops::Range<usize>) -> Option<(u8, Rgba<u8>)> {
    bar_sample_by(image, columns, luma)
}

/// The sample of `columns` with the highest `level`, if any is set.
fn bar_sample_by(
    image: &RgbaImage,
    columns: std::ops::Range<usize>,
    level: fn(&Rgba<u8>) -> u8,
) -> Option<(u8, Rgba<u8>)> {
    columns
        .map(|column| *image.get_pixel(column as u32, 0))
        .filter(|pixel| pixel[3] != 0)
        .map(|pixel| (level(&pixel), pixel))
        .max_by_key(|(level, _)| *level)
}

/// The rows of a barcode drawn as bars: its colour contrast's two colours,
/// or the one value of the others.
pub(super) fn bar_rows(mode: Mode) -> u32 {
    if mode == Mode::ColorContrast { 2 } else { 1 }
}

/// How far apart a colour contrast's two colours are.
fn contrast_level(image: &RgbaImage, column: usize) -> Option<(u8, [Rgba<u8>; 2])> {
    let (warm, cool) = (*image.get_pixel(column as u32, 0), *image.get_pixel(column as u32, 1));
    (warm[3] != 0).then(|| ((0..3).map(|c| warm[c].abs_diff(cool[c])).max().unwrap_or(0), [warm, cool]))
}

/// How far a colour is from grey.
fn chroma(p: &Rgba<u8>) -> u8 {
    p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])
}

/// Bars in the sample's colour, and how high (a colour cast: how far from
/// grey; others: how bright).
fn bar_style(mode: Mode) -> (bool, fn(&Rgba<u8>) -> u8) {
    match mode {
        Mode::ColorCast => (true, chroma),
        Mode::BarcodeAverage => (true, luma),
        _ => (false, luma),
    }
}

fn paint_bars(
    window: &mut gpui::Window,
    bounds: Bounds<gpui::Pixels>,
    image: &RgbaImage,
    span: usize,
    mode: Mode,
    theme: Theme,
) {
    if mode == Mode::ColorContrast {
        return paint_contrast_bars(window, bounds, image, span);
    }
    let (keep_color, level) = bar_style(mode);
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let columns = image.width() as usize;
    let per_column = width / columns as f32;
    let samples: Vec<_> =
        bars_of(columns, span).map(|range| (range.clone(), bar_sample_by(image, range, level))).collect();
    let peak = samples.iter().filter_map(|(_, s)| s.as_ref()).map(|(level, _)| *level).max().unwrap_or(0).max(1);
    for (range, sample) in samples {
        let Some((level, Rgba([blue, green, red, alpha]))) = sample else { continue };
        // Bars of a barcode being made fade in.
        let alpha = f32::from(alpha) / 255.0;
        if level == 0 {
            continue;
        }
        // Where its stretch of the data lies, so it stays with it.
        let pitch = range.len() as f32 * per_column;
        let bar_width = (pitch - 1.).max(pitch * 0.5);
        let bar_height = (height * f32::from(level) / f32::from(peak)).max(1.0).min(height);
        let origin = point(
            bounds.left() + px(range.start as f32 * per_column + (pitch - bar_width) / 2.),
            bounds.bottom() - px(bar_height),
        );
        let color: gpui::Hsla = if keep_color {
            rgb((u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue)).into()
        } else {
            theme.accent
        };
        window.paint_quad(fill(Bounds::new(origin, size(px(bar_width), px(bar_height))), color.opacity(alpha)));
        if keep_color {
            // A small cap keeps dark sample colors visible against the plot.
            window.paint_quad(fill(
                Bounds::new(origin, size(px(bar_width), px(bar_height.min(1.0)))),
                theme.text_dim.opacity(0.55 * alpha),
            ));
        }
    }
}

/// Colour contrast as bars: as high as its two colours are apart, the warmer
/// one above the cooler one.
fn paint_contrast_bars(window: &mut gpui::Window, bounds: Bounds<gpui::Pixels>, image: &RgbaImage, span: usize) {
    if image.height() < 2 {
        return;
    }
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let columns = image.width() as usize;
    let per_column = width / columns as f32;
    let samples: Vec<_> = bars_of(columns, span)
        .map(|range| {
            let strongest = range.clone().filter_map(|c| contrast_level(image, c)).max_by_key(|(level, _)| *level);
            (range, strongest)
        })
        .collect();
    let peak = samples.iter().filter_map(|(_, s)| s.as_ref()).map(|(level, _)| *level).max().unwrap_or(0).max(1);
    let color = |p: Rgba<u8>| -> gpui::Hsla {
        let alpha = f32::from(p[3]) / 255.0;
        gpui::Hsla::from(rgb((u32::from(p[2]) << 16) | (u32::from(p[1]) << 8) | u32::from(p[0]))).opacity(alpha)
    };
    for (range, sample) in samples {
        let Some((level, [warm, cool])) = sample else { continue };
        if level == 0 {
            continue;
        }
        let pitch = range.len() as f32 * per_column;
        let bar_width = (pitch - 1.).max(pitch * 0.5);
        let bar_height = (height * f32::from(level) / f32::from(peak)).max(1.0).min(height);
        let left = bounds.left() + px(range.start as f32 * per_column + (pitch - bar_width) / 2.);
        let top = bounds.bottom() - px(bar_height);
        let half = bar_height / 2.;
        window.paint_quad(fill(Bounds::new(point(left, top), size(px(bar_width), px(half))), color(warm)));
        window.paint_quad(fill(
            Bounds::new(point(left, top + px(half)), size(px(bar_width), px(bar_height - half))),
            color(cool),
        ));
    }
}

pub(super) fn bar_graph(
    barcode: Arc<Barcode>,
    height: f32,
    mode: Mode,
    theme: Theme,
    grouping: &SharedBarSpan,
) -> AnyElement {
    let columns = barcode.image.width() as usize;
    let (span, fading) = {
        let mut grouping = grouping.borrow_mut();
        (grouping.span(columns, 5.0), grouping.fading())
    };
    let measure = grouping.clone();
    let old = barcode.clone();
    // Both fade: wider bars would hide the narrower ones fading out on top.
    let new_opacity = fading.map_or(1.0, |(_, o)| 1.0 - o);
    div()
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(height))
        .bg(theme.surface)
        .child(
            div().absolute().top_0().left_0().size_full().opacity(new_opacity).child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let width = f32::from(bounds.size.width);
                        if measure.borrow_mut().measure(width) {
                            window.request_animation_frame();
                        }
                        if width <= 0.0 || bounds.size.height <= px(0.) || columns == 0 {
                            return;
                        }
                        let span = span.unwrap_or_else(|| span_for(columns, width, 5.0));
                        paint_bars(window, bounds, &barcode.image, span, mode, theme);
                    },
                )
                .size_full(),
            ),
        )
        .when_some(fading, |d, (span, opacity)| {
            d.child(
                div().absolute().top_0().left_0().size_full().opacity(opacity).child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            if columns > 0 {
                                paint_bars(window, bounds, &old.image, span, mode, theme);
                            }
                            window.request_animation_frame();
                        },
                    )
                    .size_full(),
                ),
            )
        })
        .into_any_element()
}

impl PlayerView {
    pub(super) fn barcode_statistics_generation_target(
        &self,
        mode: Mode,
    ) -> Option<(std::path::PathBuf, Option<usize>)> {
        self.player.with_state(|state| {
            use crate::engine::{MediaSource, TrackId};
            if !crate::settings::BarcodeImportRules::MODES.contains(&mode)
                || !self.thumbnails.can_regenerate(state, &self.settings)
                || self
                    .thumbnails
                    .current_barcode(mode, state, &self.settings)
                    .is_some_and(|(barcode, _)| barcode.analysis.is_some())
            {
                return None;
            }
            let (Some(MediaSource::File(path)), Some(TrackId::Stream(stream))) = (&state.source, state.selected.video)
            else {
                return None;
            };
            Some((path.clone(), Some(stream)))
        })
    }

    pub(super) fn barcode_statistics_body(&self, mode: Mode) -> AnyElement {
        let body = div().p_4().flex().flex_col().gap_2();
        if !crate::settings::BarcodeImportRules::MODES.contains(&mode) {
            return body
                .child("Choose a video barcode in Timeline Settings to view its statistics.")
                .into_any_element();
        }
        let body = body.child(mode.label());
        let Some((barcode, source)) =
            self.player.with_state(|state| self.thumbnails.current_barcode(mode, state, &self.settings))
        else {
            return body
                .child("Barcode data will appear here when the selected timeline barcode is ready.")
                .into_any_element();
        };
        let body = body.child(div().text_color(self.theme.text_dim).child(if source {
            "Source frames"
        } else {
            "Filmstrip thumbnails"
        }));
        let Some(analysis) = &barcode.analysis else {
            return body
                .child("This saved barcode predates sample statistics. Generate from source to measure its samples.")
                .into_any_element();
        };
        let row = |label: &'static str, value: String| div().flex().justify_between().gap_2().child(label).child(value);
        let body = body.child(row("Analyzed frames", analysis.samples.len().to_string()));
        if !mode.is_single_row_barcode() {
            return body.child("Scalar statistics are available for single-row barcodes.").into_any_element();
        }
        let Some(stats) = &analysis.statistics else {
            return body.child("A frame-difference value needs two comparable frames.").into_any_element();
        };
        let scale = if mode == Mode::BarcodeAverage {
            "Sample color brightness · 0–255"
        } else {
            "Analysis value · 0–255"
        };
        body.child(div().text_color(self.theme.text_dim).child(scale))
            .child(row("Measured values", stats.count.to_string()))
            .child(row("Minimum", stats.min.to_string()))
            .child(row("Maximum", stats.max.to_string()))
            .child(row("Mean", format!("{:.2}", stats.mean)))
            .child(row("Median", format!("{:.2}", stats.median)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incremental_barcode_matches_batch_columns_and_cancels() {
        let samples = [
            Thumbnail { time: 0.0, image: RgbaImage::from_pixel(2, 2, Rgba([10, 20, 30, 255])) },
            Thumbnail { time: 0.2, image: RgbaImage::from_pixel(2, 2, Rgba([90, 50, 20, 255])) },
            Thumbnail { time: 1.0, image: RgbaImage::from_pixel(2, 2, gray(200)) },
        ];
        for mode in [
            Mode::BarcodeAverage,
            Mode::BarcodeCompressed,
            Mode::Luma,
            Mode::LumaRange,
            Mode::Saturation,
            Mode::DominantColors,
            Mode::VisualComplexity,
            Mode::FrameDifference,
        ] {
            let columns: Vec<_> = samples
                .iter()
                .enumerate()
                .map(|(i, t)| column(mode, &t.image, i.checked_sub(1).map(|p| &samples[p].image)))
                .collect();
            let expected = RgbaImage::from_fn(WIDTH, columns[0].height(), |x, y| {
                let time = (f64::from(x) + 0.5) / f64::from(WIDTH);
                let (index, _) = samples
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| (a.time - time).abs().total_cmp(&(b.time - time).abs()))
                    .unwrap();
                *columns[index].get_pixel(0, y)
            });
            assert_eq!(build(mode, &samples, 1.0), expected);
            let stop = AtomicBool::new(false);
            let checked = samples.iter().map(|t| Ok(Thumbnail { time: t.time, image: t.image.clone() }));
            let actual = build_incremental_checked(mode, checked, 1.0, &stop).unwrap();
            assert_eq!(actual.image, expected);
            assert_eq!(actual.analysis.unwrap().samples.len(), samples.len());
            let broken = std::iter::once(Err(anyhow::anyhow!("bad JPEG")));
            assert!(build_incremental_checked(mode, broken, 1.0, &stop).is_none());
        }
        let stop = AtomicBool::new(true);
        assert!(build_incremental(Mode::Luma, std::iter::empty(), 1.0, &stop).is_none());
    }

    #[test]
    fn display_raster_preserves_sample_colors() {
        let colors = [Rgba([10, 20, 30, 255]), Rgba([200, 150, 100, 255])];
        let source = RgbaImage::from_fn(2, 1, |x, _| colors[x as usize]);
        let scaled = display_raster(&source, 7, 5);
        assert_eq!(scaled.dimensions(), (7, 5));
        assert_eq!(*scaled.get_pixel(0, 0), colors[0]);
        assert_eq!(*scaled.get_pixel(6, 4), colors[1]);
        assert!(scaled.pixels().all(|p| colors.contains(p)));
        let vertical = RgbaImage::from_fn(1, 2, |_, y| colors[y as usize]);
        let scaled = display_raster(&vertical, 5, 7);
        assert_eq!(*scaled.get_pixel(0, 0), colors[0]);
        assert_eq!(*scaled.get_pixel(4, 6), colors[1]);
        assert!(scaled.pixels().all(|p| colors.contains(p)));
    }

    #[test]
    fn barcode_bars_preserve_peaks_and_the_corresponding_bgra_sample() {
        let blue = Rgba([255, 0, 0, 255]);
        let red = Rgba([0, 0, 255, 255]);
        let transparent = Rgba([255, 255, 255, 0]);
        let pixels = [blue, red, transparent, transparent, gray(180), gray(50), gray(250)];
        let image = RgbaImage::from_fn(pixels.len() as u32, 1, |x, _| pixels[x as usize]);
        assert_eq!(bar_sample(&image, 0..2), Some((54, red)));
        assert_eq!(bar_sample(&image, 2..4), None);
        assert_eq!(bar_sample(&image, 4..7), Some((250, gray(250))));
        assert_eq!(bar_sample(&image, 0..1), Some((18, blue)));
    }

    #[test]
    fn bars_keep_their_stretch_of_the_data_as_the_width_changes() {
        let bars = |width| stable_bars(1000, width, 5.0).collect::<Vec<_>>();
        // 1000 columns at 5 px a bar need 5000 px; at 3000 px, pairs.
        assert_eq!(bars(3000.0).len(), 500);
        assert_eq!(bars(3000.0)[1], 2..4);
        // Anywhere from 2500 to 4999 px: the same pairs, only wider or narrower.
        assert_eq!(bars(2500.0), bars(4999.0));
        // Narrower: fours, each two of the pairs before.
        assert_eq!(bars(2499.0)[1], 4..8);
        assert_eq!(bars(10.0), [0..512, 512..1000]);
        assert_eq!(stable_bars(7, 1000.0, 5.0).collect::<Vec<_>>().len(), 7);
        assert_eq!(stable_bars(7, 20.0, 5.0).collect::<Vec<_>>(), [0..2, 2..4, 4..6, 6..7]);
    }

    #[test]
    fn barcode_bars_support_exactly_the_single_row_cache_modes() {
        use crate::settings::{BarcodeImportRules, SourceBarcodeRecipe};
        let frame = RgbaImage::from_pixel(1, 1, gray(42));
        for mode in BarcodeImportRules::MODES {
            let single_row = mode.is_single_row_barcode();
            assert_eq!(column(mode, &frame, None).height() == 1, single_row);
            assert_eq!(SourceBarcodeRecipe::default().dimensions(mode).unwrap().1 == 1, single_row);
        }
    }

    #[test]
    fn barcode_statistics_weight_each_analyzed_thumbnail_equally() {
        let samples = [(0.0, 0), (1.0, 10), (99.0, 100)]
            .into_iter()
            .map(|(time, level)| Thumbnail { time, image: RgbaImage::from_pixel(1, 1, gray(level)) });
        let barcode = build_incremental(Mode::Luma, samples, 100.0, &AtomicBool::new(false)).unwrap();
        let analysis = barcode.analysis.unwrap();
        assert_eq!(analysis.samples.iter().map(|sample| sample.time_seconds).collect::<Vec<_>>(), [0., 1., 99.]);
        let stats = analysis.statistics.unwrap();
        assert_eq!((stats.count, stats.min, stats.max, stats.median), (3, 0, 100, 10.0));
        assert_eq!(stats.mean, 110.0 / 3.0);
    }

    #[test]
    fn barcode_uses_media_time_and_preserves_vertical_colors() {
        let mut image = RgbaImage::from_pixel(2, 32, Rgba([20, 40, 60, 255]));
        for y in 16..32 {
            for x in 0..2 {
                image.put_pixel(x, y, Rgba([100, 120, 140, 255]));
            }
        }
        let samples = [
            Thumbnail { time: 1.0, image },
            Thumbnail { time: 9.0, image: RgbaImage::from_pixel(2, 32, Rgba([200, 10, 5, 255])) },
        ];
        let avg = build(Mode::BarcodeAverage, &samples, 10.0);
        let compressed = build(Mode::BarcodeCompressed, &samples, 10.0);
        assert_eq!(avg.dimensions(), (480, 1));
        assert_eq!(compressed.dimensions(), (480, 32));
        assert_eq!(*avg.get_pixel(0, 0), Rgba([60, 80, 100, 255]));
        assert_eq!(*avg.get_pixel(WIDTH - 1, 0), Rgba([200, 10, 5, 255]));
        assert_eq!(*compressed.get_pixel(0, 0), Rgba([20, 40, 60, 255]));
        assert_eq!(*compressed.get_pixel(0, HEIGHT - 1), Rgba([100, 120, 140, 255]));
    }
    #[test]
    fn barcode_metrics_distinguish_dark_light_and_saturated_frames() {
        let samples = [
            Thumbnail { time: 0.0, image: RgbaImage::from_pixel(2, 2, gray(0)) },
            Thumbnail { time: 1.0, image: RgbaImage::from_pixel(2, 2, gray(255)) },
        ];
        let l = build(Mode::Luma, &samples, 1.0);
        assert_eq!(*l.get_pixel(0, 0), gray(0));
        assert_eq!(*l.get_pixel(WIDTH - 1, 0), gray(255));
        let diff = build(Mode::FrameDifference, &samples, 1.0);
        assert_eq!(*diff.get_pixel(WIDTH - 1, 0), gray(255));
        let saturated = RgbaImage::from_pixel(2, 2, Rgba([0, 0, 255, 255]));
        assert_eq!(*column(Mode::Saturation, &saturated, None).get_pixel(0, 0), gray(255));
        assert_eq!(*column(Mode::DominantColors, &saturated, None).get_pixel(0, 0), Rgba([0, 0, 255, 255]));
    }
}
