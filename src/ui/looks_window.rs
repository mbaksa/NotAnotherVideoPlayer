//! The looks window (Video › Creative Looks…): the picture shown, through
//! every creative look side by side, for the level chosen (this file, its
//! folder… or everything), with one intensity for the look. It floats over
//! the picture's right side and leaves it visible and playing.

use super::player::PlayerView;
use super::theme::Theme;
use crate::engine::MediaSource;
use crate::engine::color::{CpuLut, Style};
use crate::engine::looks::{DEFAULT_AMOUNT, Look};
use crate::media_overrides::Level;
use gpui::prelude::FluentBuilder;
use gpui::*;
use image::RgbaImage;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// A tile's picture, in pixels (drawn at half that, so sharp on HiDPI).
const TILE_PX: u32 = 320;
const TILE_W: f32 = 166.;
const PANEL_W: f32 = 376.;
/// While playing, the picture is taken again this often.
const PLAYING_EVERY: Duration = Duration::from_secs(3);
/// At most this many LUT files of a folder are shown.
const FOLDER_MOST: usize = 60;

/// Where the looks window sets the look.
#[derive(Clone, PartialEq)]
pub(super) enum At {
    Level(Level),
    Everything,
}

/// A picture taken: file, time, pixels, the file's transform.
type Taken = (PathBuf, f64, Arc<RgbaImage>, Option<Arc<CpuLut>>);

pub(super) struct LooksWindow {
    at: Option<At>,
    amount: u8,
    /// The picture the tiles are made from: its file, time, pixels (RGBA,
    /// untransformed, TILE_PX wide), and the file's color transform.
    picture: Option<Taken>,
    asked: Option<(PathBuf, f64, Instant)>,
    fetching: bool,
    /// The tiles, made for (picture's time, amount, looks).
    tiles: Vec<(Style, Arc<RenderImage>)>,
    made_for: Option<(f64, u8, Vec<Style>)>,
    making: bool,
    /// Pictures no longer drawn, dropped from the atlas a couple of frames later.
    retired: Vec<(Arc<RenderImage>, u8)>,
    /// LUT files read, by path.
    tables: std::collections::HashMap<PathBuf, Option<Arc<CpuLut>>>,
    scroll: ScrollHandle,
}

impl Default for LooksWindow {
    fn default() -> Self {
        Self {
            at: None,
            amount: DEFAULT_AMOUNT,
            picture: None,
            asked: None,
            fetching: false,
            tiles: Vec::new(),
            made_for: None,
            making: false,
            retired: Vec::new(),
            tables: Default::default(),
            scroll: ScrollHandle::new(),
        }
    }
}

impl PlayerView {
    pub(super) fn looks_file(&self) -> Option<PathBuf> {
        self.player.with_state(|s| match &s.source {
            Some(MediaSource::File(p)) if s.video.is_some() => Some(p.clone()),
            _ => None,
        })
    }

    pub(super) fn toggle_looks_window(&mut self, cx: &mut Context<Self>) {
        if self.looks.take().is_none() {
            let mut w = LooksWindow::default();
            // The intensity the look shown has.
            if let Some(a) = self.looks_effective(None).amount() {
                w.amount = a;
            }
            self.looks = Some(w);
            self.looks_tick(cx);
        }
        cx.notify();
    }

    /// The levels the window offers: the media's, then everything.
    fn looks_levels(&self) -> Vec<(String, At)> {
        let mut out: Vec<(String, At)> = match self.looks_file() {
            Some(file) => self.override_levels(&file).into_iter().map(|(l, level)| (l, At::Level(level))).collect(),
            None => Vec::new(),
        };
        out.push(("Everything".into(), At::Everything));
        out
    }

    /// The level edited: the one chosen, else the nearest with a look of
    /// its own, else the file.
    fn looks_at(&self) -> At {
        let levels = self.looks_levels();
        if let Some(at) = self.looks.as_ref().and_then(|w| w.at.clone())
            && levels.iter().any(|(_, a)| *a == at)
        {
            return at;
        }
        let store = self.media_overrides.read();
        levels
            .iter()
            .find(|(_, a)| match a {
                At::Level(l) => store.get(l).style.is_some(),
                At::Everything => false,
            })
            .or(levels.first())
            .map(|(_, a)| a.clone())
            .unwrap_or(At::Everything)
    }

    /// A level's own look (None: it inherits).
    fn looks_own(&self, at: &At) -> Option<Style> {
        match at {
            At::Level(l) => self.media_overrides.read().get(l).style,
            At::Everything => Some(self.settings.creative_style.clone()),
        }
    }

    /// The look that applies at `at` (the level edited when None).
    pub(super) fn looks_effective(&self, at: Option<&At>) -> Style {
        let at = at.cloned().unwrap_or_else(|| self.looks_at());
        let general = self.settings.creative_style.clone();
        match (&at, self.looks_file()) {
            (At::Level(level), Some(file)) => {
                let store = self.media_overrides.read();
                store.get(level).style.or_else(|| store.inherited(&file, level).style).unwrap_or(general)
            }
            _ => general,
        }
    }

    pub(super) fn looks_set(&mut self, at: &At, value: Option<Style>, cx: &mut Context<Self>) {
        match at {
            At::Level(level) => {
                let mut store = self.media_overrides.write();
                let mut o = store.get(level);
                o.style = value;
                store.set(level, o);
                store.save();
            }
            At::Everything => {
                self.settings.creative_style = value.unwrap_or_default();
                self.apply_settings(cx);
            }
        }
        // A file: laid over the picture at once (no seek, also paused); a
        // sequence's cameras take it from their settings.
        if self.sequence.is_none() {
            let style = self.playing_style();
            self.set_look_now(&style, false, cx);
        } else {
            self.media_settings_changed(cx);
        }
        self.sequence_colors_changed(cx);
        cx.notify();
    }

    /// Lays `style` over the file's pictures at once (see
    /// `Player::set_look`); on the GPU the picture on screen is drawn
    /// through it at the next paint, not when the presenter sends it again.
    fn set_look_now(&mut self, style: &Style, held: bool, cx: &mut Context<Self>) {
        let look = self.player.set_look(style, held);
        if crate::engine::gpu_looks() && self.frame.is_some() {
            self.frame_look = look;
            self.picture.update(cx, |_, cx| cx.notify());
            cx.notify();
        }
    }

    /// The creative look the file playing has now (its own settings, else
    /// Preferences').
    pub(super) fn playing_style(&self) -> Style {
        self.looks_file()
            .and_then(|file| crate::engine::media_settings::resolve(&file).style)
            .unwrap_or_else(|| self.settings.creative_style.clone())
    }

    /// The looks offered: off, NAVP's, then the LUT files of the folder
    /// of the one chosen (else the folder last used), all at the window's
    /// intensity.
    fn looks_offered(&self, amount: u8) -> Vec<Style> {
        let mut out = vec![Style::Off];
        out.extend(Look::ALL.map(|look| Style::Builtin { look, amount }));
        // The LUT in use, when it isn't in the folder opened.
        let in_use = match self.looks_effective(None) {
            Style::Lut { path, .. } if path.parent() != self.settings.creative_lut_folder.as_deref() => Some(path),
            _ => None,
        };
        if let Some(dir) = self.settings.creative_lut_folder.clone() {
            let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cube")))
                .collect();
            found.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
            found.truncate(FOLDER_MOST);
            out.extend(found.into_iter().map(|path| Style::Lut { path, amount }));
        }
        out.extend(in_use.map(|path| Style::Lut { path, amount }));
        out
    }

    /// From `tick`: takes the picture again when it changed and makes the
    /// tiles.
    pub(super) fn looks_tick(&mut self, cx: &mut Context<Self>) {
        if self.looks.is_none() {
            return;
        }
        self.looks_fetch(cx);
        self.looks_make_tiles(cx);
    }

    fn looks_fetch(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.looks_file() else { return };
        let pos = self.player.position();
        let playing = !self.player.paused();
        let frame = 1.0 / self.player.with_state(|s| s.video.as_ref().map_or(25.0, |v| v.fps.max(1.0)));
        let Some(w) = self.looks.as_mut() else { return };
        if w.fetching {
            return;
        }
        let stale = match &w.asked {
            None => true,
            Some((f, t, when)) => {
                *f != file || if playing { when.elapsed() >= PLAYING_EVERY } else { (t - pos).abs() > frame * 0.5 }
            }
        };
        if !stale {
            return;
        }
        w.fetching = true;
        w.asked = Some((file.clone(), pos, Instant::now()));
        let cfg = self.settings.engine_config();
        let task = cx.background_executor().spawn(async move {
            let stop = AtomicBool::new(false);
            let image = crate::engine::thumbnails::picture_at(&file, &cfg, pos, &stop)?;
            let h = (f64::from(image.height()) * f64::from(TILE_PX) / f64::from(image.width().max(1))).round();
            let small =
                image::imageops::resize(&image, TILE_PX, (h as u32).max(1), image::imageops::FilterType::Triangle);
            let transform = crate::engine::color::transform_table(&file).map(Arc::new);
            anyhow::Ok((file, pos, Arc::new(small), transform))
        });
        cx.spawn(async move |this, cx| {
            let got = task.await;
            let _ = this.update(cx, |v, cx| {
                let Some(w) = v.looks.as_mut() else { return };
                w.fetching = false;
                match got {
                    Ok(p) => {
                        w.picture = Some(p);
                        v.looks_make_tiles(cx);
                    }
                    Err(e) => log::debug!("looks window: no picture: {e:#}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn looks_make_tiles(&mut self, cx: &mut Context<Self>) {
        let Some(w) = self.looks.as_ref() else { return };
        let Some((_, time, image, transform)) = w.picture.clone() else { return };
        let amount = w.amount;
        if w.making {
            return;
        }
        let styles = self.looks_offered(amount);
        let key = (time, amount, styles.clone());
        if w.made_for.as_ref() == Some(&key) {
            return;
        }
        // LUT files, read once.
        let dir = self.settings.engine_config().lut_dir;
        let Some(w) = self.looks.as_mut() else { return };
        for s in &styles {
            if let Style::Lut { path, .. } = s
                && !w.tables.contains_key(path)
            {
                let table = Style::Lut { path: path.clone(), amount: 100 }.table(&dir).map(Arc::new);
                w.tables.insert(path.clone(), table);
            }
        }
        let tables = w.tables.clone();
        w.making = true;
        let task = cx.background_executor().spawn(async move {
            styles.iter().map(|s| (s.clone(), tile(&image, transform.as_deref(), s, &tables))).collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let tiles = task.await;
            let _ = this.update(cx, |v, cx| {
                let Some(w) = v.looks.as_mut() else { return };
                w.making = false;
                let old = std::mem::take(&mut w.tiles);
                w.retired.extend(old.into_iter().map(|(_, i)| (i, 0)));
                w.tiles = tiles;
                w.made_for = Some(key);
                // Something changed meanwhile: again.
                v.looks_make_tiles(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_looks_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let w = self.looks.as_mut()?;
        // Pictures no longer drawn leave the atlas a couple of frames later.
        w.retired.retain_mut(|(img, age)| {
            *age += 1;
            if *age > super::player::RETIRE_AFTER {
                let _ = window.drop_image(img.clone());
                false
            } else {
                true
            }
        });
        if !w.retired.is_empty() {
            window.request_animation_frame();
        }
        let t = self.theme;
        let at = self.looks_at();
        let own = self.looks_own(&at);
        let effective = self.looks_effective(Some(&at));
        let w = self.looks.as_ref()?;
        let amount = w.amount;
        let levels = self.looks_levels();

        let mut level_row = div().flex().flex_wrap().gap_1();
        for (i, (label, a)) in levels.into_iter().enumerate() {
            let on = a == at;
            let set_here = match &a {
                At::Level(l) => self.media_overrides.read().get(l).style.is_some(),
                At::Everything => true,
            };
            level_row = level_row.child(
                chip(t, on, set_here, label).id(SharedString::from(format!("looks-level-{i}"))).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let amount = {
                            let mut e = this.looks_effective(Some(&a)).amount();
                            if e.is_none() {
                                e = this.looks.as_ref().map(|w| w.amount);
                            }
                            e
                        };
                        if let Some(w) = this.looks.as_mut() {
                            w.at = Some(a.clone());
                            if let Some(amount) = amount {
                                w.amount = amount;
                            }
                        }
                        this.looks_tick(cx);
                        cx.notify();
                    },
                )),
            );
        }

        let status = match &own {
            None => format!("Inherits {}", effective.label()),
            Some(s) => format!("Now: {}", s.label()),
        };
        // Dragged, the picture follows at once (laid over by hand); let go,
        // the intensity is kept and the tiles made again.
        let slider = self.slider_with_release(
            "looks-amount",
            f32::from(amount) / 100.,
            false,
            t,
            |this, f, _, cx| {
                let a = ((f * 20.).round() * 5.).clamp(0., 100.) as u8;
                if let Some(w) = this.looks.as_mut()
                    && w.amount != a
                {
                    w.amount = a;
                    let at = this.looks_at();
                    if let Some(own) = this.looks_own(&at)
                        && own.amount().is_some()
                        && this.sequence.is_none()
                        && this.playing_style().same_look(&own)
                    {
                        this.set_look_now(&own.with_amount(a), true, cx);
                    }
                    cx.notify();
                }
            },
            Some(std::rc::Rc::new(|this, _, _, cx| {
                let Some(amount) = this.looks.as_ref().map(|w| w.amount) else { return };
                let at = this.looks_at();
                match this.looks_own(&at) {
                    Some(own) if own.amount().is_some_and(|a| a != amount) => {
                        this.looks_set(&at, Some(own.with_amount(amount)), cx)
                    }
                    // Nothing of its own changed: let go of the look held.
                    _ if this.sequence.is_none() => {
                        let style = this.playing_style();
                        this.set_look_now(&style, false, cx)
                    }
                    _ => {}
                }
                this.looks_make_tiles(cx);
                cx.notify();
            })),
            cx,
        );

        let mut grid = div().flex().flex_wrap().gap_2().p_2();
        let inherit = matches!(at, At::Level(_));
        if inherit {
            grid = grid.child(
                div()
                    .id("looks-inherit")
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_size(px(12.))
                    .cursor_pointer()
                    .when(own.is_none(), |d| d.bg(t.accent_soft))
                    .hover(|d| d.bg(t.hover))
                    .child(format!("Inherit ({})", self.looks_inherited(&at).label()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let at = this.looks_at();
                        this.looks_set(&at, None, cx);
                    })),
            );
        }
        // Sections, each folded by a click on its name: NAVP's own looks,
        // the folder opened, a LUT in use from elsewhere.
        let opened = self.settings.creative_lut_folder.clone();
        let mut section: Option<&'static str> = None;
        for (i, (style, image)) in w.tiles.iter().enumerate() {
            let (key, title) = match style {
                Style::Lut { path, .. } => {
                    let dir = path.parent();
                    let name = dir.and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned());
                    let key = if dir.is_some() && dir == opened.as_deref() { "folder" } else { "other" };
                    (key, format!("LUTs in {}", name.unwrap_or_default()))
                }
                _ => ("internal", "Internal LUTs".to_owned()),
            };
            let folded = self.settings.creative_looks_folded.iter().any(|k| k == key);
            if section != Some(key) {
                section = Some(key);
                grid = grid.child(
                    div()
                        .id(SharedString::from(format!("looks-section-{key}")))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_1()
                        .pt_1()
                        .text_size(px(11.))
                        .text_color(t.text_dim)
                        .cursor_pointer()
                        .hover(|d| d.text_color(t.text))
                        .child(if folded { "▸" } else { "▾" })
                        .child(title)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let folded = &mut this.settings.creative_looks_folded;
                            if let Some(i) = folded.iter().position(|k| k == key) {
                                folded.remove(i);
                            } else {
                                folded.push(key.to_owned());
                            }
                            this.settings.save();
                            cx.notify();
                        })),
                );
            }
            if folded {
                continue;
            }
            let selected = own.as_ref().is_some_and(|o| o.same_look(style));
            let name = style.name().trim_matches(['“', '”']).to_owned();
            let style = style.clone();
            grid = grid.child(
                div()
                    .id(SharedString::from(format!("looks-tile-{i}")))
                    .w(px(TILE_W))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded_md()
                    .cursor_pointer()
                    .border_2()
                    .border_color(if selected { t.accent } else { gpui::transparent_black() })
                    .hover(|d| d.bg(t.hover))
                    .child(
                        img(image.clone())
                            .w(px(TILE_W - 8.))
                            .h(px((TILE_W - 8.) * 9. / 16.))
                            .object_fit(ObjectFit::Contain),
                    )
                    .child(div().text_size(px(12.)).truncate().child(name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let amount = this.looks.as_ref().map_or(DEFAULT_AMOUNT, |w| w.amount);
                        let at = this.looks_at();
                        let value = if style == Style::Off { Style::Off } else { style.with_amount(amount) };
                        this.looks_set(&at, Some(value), cx);
                        this.looks_make_tiles(cx);
                    })),
            );
        }
        if w.tiles.is_empty() {
            grid = grid.child(div().p_4().text_color(t.text_dim).child(if self.looks_file().is_some() {
                "Reading the picture…"
            } else {
                "Nothing playing"
            }));
        }

        let scroll = w.scroll.clone();
        let menubar = if self.menubar_visible(window) { 34. } else { 8. };
        // Down to the control bar (when it is in this window), not over it.
        let bar = self.control_bounds.get();
        let bottom = if !self.controls_detached() && bar.size.height > px(0.) {
            f32::from(bar.top()) - 8.
        } else {
            f32::from(window.viewport_size().height) - 8.
        };
        let height = (bottom - menubar).max(200.);
        Some(
            deferred(
                div()
                    .id("looks-window")
                    .absolute()
                    .top(px(menubar))
                    .right(px(8.))
                    .w(px(PANEL_W))
                    .max_h(px(height))
                    .flex()
                    .flex_col()
                    .bg(t.popup)
                    .border_1()
                    .border_color(t.border)
                    .rounded_lg()
                    .shadow_lg()
                    .text_color(t.text)
                    .text_size(px(13.))
                    .occlude()
                    // (It hides the window beneath from the pointer: a held
                    // slider follows it here.)
                    .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, window, cx| {
                        this.handle_drag_move(ev, window, cx);
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .px_3()
                            .pt_2()
                            .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child("Creative Looks"))
                            .child(
                                div()
                                    .id("looks-close")
                                    .px_2()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .hover(|d| d.bg(t.hover))
                                    .child("✕")
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_looks_window(cx))),
                            ),
                    )
                    .child(div().px_3().pt_2().child(level_row))
                    .child(div().px_3().pt_1().text_size(px(11.)).text_color(t.text_dim).child(status))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .pt_1()
                            .child(div().text_size(px(12.)).child("Intensity"))
                            .child(div().flex_1().child(slider))
                            .child(div().w(px(36.)).text_size(px(12.)).text_right().child(format!("{amount}%"))),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id("looks-grid")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&scroll)
                                    .child(grid),
                            )
                            .child(super::widgets::scrollbar("looks-bar", &scroll, t)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(t.border)
                            .child(self.text_button(
                                "looks-folder",
                                "Open LUT folder…",
                                false,
                                |this, _, _, cx| this.looks_pick_folder(cx),
                                cx,
                            ))
                            .when(self.settings.creative_lut_folder.is_some(), |d| {
                                d.child(self.text_button(
                                    "looks-folder-close",
                                    "Close LUT folder",
                                    false,
                                    |this, _, _, cx| {
                                        this.settings.creative_lut_folder = None;
                                        this.settings.save();
                                        this.looks_make_tiles(cx);
                                        cx.notify();
                                    },
                                    cx,
                                ))
                            }),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn looks_inherited(&self, at: &At) -> Style {
        let general = self.settings.creative_style.clone();
        match (at, self.looks_file()) {
            (At::Level(level), Some(file)) => {
                self.media_overrides.read().inherited(&file, level).style.unwrap_or(general)
            }
            _ => general,
        }
    }

    fn looks_pick_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Show the LUTs of this folder".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(p))) = rx.await
                && let Some(dir) = p.into_iter().next()
            {
                let _ = this.update(cx, |v, cx| {
                    v.settings.creative_lut_folder = Some(dir);
                    v.settings.save();
                    v.looks_make_tiles(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

fn chip(t: Theme, on: bool, set_here: bool, label: String) -> Div {
    div()
        .px_2()
        .py(px(2.))
        .rounded_md()
        .text_size(px(12.))
        .cursor_pointer()
        .border_1()
        .border_color(if on { t.accent } else { t.border })
        .when(on, |d| d.bg(t.accent_soft))
        .when(!set_here, |d| d.text_color(t.text_dim))
        .hover(|d| d.bg(t.hover))
        .child(label)
}

/// `image` (RGBA, untransformed) through the transform and `style`, as a
/// picture to draw (BGRA).
fn tile(
    image: &RgbaImage,
    transform: Option<&CpuLut>,
    style: &Style,
    tables: &std::collections::HashMap<PathBuf, Option<Arc<CpuLut>>>,
) -> Arc<RenderImage> {
    // The look as a table: NAVP's computed (as its file would be), a
    // file's mixed with the picture by the intensity.
    let look: Option<(Arc<CpuLut>, f32)> = match style {
        Style::Off => None,
        Style::Builtin { look, amount } => {
            let k = Look::strength(*amount);
            let look = *look;
            Some((Arc::new(CpuLut::from_fn(33, |d| look.apply_at(d.map(f64::from), k).map(|c| c as f32))), 1.0))
        }
        Style::Lut { path, amount } => tables.get(path).cloned().flatten().map(|t| (t, f32::from(*amount) / 100.)),
    };
    let mut out = image.clone();
    let px: &mut [u8] = &mut out;
    for p in px.as_chunks_mut::<4>().0 {
        let mut c = [p[0], p[1], p[2]].map(|v| f32::from(v) / 255.);
        if let Some(t) = transform {
            c = t.sample(c).map(|v| v.clamp(0., 1.));
        }
        if let Some((t, m)) = &look {
            let o = t.sample(c);
            c = [0, 1, 2].map(|i| c[i] + (o[i] - c[i]) * m);
        }
        let [r, g, b] = c.map(|v| (v.clamp(0., 1.) * 255.).round() as u8);
        // BGRA, as pictures are drawn.
        p[0] = b;
        p[1] = g;
        p[2] = r;
        p[3] = 255;
    }
    Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(out)]))
}
