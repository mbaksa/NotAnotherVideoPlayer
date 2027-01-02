//! The video picture, drawn by a view of its own.
//!
//! A new video frame used to re-render the whole window: every element of
//! the menus, control bar, overlays and dialogs was laid out and painted
//! again 60 times a second, most of the UI thread's time during playback.
//! Now a frame notifies only this view, which paints the picture beneath the
//! rest of the window ([`Chrome`]). GPUI re-renders the root (an ancestor),
//! which only holds the two, and replays the cached chrome as it was. The
//! chrome is redrawn when the player notifies (state changes, the 200 ms
//! tick while playing, subtitle changes; see `on_engine_wake`).

use super::player::{Aspect, PlayerView};
use super::render::video_rect;
use crate::engine::types::Backdrop;
use gpui::{
    Bounds, ContentMask, Context, Corners, IntoElement, Pixels, Render, RenderImage, Styled, WeakEntity, Window,
    canvas, div, point, px, size,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

pub struct Picture {
    pub frame: Option<Arc<RenderImage>>,
    /// The frame's size in pixels, and the border of repeated edge pixels
    /// around it (see `engine::present`).
    pub size: (u32, u32),
    /// The shape it is drawn at (see `PresentedFrame::shape`).
    pub shape: f64,
    pub pad: u32,
    pub aspect: Aspect,
    pub zoom: super::picture_zoom::Zoom,
    /// The video area, as the chrome laid it out. Its prepaint stores it, and
    /// every prepaint runs before any paint, so painting reads this frame's.
    pub area: Rc<Cell<Bounds<Pixels>>>,
    /// Several cameras of a sequence at once, instead of `frame` alone.
    pub grid: Option<Grid>,
    /// The picture is from before a seek still under way: shown darker.
    pub dimmed: bool,
    /// Set when the picture is transparent: what is drawn beneath it.
    pub backdrop: Option<Backdrop>,
    /// The creative look the GPU lays over `frame` as it draws it.
    pub look: super::picture_luts::GpuLook,
    /// Frosted glass: the picture blurred (`glass.rs`), drawn over it within
    /// `glass_area` (the fullscreen controls, as the chrome laid them out).
    pub glass: Option<Arc<RenderImage>>,
    /// While only sound plays: the music visualizer and the cover blurred
    /// (the cover itself, `frame`, smaller above the spectrum).
    pub music: Option<super::music::MusicPaint>,
    /// Without the visualizer: a sound file's cover blurred, filling the
    /// area beneath the cover (`CoverArtView::Blurred`).
    pub cover_backdrop: Option<Arc<RenderImage>>,
    /// Room kept at the bottom for a sound file's title under its cover
    /// (logical pixels): the cover and visualizer are drawn above it.
    pub title_band: f32,
    /// How much the glass is darkened (`Settings::fullscreen_glass_darken`).
    pub glass_darken: f32,
    /// Its streaks of light (`glass::streaks`), over the controls' area.
    pub glass_streaks: Option<Arc<RenderImage>>,
    pub glass_area: Rc<Cell<Bounds<Pixels>>>,
    /// The checkerboard drawn beneath transparent pictures (see [`Checker`]),
    /// and ones replaced, freed a few renders later.
    checker: Option<Checker>,
    old_checkers: Vec<(Arc<RenderImage>, u8)>,
}

/// A checkerboard of squares of one size on screen, whatever the picture's
/// size: one texture as large as the video area has been, drawn beneath a
/// transparent picture and clipped to it.
#[derive(Clone)]
pub struct Checker {
    image: Arc<RenderImage>,
    /// Its size in pixels.
    size: (u32, u32),
    scale: f32,
}

/// The checkerboard's squares, in logical pixels.
pub const CHECKER_SQUARE: f32 = 16.0;

impl Checker {
    fn new(w: u32, h: u32, scale: f32) -> Option<Self> {
        let cell = ((CHECKER_SQUARE * scale).round() as u32).max(1);
        let (a, b) = crate::engine::alpha::backdrop_colors(Backdrop::Checkerboard);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for (y, row) in buf.chunks_exact_mut((w * 4) as usize).enumerate() {
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let c = if (x as u32 / cell + y as u32 / cell).is_multiple_of(2) { a } else { b };
                // BGRA.
                px.copy_from_slice(&[c[2], c[1], c[0], 255]);
            }
        }
        let img = image::RgbaImage::from_raw(w, h, buf)?;
        Some(Self {
            image: Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(img)])),
            size: (w, h),
            scale,
        })
    }
}

impl Picture {
    pub fn new(area: Rc<Cell<Bounds<Pixels>>>) -> Self {
        Self {
            frame: None,
            size: (0, 0),
            shape: 0.0,
            pad: 0,
            aspect: Aspect::Auto,
            zoom: super::picture_zoom::NONE,
            area,
            grid: None,
            dimmed: false,
            backdrop: None,
            look: None,
            glass: None,
            music: None,
            cover_backdrop: None,
            title_band: 0.,
            glass_darken: super::glass::DARKEN,
            glass_streaks: None,
            glass_area: Rc::new(Cell::new(Bounds::default())),
            checker: None,
            old_checkers: Vec::new(),
        }
    }

    /// A checkerboard covering the video area while a picture on show
    /// needs one (made again only when the area outgrows it), and textures
    /// of ones replaced freed once no frame in flight draws them.
    fn update_checker(&mut self, window: &mut Window) {
        self.old_checkers.retain_mut(|(image, renders)| {
            *renders = renders.saturating_sub(1);
            if *renders == 0 {
                let _ = window.drop_image(image.clone());
            }
            *renders > 0
        });
        let wanted = self.backdrop == Some(Backdrop::Checkerboard)
            || self.grid.as_ref().is_some_and(|g| g.tiles.iter().any(|t| t.backdrop == Some(Backdrop::Checkerboard)));
        let scale = window.scale_factor();
        let b = self.area.get();
        let (w, h) =
            ((f32::from(b.size.width) * scale).ceil() as u32, (f32::from(b.size.height) * scale).ceil() as u32);
        let fits = |c: &Checker| c.scale == scale && c.size.0 >= w && c.size.1 >= h;
        if (!wanted || self.checker.as_ref().is_some_and(|c| !fits(c)))
            && let Some(old) = self.checker.take()
        {
            self.old_checkers.push((old.image, super::player::RETIRE_AFTER));
        }
        if wanted && self.checker.is_none() && w > 0 && h > 0 {
            // A little larger, so growing the window by a little doesn't
            // make it again.
            let round = |v: u32| v.div_ceil(256) * 256;
            self.checker = Checker::new(round(w), round(h), scale);
        }
    }
}

/// Draws the backdrop of a transparent picture in `r` (clipped to `mask`).
fn paint_backdrop(
    window: &mut Window,
    r: Bounds<Pixels>,
    mask: Bounds<Pixels>,
    backdrop: Backdrop,
    checker: Option<&Checker>,
) {
    let visible = r.intersect(&mask);
    let fill = |c: [u8; 3]| gpui::rgb(((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32);
    match (backdrop, checker) {
        (Backdrop::Checkerboard, Some(checker)) => {
            // Squares from the picture's corner, unless zoomed past it.
            let origin = point(r.origin.x.max(mask.origin.x), r.origin.y.max(mask.origin.y));
            let size = size(px(checker.size.0 as f32 / checker.scale), px(checker.size.1 as f32 / checker.scale));
            let (a, _) = crate::engine::alpha::backdrop_colors(backdrop);
            window.paint_quad(gpui::fill(visible, fill(a)));
            window.with_content_mask(Some(ContentMask { bounds: visible }), |window| {
                let _ =
                    window.paint_image(Bounds::new(origin, size), Corners::default(), checker.image.clone(), 0, false);
            });
        }
        _ => {
            let (a, _) = crate::engine::alpha::backdrop_colors(backdrop);
            window.paint_quad(gpui::fill(visible, fill(a)));
        }
    }
}

/// Pictures side by side in equal cells.
#[derive(Clone, Default)]
pub struct Grid {
    pub cells: usize,
    pub tiles: Vec<GridTile>,
    /// The cell framed as the chosen one.
    pub highlight: Option<usize>,
    /// The cell shown large, the others small in a corner.
    pub focus: Option<usize>,
    /// Where the small cells go.
    pub inset: Corner,
}

#[derive(Clone)]
pub struct GridTile {
    pub cell: usize,
    /// From before a seek still under way: shown darker.
    pub dimmed: bool,
    pub frame: Arc<RenderImage>,
    pub size: (u32, u32),
    pub shape: f64,
    pub pad: u32,
    pub backdrop: Option<Backdrop>,
    pub look: super::picture_luts::GpuLook,
    /// Zoomed in (`picture_zoom.rs`).
    pub zoom: super::picture_zoom::Zoom,
    /// Frosted glass, where the fullscreen controls cover it.
    pub glass: Option<Arc<RenderImage>>,
}

/// Columns and rows for `n` 16:9 pictures in `area`, the pictures as large as they can be.
pub fn grid_shape(area: Bounds<Pixels>, n: usize) -> (usize, usize) {
    let (w, h) = (f32::from(area.size.width).max(1.), f32::from(area.size.height).max(1.));
    (1..=n.max(1))
        .map(|cols| (cols, n.max(1).div_ceil(cols)))
        .max_by(|a, b| {
            let fit = |(c, r): (usize, usize)| (w / c as f32 / 16.).min(h / r as f32 / 9.);
            fit(*a).total_cmp(&fit(*b)).then(b.0.cmp(&a.0))
        })
        .unwrap_or((1, 1))
}

/// Cell `i` of `n` in `area`; with `focus`, that cell fills the area and
/// the others keep their places in a small grid in its bottom-right corner.
/// Where the small cells of a grid with one camera large go: their corner and
/// size, and what covers the bottom of the area (fullscreen controls), which
/// they stay above.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Corner {
    pub inset: f32,
    pub layout: crate::settings::SmallGrid,
    /// The grid as the user arranged it, if so: its columns and rows, and
    /// the cell of each camera in turn (others stay empty).
    pub arranged: Option<Arranged>,
}

/// A grid of `cols` × `rows` cells (at most [`ARRANGED_MAX`]), camera `i`
/// (in the order the grid lists them) in cell `slots[i]`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Arranged {
    pub cols: u8,
    pub rows: u8,
    pub slots: [u8; ARRANGED_MAX],
}

/// The most cells an arranged grid has.
pub const ARRANGED_MAX: usize = 16;

impl Arranged {
    /// Where camera `i` of the grid's list stands: column and row.
    fn place(&self, i: usize) -> (usize, usize) {
        let cell = self.slots.get(i).copied().unwrap_or(0) as usize;
        (cell % self.cols.max(1) as usize, cell / self.cols.max(1) as usize)
    }
}

/// The cell (counted along the rows) at `at` in an even grid of
/// `cols` × `rows` in `area`, if any.
pub fn cell_at(area: Bounds<Pixels>, (cols, rows): (usize, usize), at: gpui::Point<Pixels>) -> Option<usize> {
    let (cols, rows) = (cols.max(1), rows.max(1));
    (0..cols * rows).find(|&i| even_cell_of(area, (cols, rows), (i % cols, i / cols)).contains(&at))
}

pub fn grid_cell(area: Bounds<Pixels>, n: usize, focus: Option<usize>, corner: Corner, i: usize) -> Bounds<Pixels> {
    let Some(focus) = focus.filter(|f| *f < n) else {
        return match corner.arranged {
            Some(arranged) => even_cell_of(area, (arranged.cols as usize, arranged.rows as usize), arranged.place(i)),
            None => even_cell(area, n, i),
        };
    };
    if i == focus {
        return area;
    }
    // The small grid keeps the cameras' places relative to one another (the
    // large grid's columns and rows), without rows or columns left empty by
    // the large one, and sits in the bottom-right corner; 16:9 cells, so a
    // picture fills its cell.
    let (w, h) = (f32::from(area.size.width), f32::from(area.size.height));
    let (cols, _) = grid_shape(area, n);
    let place = |j: usize| match corner.arranged {
        Some(arranged) => arranged.place(j),
        None => (j % cols, j / cols),
    };
    let mut used_cols: Vec<usize> = (0..n).filter(|&j| j != focus).map(|j| place(j).0).collect();
    let mut used_rows: Vec<usize> = (0..n).filter(|&j| j != focus).map(|j| place(j).1).collect();
    used_cols.sort_unstable();
    used_cols.dedup();
    used_rows.sort_unstable();
    used_rows.dedup();
    let (cols, rows) = (used_cols.len().max(1), used_rows.len().max(1));
    let c = used_cols.iter().position(|&x| x == place(i).0).unwrap_or(0);
    let r = used_rows.iter().position(|&x| x == place(i).1).unwrap_or(0);
    let (margin, gap) = (12., 2.);
    let inset = corner.inset;
    let share = corner.layout.size.share();
    let cell_w = (w * 0.2 * share / 0.45)
        .min((w * share - gap * (cols - 1) as f32) / cols as f32)
        .min(((h - inset) * share - gap * (rows - 1) as f32) / rows as f32 * 16. / 9.);
    let cell_w = cell_w.max(16.);
    let cell_h = cell_w * 9. / 16.;
    let grid_w = cols as f32 * cell_w + (cols - 1) as f32 * gap;
    let grid_h = rows as f32 * cell_h + (rows - 1) as f32 * gap;
    use crate::settings::GridCorner;
    let left = match corner.layout.corner {
        GridCorner::BottomRight | GridCorner::TopRight => w - grid_w - margin,
        GridCorner::BottomLeft | GridCorner::TopLeft => margin,
    };
    let top = match corner.layout.corner {
        GridCorner::BottomRight | GridCorner::BottomLeft => (h - grid_h - margin - inset).max(margin),
        // Below the large picture's name.
        GridCorner::TopRight | GridCorner::TopLeft => 36.,
    };
    Bounds::new(
        point(
            area.origin.x + px(left + c as f32 * (cell_w + gap)),
            area.origin.y + px(top + r as f32 * (cell_h + gap)),
        ),
        size(px(cell_w), px(cell_h)),
    )
}

/// Cell `i` of `n` equal cells in `area`.
fn even_cell(area: Bounds<Pixels>, n: usize, i: usize) -> Bounds<Pixels> {
    let (cols, rows) = grid_shape(area, n);
    even_cell_of(area, (cols, rows), (i % cols, i / cols))
}

/// The cell at column `c`, row `r` of an even grid of `cols` × `rows`.
fn even_cell_of(area: Bounds<Pixels>, (cols, rows): (usize, usize), (c, r): (usize, usize)) -> Bounds<Pixels> {
    let (cols, rows) = (cols.max(1), rows.max(1));
    let gap = 2.;
    let w = (f32::from(area.size.width) - gap * (cols - 1) as f32) / cols as f32;
    let h = (f32::from(area.size.height) - gap * (rows - 1) as f32) / rows as f32;
    Bounds::new(
        point(area.origin.x + px(c as f32 * (w + gap)), area.origin.y + px(r as f32 * (h + gap))),
        size(px(w.max(1.)), px(h.max(1.))),
    )
}

/// A picture to draw (the cover art): its image, size and shape, and border.
type Cover = (Arc<RenderImage>, ((u32, u32), f64), f32);

/// A cover blurred (`glass::blurred`, with its padding) filling `b`, cut to
/// it as a background is, and darkened.
fn paint_blurred_fill(window: &mut Window, b: Bounds<Pixels>, blurred: &Arc<RenderImage>) {
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    let dims = blurred.size(0);
    let pad = super::glass::PAD as f32;
    let (iw, ih) = ((dims.width.0 as f32 - 2. * pad).max(1.), (dims.height.0 as f32 - 2. * pad).max(1.));
    let fill = (w / iw).max(h / ih);
    let (dw, dh) = ((iw + 2. * pad) * fill, (ih + 2. * pad) * fill);
    let at = Bounds::new(point(b.origin.x + px((w - dw) / 2.), b.origin.y + px((h - dh) / 2.)), size(px(dw), px(dh)));
    window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
        let _ = window.paint_image(at, Corners::default(), blurred.clone(), 0, false);
    });
    window.paint_quad(gpui::fill(b, gpui::black().opacity(0.55)));
}

/// While only sound plays (the cover blurred is drawn first, by the caller):
/// area, the cover itself in the upper half, the spectrum under it (or,
/// without a cover, in the lower part, under the title the chrome shows).
fn paint_music(window: &mut Window, b: Bounds<Pixels>, music: &super::music::MusicPaint, cover: Option<Cover>) {
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    if music.ring {
        // The ring in the middle, as large as fits; the cover, round, in its hole.
        let side = w.min(h) * 0.9;
        let at = Bounds::new(
            point(b.origin.x + px((w - side) / 2.), b.origin.y + px((h - side) / 2.)),
            size(px(side), px(side)),
        );
        if let Some((img, (fsize, shape), pad)) = cover {
            let d = side * crate::engine::visualizer::RING_HOLE * 2. * 0.9;
            let room = Bounds::new(
                point(at.origin.x + px((side - d) / 2.), at.origin.y + px((side - d) / 2.)),
                size(px(d), px(d)),
            );
            let r = picture_rect(room, fsize, shape, Aspect::Auto, super::picture_zoom::NONE, window.scale_factor());
            let (px_w, px_h) =
                (f32::from(r.size.width) / fsize.0.max(1) as f32, f32::from(r.size.height) / fsize.1.max(1) as f32);
            let padded = Bounds::new(
                point(r.origin.x - px(pad * px_w), r.origin.y - px(pad * px_h)),
                size(r.size.width + px(2. * pad * px_w), r.size.height + px(2. * pad * px_h)),
            );
            let round = Corners::all(padded.size.width.min(padded.size.height) / 2.);
            let _ = window.paint_image(padded, round, img, 0, false);
        }
        let _ = window.paint_image(at, Corners::default(), music.bars.clone(), 0, false);
        return;
    }
    if music.beside {
        // The cover on the left, the scope (square) on the right; without a
        // cover the scope alone in the middle.
        let side = (w / 2.).min(h) * 0.9;
        let top = b.origin.y + px((h - side) / 2.);
        let scope_x = if cover.is_some() {
            b.origin.x + px(w / 2. + (w / 2. - side) / 2.)
        } else {
            b.origin.x + px((w - side) / 2.)
        };
        if let Some((img, (fsize, shape), pad)) = cover {
            let room = Bounds::new(point(b.origin.x + px((w / 2. - side) / 2.), top), size(px(side), px(side)));
            paint_frame(window, room, img, (fsize, shape), pad, (Aspect::Auto, super::picture_zoom::NONE), None, None);
        }
        let at = Bounds::new(point(scope_x, top), size(px(side), px(side)));
        let _ = window.paint_image(at, Corners::default(), music.bars.clone(), 0, false);
        return;
    }
    let mut bars_top = b.origin.y + px(h * 0.6);
    if let Some((img, (fsize, shape), pad)) = cover {
        let room =
            Bounds::new(point(b.origin.x + px(w * 0.1), b.origin.y + px(h * 0.07)), size(px(w * 0.8), px(h * 0.5)));
        let r = picture_rect(room, fsize, shape, Aspect::Auto, super::picture_zoom::NONE, window.scale_factor());
        paint_frame(window, room, img, (fsize, shape), pad, (Aspect::Auto, super::picture_zoom::NONE), None, None);
        bars_top = r.bottom() + px(h * 0.04);
    }
    let bars = Bounds::new(
        point(b.origin.x + px(w * 0.1), bars_top),
        size(px(w * 0.8), (b.bottom() - px(h * 0.04) - bars_top).max(px(1.))),
    );
    let _ = window.paint_image(bars, Corners::default(), music.bars.clone(), 0, false);
}

/// Draws frosted glass (`glass.rs`) over the picture at `r` (in `b`), where
/// the fullscreen controls are (`controls`, from [`glass::TOP`] below their
/// top): the blurred copy stretched over the picture (its border beyond it),
/// the streaks of light over the controls' area, and an edge of light along
/// the glass's top.
fn paint_glass(
    window: &mut Window,
    (r, b): (Bounds<Pixels>, Bounds<Pixels>),
    glass: Arc<RenderImage>,
    streaks: Option<&Arc<RenderImage>>,
    controls: Bounds<Pixels>,
    darken: f32,
) {
    use super::glass;
    let pane = Bounds::from_corners(point(controls.left(), controls.top() + px(glass::TOP)), controls.bottom_right());
    let shown = r.intersect(&pane).intersect(&b);
    if shown.size.width <= px(0.) || shown.size.height <= px(0.) {
        return;
    }
    let dims = glass.size(0);
    let pad = glass::PAD as f32;
    let (iw, ih) = ((dims.width.0 as f32 - 2. * pad).max(1.), (dims.height.0 as f32 - 2. * pad).max(1.));
    let (tx, ty) = (f32::from(r.size.width) / iw, f32::from(r.size.height) / ih);
    let at = Bounds::new(
        point(r.origin.x - px(pad * tx), r.origin.y - px(pad * ty)),
        size(r.size.width + px(2. * pad * tx), r.size.height + px(2. * pad * ty)),
    );
    window.with_content_mask(Some(ContentMask { bounds: shown }), |window| {
        let _ = window.paint_image(at, Corners::default(), glass, 0, false);
        window.paint_quad(gpui::fill(shown, gpui::black().opacity(darken.clamp(0., glass::DARKEN_MOST))));
        if let Some(streaks) = streaks {
            let _ = window.paint_image(pane, Corners::default(), streaks.clone(), 0, false);
        }
    });
    // The edge, where the glass begins (not where the picture does).
    if (shown.top() - pane.top()).abs() < px(0.5) {
        let (x, w, y) = (shown.left(), shown.size.width, shown.top());
        let line = |y: Pixels, h: f32| Bounds::new(point(x, y), size(w, px(h)));
        window.paint_quad(gpui::fill(line(y - px(1.), 1.), gpui::rgba(glass::EDGE_SHADOW)));
        window.paint_quad(gpui::fill(line(y, 1.), gpui::rgba(glass::EDGE_LIGHT)));
        window.paint_quad(gpui::fill(
            line(y + px(1.), glass::EDGE_SHEEN_HEIGHT),
            gpui::linear_gradient(
                0.,
                gpui::linear_color_stop(gpui::rgba(glass::EDGE_SHEEN & 0xffffff00), 0.),
                gpui::linear_color_stop(gpui::rgba(glass::EDGE_SHEEN), 1.),
            ),
        ));
    }
}

/// Draws one picture in `b`, over its backdrop when it is transparent.
#[allow(clippy::too_many_arguments)]
fn paint_frame(
    window: &mut Window,
    b: Bounds<Pixels>,
    img: Arc<RenderImage>,
    (fsize, shape): ((u32, u32), f64),
    pad: f32,
    (aspect, zoom): (Aspect, super::picture_zoom::Zoom),
    backdrop: Option<(Backdrop, Option<&Checker>)>,
    look: super::picture_luts::GpuLook,
) {
    let r = picture_rect(b, fsize, shape, aspect, zoom, window.scale_factor());
    // Pictures laid over the checkerboard in the engine get squares as
    // large as these.
    crate::engine::alpha::set_screen_square(((CHECKER_SQUARE * window.scale_factor()).round() as u32).max(1));
    if let Some((backdrop, checker)) = backdrop {
        paint_backdrop(window, r, b, backdrop, checker);
    }
    // The image carries a border of repeated edge pixels so the
    // GPU's filtering never reaches past the picture: draw it
    // that much larger, clipped to the picture (and the area,
    // when zoomed in).
    let (px_w, px_h) =
        (f32::from(r.size.width) / fsize.0.max(1) as f32, f32::from(r.size.height) / fsize.1.max(1) as f32);
    let padded = Bounds::new(
        point(r.origin.x - px(pad * px_w), r.origin.y - px(pad * px_h)),
        size(r.size.width + px(2. * pad * px_w), r.size.height + px(2. * pad * px_h)),
    );
    window.with_content_mask(Some(ContentMask { bounds: r.intersect(&b) }), |window| {
        let _ = window.paint_image_with_lut(padded, Corners::default(), img, 0, false, look);
    });
}

/// A zoomed picture's overview (`picture_zoom::overview_rect`): the whole
/// picture, small, with the part shown outlined.
#[allow(clippy::too_many_arguments)]
fn paint_overview(
    window: &mut Window,
    cx: &mut gpui::App,
    b: Bounds<Pixels>,
    img: Arc<RenderImage>,
    (fsize, shape): ((u32, u32), f64),
    pad: f32,
    (aspect, zoom): (Aspect, super::picture_zoom::Zoom),
    look: super::picture_luts::GpuLook,
) {
    if !zoom.zoomed() {
        return;
    }
    let r = picture_rect(b, fsize, shape, aspect, zoom, window.scale_factor());
    let r_shape = f32::from(r.size.width) as f64 / f32::from(r.size.height).max(1.0) as f64;
    let Some(o) = super::picture_zoom::overview_rect(b, r_shape) else { return };
    let frame = o.dilate(px(1.));
    window.paint_quad(gpui::fill(frame, gpui::rgba(0x000000c0)));
    paint_frame(window, o, img, (fsize, r_shape), pad, (Aspect::Stretch, super::picture_zoom::NONE), None, look);
    // Outside what shows: dimmed; what shows: outlined.
    let v = super::picture_zoom::visible(b, r);
    let (ow, oh) = (f32::from(o.size.width), f32::from(o.size.height));
    let shown = Bounds::new(
        point(o.origin.x + px(v.origin.x * ow), o.origin.y + px(v.origin.y * oh)),
        size(px(v.size.width * ow), px(v.size.height * oh)),
    );
    let dim = gpui::rgba(0x00000070);
    for part in [
        Bounds::new(o.origin, size(o.size.width, shown.top() - o.top())),
        Bounds::new(point(o.left(), shown.bottom()), size(o.size.width, o.bottom() - shown.bottom())),
        Bounds::new(point(o.left(), shown.top()), size(shown.left() - o.left(), shown.size.height)),
        Bounds::new(point(shown.right(), shown.top()), size(o.right() - shown.right(), shown.size.height)),
    ] {
        if part.size.width > px(0.) && part.size.height > px(0.) {
            window.paint_quad(gpui::fill(part, dim));
        }
    }
    let mut outline = gpui::outline(shown, gpui::white(), gpui::BorderStyle::Solid);
    outline.border_widths = (1.5).into();
    window.paint_quad(outline);
    let mut edge = gpui::outline(frame, gpui::rgba(0xffffff40), gpui::BorderStyle::Solid);
    edge.border_widths = (1.).into();
    window.paint_quad(edge);
    // How far in, under it at its right.
    let label = format!("{:.0}%", zoom.scale * 100.0);
    let font = gpui::Font { weight: gpui::FontWeight::SEMIBOLD, ..gpui::font(".SystemUIFont") };
    let run = gpui::TextRun {
        len: label.len(),
        font,
        color: gpui::white(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let (text_size, h) = (px(11.), px(16.));
    let line = window.text_system().shape_line(label.into(), text_size, &[run], None);
    let w = line.width + px(8.);
    let at = Bounds::new(point(frame.right() - w, frame.bottom() + px(3.)), size(w, h));
    window.paint_quad(gpui::fill(at, gpui::rgba(0x000000a6)).corner_radii(px(3.)));
    let _ = line.paint(point(at.left() + px(4.), at.top()), h, window, cx);
}

impl Render for Picture {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.update_checker(window);
        let (frame, fsize, shape, pad, aspect, zoom) =
            (self.frame.clone(), self.size, self.shape, self.pad as f32, self.aspect, self.zoom);
        let (glass, glass_area) = (self.glass.clone(), self.glass_area.clone());
        let music = self.music.clone();
        let cover_backdrop = self.cover_backdrop.clone();
        let band = self.title_band;
        let darken = self.glass_darken;
        let streaks = self.glass_streaks.clone();
        let (backdrop, checker) = (self.backdrop, self.checker.clone());
        let look = self.look;
        let area = self.area.clone();
        let grid = self.grid.clone();
        let dimmed = self.dimmed;
        canvas(
            |_, _, _| (),
            move |_, _, window, cx| {
                let b = area.get();
                if b.size.width <= px(0.) || b.size.height <= px(0.) {
                    return;
                }
                window.paint_quad(gpui::fill(b, gpui::black()));
                if let Some(grid) = grid {
                    // The large picture first, the small ones over it.
                    let mut order: Vec<usize> = (0..grid.cells).collect();
                    order.sort_by_key(|i| Some(*i) != grid.focus);
                    for i in order {
                        let cell = grid_cell(b, grid.cells, grid.focus, grid.inset, i);
                        let tile = grid.tiles.iter().find(|t| t.cell == i);
                        // A small camera with nothing to show lets the large
                        // picture beneath show through.
                        let small = grid.focus.is_some_and(|f| f != i);
                        let empty =
                            if small && tile.is_none() { gpui::rgba(0x0c0c0c80) } else { gpui::rgba(0x0c0c0cff) };
                        window.paint_quad(gpui::fill(cell, empty));
                        if let Some(tile) = tile {
                            let (frame, size, pad) = (tile.frame.clone(), (tile.size, tile.shape), tile.pad as f32);
                            let under = tile.backdrop.map(|b| (b, checker.as_ref()));
                            let zoom = tile.zoom;
                            paint_frame(window, cell, frame.clone(), size, pad, (Aspect::Auto, zoom), under, tile.look);
                            paint_overview(window, cx, cell, frame, size, pad, (Aspect::Auto, zoom), tile.look);
                            if let Some(glass) = tile.glass.clone() {
                                let scale = window.scale_factor();
                                let r = picture_rect(
                                    cell,
                                    tile.size,
                                    tile.shape,
                                    Aspect::Auto,
                                    super::picture_zoom::NONE,
                                    scale,
                                );
                                paint_glass(window, (r, cell), glass, streaks.as_ref(), glass_area.get(), darken);
                            }
                            if tile.dimmed {
                                window.paint_quad(gpui::fill(cell, gpui::rgba(0x000000b0)));
                            }
                        }
                    }
                    if let Some(i) = grid.highlight.filter(|i| Some(*i) != grid.focus) {
                        let cell = grid_cell(b, grid.cells, grid.focus, grid.inset, i);
                        let mut frame = gpui::outline(cell, super::theme::chosen_camera(1.0), gpui::BorderStyle::Solid);
                        frame.border_widths = (2.).into();
                        window.paint_quad(frame);
                    }
                    return;
                }
                // Above the title's band (the blurred fill goes under it too).
                let above = Bounds::new(b.origin, size(b.size.width, (b.size.height - px(band)).max(px(1.))));
                if let Some(music) = &music {
                    if let Some(backdrop) = &music.backdrop {
                        paint_blurred_fill(window, b, backdrop);
                    }
                    paint_music(window, above, music, frame.map(|img| (img, (fsize, shape), pad)));
                    return;
                }
                if let Some(blurred) = &cover_backdrop {
                    paint_blurred_fill(window, b, blurred);
                }
                let b = above;
                let Some(img) = frame else { return };
                let under = backdrop.map(|b| (b, checker.as_ref()));
                paint_frame(window, b, img.clone(), (fsize, shape), pad, (aspect, zoom), under, look);
                paint_overview(window, cx, b, img, (fsize, shape), pad, (aspect, zoom), look);
                if let Some(glass) = glass {
                    let r = picture_rect(b, fsize, shape, aspect, zoom, window.scale_factor());
                    paint_glass(window, (r, b), glass, streaks.as_ref(), glass_area.get(), darken);
                }
                if dimmed {
                    window.paint_quad(gpui::fill(b, gpui::rgba(0x000000b0)));
                }
            },
        )
        .absolute()
        .size_full()
    }
}

/// Where a `fsize` picture is drawn in `area`: [`video_rect`], except that a
/// rect within a pixel of the picture's own size (its width is rounded to
/// even, see `engine::present::output_size`) becomes exactly that size, as
/// stretching it by one pixel blurs it.
pub fn picture_rect(
    area: Bounds<Pixels>,
    fsize: (u32, u32),
    shape: f64,
    aspect: Aspect,
    zoom: super::picture_zoom::Zoom,
    scale: f32,
) -> Bounds<Pixels> {
    let r = video_rect(area, shape, aspect, zoom);
    let (rw, rh) = (f32::from(r.size.width), f32::from(r.size.height));
    let near = |(w, h): (f32, f32)| (rw - w).abs() <= 1.0 / scale + 0.01 && (rh - h).abs() <= 1.0 / scale + 0.01;
    let centered = |(w, h): (f32, f32)| {
        let x = f32::from(r.origin.x) + (rw - w) / 2.0;
        let y = f32::from(r.origin.y) + (rh - h) / 2.0;
        Bounds::new(point(px((x * scale).round() / scale), px((y * scale).round() / scale)), size(px(w), px(h)))
    };
    let own = (fsize.0 as f32 / scale, fsize.1 as f32 / scale);
    if near(own) {
        return centered(own);
    }
    // A picture made for another size (the first after a layout change):
    // drawn where and as large as the one made for this size will be (the
    // presenter's even width, the height from the shape), so the picture
    // doesn't move by a pixel when that one comes.
    let ew = (rw * scale).round();
    let ew = if ew % 2.0 == 1.0 { ew - 1.0 } else { ew };
    let eh = if shape > 0.0 { (ew / shape as f32).round() } else { (rh * scale).round() };
    let expected = (ew / scale, eh / scale);
    if ew >= 2.0 && near(expected) { centered(expected) } else { r }
}

/// Everything in the window but the picture: rendered by `PlayerView` and
/// cached by GPUI between player notifications.
pub struct Chrome {
    pub player: WeakEntity<PlayerView>,
}

impl Render for Chrome {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.player.upgrade() {
            Some(p) => p.update(cx, |p, cx| p.render_chrome(window, cx)),
            None => div().into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(0.)), size(px(w), px(h)))
    }

    #[test]
    fn an_arranged_grid_puts_each_camera_in_its_cell() {
        // 3 × 2, two cameras: the first in the last cell, the second in the first.
        let mut slots = [0u8; ARRANGED_MAX];
        slots[0] = 5;
        let arranged = Arranged { cols: 3, rows: 2, slots };
        let corner = Corner { arranged: Some(arranged), ..Corner::default() };
        let whole = area(1204., 602.);
        let last = grid_cell(whole, 2, None, corner, 0);
        assert_eq!((last.origin.x, last.origin.y), (px(804.), px(302.)));
        assert_eq!(grid_cell(whole, 2, None, corner, 1).origin, point(px(0.), px(0.)));
        assert_eq!(cell_at(whole, (3, 2), point(px(900.), px(400.))), Some(5));
        assert_eq!(cell_at(whole, (3, 2), point(px(500.), px(100.))), Some(1));
    }

    #[test]
    fn small_cells_keep_their_order_without_empty_rows() {
        // Two cameras stacked (a tall area): whichever is large, the other
        // sits at the same place, at the bottom.
        let tall = area(800., 1000.);
        assert_eq!(grid_shape(tall, 2), (1, 2));
        let (a, b) =
            (grid_cell(tall, 2, Some(0), Corner::default(), 1), grid_cell(tall, 2, Some(1), Corner::default(), 0));
        assert_eq!(a, b);
        // Three cameras, two above and one below: the large one below
        // leaves one row of two, not an empty row.
        let wide = area(1600., 900.);
        assert_eq!(grid_shape(wide, 3), (2, 2));
        let (first, second) =
            (grid_cell(wide, 3, Some(2), Corner::default(), 0), grid_cell(wide, 3, Some(2), Corner::default(), 1));
        assert_eq!(first.origin.y, second.origin.y);
        assert!(first.origin.x < second.origin.x);
        // The first one large: the second keeps its place right of the empty
        // slot, the third below it on the left.
        let (second, third) =
            (grid_cell(wide, 3, Some(0), Corner::default(), 1), grid_cell(wide, 3, Some(0), Corner::default(), 2));
        assert!(third.origin.y > second.origin.y && third.origin.x < second.origin.x);
    }
}
