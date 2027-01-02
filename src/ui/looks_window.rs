//! The looks window (Video › Creative Looks…): the picture shown, through
//! every creative look side by side, for the level chosen (this file, its
//! folder… or everything), with one intensity for the look. It floats over
//! the picture's right side and leaves it visible and playing.

use super::player::PlayerView;
use super::theme::Theme;
use crate::engine::MediaSource;
use crate::engine::color::{CpuLut, Style};
use crate::engine::looks::{DEFAULT_AMOUNT, Look};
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
/// Heights in the list (to size the panel): a section's name, a line of
/// text, a tile (picture, name, padding, border); and everything above the list.
const SECTION_H: f32 = 22.;
const LINE_H: f32 = 24.;
const TILE_H: f32 = (TILE_W - 8.) * 9. / 16. + 30.;
const TOP_H: f32 = 150.;
/// While playing, the picture is taken again this often.
const PLAYING_EVERY: Duration = Duration::from_secs(3);
/// At most this many LUT files of a folder are shown.
const FOLDER_MOST: usize = 60;

/// Where the looks window sets the look (the levels every inherited
/// setting has: `levels`).
pub(super) use super::levels::At;

/// The creative look, as an inherited setting.
fn look_own(o: &crate::media_overrides::Overrides) -> Option<Style> {
    o.style.clone()
}
fn look_global(s: &crate::settings::Settings) -> Style {
    s.creative_style.clone()
}
fn look_describe(v: &PlayerView, s: &Style) -> String {
    v.look_label(s)
}
const LOOK: super::levels::Inherited<Style> = super::levels::Inherited {
    a: "a look",
    the: "the look",
    own: look_own,
    global: look_global,
    describe: look_describe,
};

/// A section of the window (see `PlayerView::looks_sections`).
#[derive(Clone, PartialEq)]
pub(super) enum Section {
    Internal,
    /// `Settings::creative_lut_folders[i]`.
    Folder(usize),
    /// The LUT in use, in none of the folders.
    Other(PathBuf),
}

/// A picture taken: file, time, pixels, the file's transform.
/// (file, time, picture, transform, backdrop beneath transparent pictures)
type Taken = (PathBuf, f64, Arc<RgbaImage>, Option<Arc<CpuLut>>, crate::engine::Backdrop);

/// The window's tabs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Looks,
    /// The picture's color and enhancement (`picture_adjust`).
    Picture,
    /// The color transform, exposure and deinterlacing (`interpret_panel`).
    Interpret,
}

pub(super) struct LooksWindow {
    pub(super) tab: Tab,
    at: Option<At>,
    /// The file `at` was chosen for: another file starts at its own level.
    at_file: Option<PathBuf>,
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
    /// Folded to its tabs' row (the bar button left of ✕), the picture
    /// free beneath it.
    folded: bool,
}

impl Default for LooksWindow {
    fn default() -> Self {
        Self {
            tab: Tab::Looks,
            at: None,
            at_file: None,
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
            folded: false,
        }
    }
}

impl PlayerView {
    pub(super) fn looks_file(&self) -> Option<PathBuf> {
        // In a sequence, the chosen camera's file (its tile's in the grid).
        self.sequence_chosen_player().with_state(|s| match &s.source {
            Some(MediaSource::File(p)) if s.video.is_some() => Some(p.clone()),
            _ => None,
        })
    }

    /// Opens the window on `tab`, switches to it, or closes the window
    /// when it shows it already.
    pub(super) fn show_looks_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        match self.looks.as_mut() {
            Some(w) if w.tab != tab => {
                w.tab = tab;
                cx.notify();
            }
            Some(_) => self.toggle_looks_window(cx),
            None => {
                self.toggle_looks_window(cx);
                if let Some(w) = self.looks.as_mut() {
                    w.tab = tab;
                }
            }
        }
    }

    pub(super) fn toggle_looks_window(&mut self, cx: &mut Context<Self>) {
        if self.looks.take().is_none() {
            // The one folder kept before several could be.
            if let Some(dir) = self.settings.creative_lut_folder.take() {
                if !self.settings.creative_lut_folders.iter().any(|f| f.path == dir) {
                    self.settings.creative_lut_folders.push(crate::settings::LutFolder { path: dir, name: None });
                }
                self.settings.save();
            }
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
        self.chain_levels(self.looks_file().as_deref())
    }

    /// The level edited: the one chosen (while it is in the chain), else
    /// the file.
    fn looks_at(&self) -> At {
        let levels = self.looks_levels();
        let chosen = self
            .looks
            .as_ref()
            .map(|w| super::levels::Chosen { at: w.at.clone(), file: w.at_file.clone() })
            .unwrap_or_default();
        self.chain_at(&levels, &chosen, self.looks_file().as_deref(), &LOOK)
    }

    /// A level's own look (None: it inherits).
    fn looks_own(&self, at: &At) -> Option<Style> {
        self.chain_own(at, &LOOK)
    }

    /// The look that applies at `at` (the level edited when None).
    pub(super) fn looks_effective(&self, at: Option<&At>) -> Style {
        let at = at.cloned().unwrap_or_else(|| self.looks_at());
        self.chain_effective(&self.looks_levels(), &at, &LOOK)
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
        let look = self.sequence_chosen_player().set_look(style, held);
        // A grid camera's own picture, or the main one.
        if crate::engine::gpu_looks() && !self.sequence_set_chosen_tile_look(look.clone()) && self.frame.is_some() {
            self.frame_look = look;
        }
        if crate::engine::gpu_looks() {
            self.picture.update(cx, |_, cx| cx.notify());
        }
        // The seek bar's pictures with it, in the same frame.
        self.thumbnails.held_look = held.then(|| style.clone());
        cx.notify();
    }

    /// The creative look the file playing has now (its own settings, else
    /// Preferences').
    pub(super) fn playing_style(&self) -> Style {
        self.looks_file()
            .and_then(|file| crate::engine::media_settings::resolve(&file).style)
            .unwrap_or_else(|| self.settings.creative_style.clone())
    }

    /// The sections of the window: NAVP's looks, each folder of LUTs, and
    /// the LUT in use when it is in none of them.
    fn looks_sections(&self) -> Vec<Section> {
        let mut out = vec![Section::Internal];
        out.extend((0..self.settings.creative_lut_folders.len()).map(Section::Folder));
        if let Style::Lut { path, .. } = self.looks_effective(None)
            && !self.settings.creative_lut_folders.iter().any(|f| Some(f.path.as_path()) == path.parent())
        {
            out.push(Section::Other(path));
        }
        out
    }

    fn section_key(&self, section: &Section) -> String {
        match section {
            Section::Internal => "internal".into(),
            Section::Folder(i) => {
                format!(
                    "folder:{}",
                    self.settings
                        .creative_lut_folders
                        .get(*i)
                        .map(|f| f.path.display().to_string())
                        .unwrap_or_default()
                )
            }
            Section::Other(_) => "other".into(),
        }
    }

    /// The section open (one at a time, so only its previews are made): the
    /// one chosen, else the one with the look in use.
    fn looks_open(&self) -> Option<Section> {
        let sections = self.looks_sections();
        if let Some(key) = &self.settings.creative_looks_open {
            return sections.into_iter().find(|s| self.section_key(s) == *key);
        }
        let in_use = match self.looks_effective(None) {
            Style::Lut { path, .. } => path.parent().map(std::path::Path::to_path_buf),
            _ => None,
        };
        let found = sections.iter().find(|s| match s {
            Section::Folder(i) => {
                in_use.is_some() && self.settings.creative_lut_folders.get(*i).map(|f| &f.path) == in_use.as_ref()
            }
            Section::Other(_) => true,
            Section::Internal => false,
        });
        Some(found.cloned().unwrap_or(Section::Internal))
    }

    /// The looks of the section open, at the window's intensity.
    fn looks_offered(&self, amount: u8) -> Vec<Style> {
        match self.looks_open() {
            None => Vec::new(),
            Some(Section::Internal) => {
                let mut out = vec![Style::Off];
                out.extend(Look::ALL.map(|look| Style::Builtin { look, amount }));
                out
            }
            Some(Section::Folder(i)) => {
                let Some(folder) = self.settings.creative_lut_folders.get(i) else { return Vec::new() };
                let mut found: Vec<PathBuf> = std::fs::read_dir(&folder.path)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cube")))
                    .collect();
                found.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
                found.truncate(FOLDER_MOST);
                found.into_iter().map(|path| Style::Lut { path, amount }).collect()
            }
            Some(Section::Other(path)) => vec![Style::Lut { path, amount }],
        }
    }

    /// Opens `section` (the one open folds), or folds it when open.
    pub(super) fn looks_toggle_section(&mut self, section: &Section, cx: &mut Context<Self>) {
        let key = self.section_key(section);
        let open = self.looks_open().map(|s| self.section_key(&s));
        self.settings.creative_looks_open = Some(if open.as_ref() == Some(&key) { String::new() } else { key });
        self.settings.save();
        if let Some(w) = self.looks.as_mut() {
            w.scroll.set_offset(point(px(0.), px(0.)));
        }
        self.looks_make_tiles(cx);
        cx.notify();
    }

    fn looks_remove_folder(&mut self, i: usize, cx: &mut Context<Self>) {
        if i >= self.settings.creative_lut_folders.len() {
            return;
        }
        let key = self.section_key(&Section::Folder(i));
        self.settings.creative_lut_folders.remove(i);
        if self.settings.creative_looks_open.as_ref() == Some(&key) {
            self.settings.creative_looks_open = Some(String::new());
        }
        self.settings.save();
        self.looks_make_tiles(cx);
        cx.notify();
    }

    /// The name typed for the folder of LUTs renamed (empty: its own).
    pub(super) fn looks_rename_folder(&mut self, i: usize, name: &str, cx: &mut Context<Self>) {
        let Some(folder) = self.settings.creative_lut_folders.get_mut(i) else { return };
        let name = name.trim();
        let own = folder.path.file_name().map(|n| n.to_string_lossy().into_owned());
        folder.name = (!name.is_empty() && Some(name) != own.as_deref()).then(|| name.to_owned());
        self.settings.save();
        cx.notify();
    }

    /// From `tick`: takes the picture again when it changed and makes the
    /// tiles.
    pub(super) fn looks_tick(&mut self, cx: &mut Context<Self>) {
        if self.looks.is_none() {
            return;
        }
        // Another file: its own level is chosen, with its look's intensity.
        let file = self.looks_file();
        if self.looks.as_ref().is_some_and(|w| w.at_file != file) {
            let amount = self.looks_effective(self.looks_levels().first().map(|(_, a)| a)).amount();
            if let Some(w) = self.looks.as_mut() {
                w.at = None;
                w.at_file = file;
                if let Some(amount) = amount {
                    w.amount = amount;
                }
            }
            cx.notify();
        }
        self.looks_fetch(cx);
        self.looks_make_tiles(cx);
    }

    fn looks_fetch(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.looks_file() else { return };
        let player = self.sequence_chosen_player();
        let pos = player.position();
        let playing = !player.paused();
        let frame = 1.0 / player.with_state(|s| s.video.as_ref().map_or(25.0, |v| v.fps.max(1.0)));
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
            // Transparent pictures: the tiles lay them over the file's backdrop.
            let backdrop = crate::engine::alpha::backdrop_for(&file);
            anyhow::Ok((file, pos, Arc::new(small), transform, backdrop))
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
        let Some((_, time, image, transform, backdrop)) = w.picture.clone() else { return };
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
            styles
                .iter()
                .map(|s| (s.clone(), tile(&image, transform.as_deref(), s, &tables, backdrop)))
                .collect::<Vec<_>>()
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
        match w.tab {
            Tab::Looks => {}
            Tab::Picture => {
                let (content, wanted) = self.picture_panel(cx);
                return Some(self.looks_frame(window, wanted, vec![content], cx));
            }
            Tab::Interpret => {
                let (content, wanted) = self.interpret_panel(cx);
                return Some(self.looks_frame(window, wanted, vec![content], cx));
            }
        }
        let t = self.theme;
        let at = self.looks_at();
        let own = self.looks_own(&at);
        let effective = self.looks_effective(Some(&at));
        let w = self.looks.as_ref()?;
        let amount = w.amount;
        let levels = self.looks_levels();

        // The chain of levels from the file to Global, and the switch that
        // takes the look from above (`levels`, as every inherited setting).
        let choose: super::levels::ChooseFn = std::rc::Rc::new(|this, a, cx| {
            let amount = this.looks_effective(Some(&a)).amount().or_else(|| this.looks.as_ref().map(|w| w.amount));
            let file = this.looks_file();
            if let Some(w) = this.looks.as_mut() {
                w.at = Some(a);
                w.at_file = file;
                if let Some(amount) = amount {
                    w.amount = amount;
                }
            }
            this.looks_tick(cx);
            cx.notify();
        });
        let switch: super::levels::SwitchFn = std::rc::Rc::new(|this, cx| {
            let at = this.looks_at();
            let value = if this.looks_own(&at).is_some() { None } else { Some(this.looks_from_above(&at).1) };
            this.looks_set(&at, value, cx);
        });
        let chain = self.chain_row("looks", &levels, &at, &LOOK, choose, switch, cx);
        let at_label = levels.iter().find(|(_, a)| *a == at).map(|(l, _)| l.clone()).unwrap_or_default();
        let (from_label, _) = self.looks_from_above(&at);
        let level_row = div().flex().items_center().gap(px(6.)).child(chain).child(div().flex_1()).child(
            icon_chip(
                "looks-add-folder",
                t,
                false,
                true,
                crate::icons::Icon::Add,
                "Add LUT folder… (each subfolder with LUTs comes as a folder of its own)".into(),
            )
            .on_click(cx.listener(|this, _, _, cx| this.looks_pick_folder(cx))),
        );

        let status = match &own {
            None => format!("{at_label}: {} (from {from_label})", self.look_label(&effective)),
            Some(s) => format!("{at_label}: {}", self.look_label(s)),
        };
        // Dragged, the picture follows at once (laid over by hand); let go,
        // the intensity is kept and the tiles made again.
        let slider = self.slider_with_release(
            "looks-amount",
            f32::from(amount) / 100.,
            false,
            t,
            |this, f, _, cx| {
                let a = (f * 100.).round().clamp(0., 100.) as u8;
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

        // As wide as the panel, in pixels: inside the scroll area a
        // percentage has nothing to go by, so a long folder name widened it
        // and section names shared a row with the tiles.
        const GRID_W: f32 = PANEL_W - 12.;
        let mut grid = div().w(px(GRID_W)).flex_none().flex().flex_wrap().gap_2().p_2();
        // Sections, one open at a time (only its previews are made): NAVP's
        // own looks, each folder of LUTs, a LUT in use from elsewhere.
        let open = self.looks_open();
        let offered = self.looks_offered(amount);
        // Tiles of these looks at another intensity (being made again for
        // the new one) stay until the new ones come: the panel doesn't
        // change size or blink meanwhile.
        let ready = w.made_for.as_ref().is_some_and(|(_, _, styles)| *styles == offered)
            || (!offered.is_empty()
                && w.tiles.len() == offered.len()
                && w.tiles.iter().zip(&offered).all(|((a, _), b)| a.same_look(b)));
        // The list's height, so the panel is as tall as it needs, down to
        // the control bar at most (a height only capped let the list shrink
        // and scroll with room left below it).
        let mut list_h = 16.;
        for (n, section) in self.looks_sections().into_iter().enumerate() {
            list_h += SECTION_H + 8.;
            let is_open = open.as_ref() == Some(&section);
            let (title, path) = match &section {
                Section::Internal => ("Internal LUTs".to_owned(), None),
                Section::Folder(i) => {
                    let f = &self.settings.creative_lut_folders[*i];
                    (f.label(), Some(f.path.display().to_string()))
                }
                Section::Other(p) => ("LUT in use".to_owned(), p.parent().map(|d| d.display().to_string())),
            };
            let mut header = div()
                .id(SharedString::from(format!("looks-section-{n}")))
                // A row of its own.
                .w(px(GRID_W - 16.))
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .pt_1()
                .text_size(px(12.))
                .text_color(if is_open { t.text } else { t.text_dim })
                .cursor_pointer()
                .hover(|d| d.text_color(t.text))
                .child(div().flex_none().w(px(10.)).child(if is_open { "▾" } else { "▸" }))
                .when_some(path, |d, p| {
                    // A name cut short comes whole in the tooltip too.
                    let tip = if super::widgets::too_wide(window, &title, px(12.), px(GRID_W - 16. - 10. - 60.)) {
                        format!("{title}\n{p}")
                    } else {
                        p
                    };
                    d.tooltip(super::widgets::tooltip(tip, t))
                })
                .child(div().flex_1().min_w_0().truncate().child(title));
            // Only on the folder open: the others can't be closed or renamed
            // by a slip.
            if let Section::Folder(i) = section
                && is_open
            {
                header = header
                    .child(
                        small_button(
                            SharedString::from(format!("looks-rename-{n}")),
                            t,
                            crate::icons::Icon::Rename,
                            "Rename",
                        )
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.lut_folder_renamed = Some(i);
                            this.show_dialog(super::dialogs::Dialog::RenameLutFolder, w, cx);
                        })),
                    )
                    .child(
                        small_button(
                            SharedString::from(format!("looks-remove-{n}")),
                            t,
                            crate::icons::Icon::WindowClose,
                            "Remove from the list (the folder stays)",
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.looks_remove_folder(i, cx))),
                    );
            }
            let toggled = section.clone();
            grid =
                grid.child(header.on_click(cx.listener(move |this, _, _, cx| this.looks_toggle_section(&toggled, cx))));
            if !is_open {
                continue;
            }
            if !ready {
                list_h += LINE_H + 8.;
                grid = grid.child(
                    div()
                        .w(px(GRID_W - 16.))
                        .flex_none()
                        .px_2()
                        .py_1()
                        .text_size(px(12.))
                        .text_color(t.text_dim)
                        .child(if w.picture.is_none() {
                            if self.looks_file().is_some() { "Reading the picture…" } else { "Nothing playing" }
                        } else if offered.is_empty() {
                            "No .cube files here"
                        } else {
                            "Making previews…"
                        }),
                );
                continue;
            }
            list_h += (w.tiles.len().div_ceil(2) as f32) * (TILE_H + 8.);
            if offered.is_empty() {
                list_h += LINE_H + 8.;
                grid = grid.child(
                    div()
                        .w(px(GRID_W - 16.))
                        .flex_none()
                        .px_2()
                        .py_1()
                        .text_size(px(12.))
                        .text_color(t.text_dim)
                        .child("No .cube files here"),
                );
            }
            for (i, (style, image)) in w.tiles.iter().enumerate() {
                let selected = own.as_ref().is_some_and(|o| o.same_look(style));
                let name = style.name().trim_matches(['“', '”']).to_owned();
                // Cut short by the tile: whole in a tooltip.
                let cut = super::widgets::too_wide(window, &name, px(12.), px(TILE_W - 8.));
                let tip = cut.then(|| name.clone());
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
                        .when_some(tip, |d, tip| d.tooltip(super::widgets::tooltip(tip, t)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let amount = this.looks.as_ref().map_or(DEFAULT_AMOUNT, |w| w.amount);
                            let at = this.looks_at();
                            let value = if style == Style::Off { Style::Off } else { style.with_amount(amount) };
                            this.looks_set(&at, Some(value), cx);
                            this.looks_make_tiles(cx);
                        })),
                );
            }
        }
        let scroll = w.scroll.clone();
        let content = vec![
            div().px_3().pt_2().child(level_row).into_any_element(),
            div().px_3().pt_1().text_size(px(11.)).text_color(t.text_dim).child(status).into_any_element(),
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .pt_1()
                .child(div().text_size(px(12.)).child("Intensity"))
                .child(div().flex_1().child(slider))
                .child(div().w(px(36.)).text_size(px(12.)).text_right().child(format!("{amount}%")))
                .into_any_element(),
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(div().id("looks-grid").size_full().overflow_y_scroll().track_scroll(&scroll).child(grid))
                .child(super::widgets::scrollbar("looks-bar", &scroll, t))
                .into_any_element(),
        ];
        Some(self.looks_frame(window, TOP_H + list_h, content, cx))
    }

    /// The window's frame: at the picture's right, as tall as `wanted`
    /// down to the control bar at most, its tabs and close button above
    /// `content`.
    fn looks_frame(
        &self,
        window: &mut Window,
        wanted: f32,
        content: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let menubar = if self.menubar_visible(window) { 34. } else { 8. };
        // Down to the control bar (when it is in this window), not over it.
        let bar = self.control_bounds.get();
        let bottom = if !self.controls_detached() && bar.size.height > px(0.) {
            f32::from(bar.top()) - 8.
        } else {
            f32::from(window.viewport_size().height) - 8.
        };
        let height = wanted.min((bottom - menubar).max(200.));
        let current = self.looks.as_ref().map_or(Tab::Looks, |w| w.tab);
        let folded = self.looks.as_ref().is_some_and(|w| w.folded);
        let tab = |id: &'static str, label: &'static str, which: Tab| {
            let on = current == which;
            div()
                .id(id)
                .px_2()
                .py(px(3.))
                .rounded_md()
                .cursor_pointer()
                .font_weight(if on { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                .text_color(if on { t.text } else { t.text_dim })
                .when(on, |d| d.bg(t.accent_soft))
                .when(!on, |d| d.hover(|d| d.bg(t.hover).text_color(t.text)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    // A tab opens a folded window too.
                    if let Some(w) = this.looks.as_mut() {
                        w.tab = which;
                        w.folded = false;
                    }
                    this.looks_tick(cx);
                    cx.notify();
                }))
        };
        deferred(
            div()
                .id("looks-window")
                .absolute()
                .top(px(menubar))
                .right(px(8.))
                .w(px(PANEL_W))
                .when(!folded, |d| d.h(px(height)))
                .when(folded, |d| d.pb_2())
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
                        .gap_1()
                        .px_2()
                        .pt_2()
                        .child(tab("looks-tab-looks", "Creative Looks", Tab::Looks))
                        .child(tab("looks-tab-picture", "Picture", Tab::Picture))
                        .child(tab("looks-tab-interpret", "Interpret", Tab::Interpret))
                        .child(div().flex_1())
                        .child(
                            div()
                                .id("looks-fold")
                                .size(px(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .cursor_pointer()
                                .hover(|d| d.bg(t.hover))
                                .when(folded, |d| d.bg(t.accent_soft))
                                .child(super::widgets::icon(crate::icons::Icon::FoldPanel, px(14.), t.text_dim))
                                .tooltip(super::widgets::tooltip(if folded { "Unfold" } else { "Fold to the tabs" }, t))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(w) = this.looks.as_mut() {
                                        w.folded = !w.folded;
                                    }
                                    cx.notify();
                                })),
                        )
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
                .when(!folded, |d| d.children(content)),
        )
        .with_priority(1)
        .into_any_element()
    }

    /// A look as the window names it: a LUT file's title (or name) with its
    /// folder after it, as the folder is named in the window.
    fn look_label(&self, style: &Style) -> String {
        let Style::Lut { path, .. } = style else { return style.label() };
        let dir = path.parent();
        let folder = self
            .settings
            .creative_lut_folders
            .iter()
            .find(|f| Some(f.path.as_path()) == dir)
            .map(crate::settings::LutFolder::label)
            .or_else(|| dir.and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()));
        match folder {
            Some(f) => format!("{} ({f})", style.label()),
            None => style.label(),
        }
    }

    /// Where a level without a look of its own takes one from: the nearest
    /// level above it with one, else Global (Preferences); its name and
    /// the look.
    fn looks_from_above(&self, at: &At) -> (String, Style) {
        self.chain_from_above(&self.looks_levels(), at, &LOOK)
    }

    /// Adds a folder of LUTs: a pack of them in subfolders, each with .cube
    /// files, comes as folders of their own (no tree of folders in the list).
    pub(super) fn looks_add_folder(&mut self, dir: &std::path::Path, cx: &mut Context<Self>) {
        let folders = &mut self.settings.creative_lut_folders;
        let mut first = None;
        for dir in lut_folders_in(dir) {
            let i = folders.iter().position(|f| f.path == dir).unwrap_or_else(|| {
                folders.push(crate::settings::LutFolder { path: dir, name: None });
                folders.len() - 1
            });
            first.get_or_insert(i);
        }
        let Some(i) = first else { return };
        // The (first) folder added is the one open.
        self.settings.creative_looks_open = Some(self.section_key(&Section::Folder(i)));
        self.settings.save();
        self.looks_make_tiles(cx);
        cx.notify();
    }

    fn looks_pick_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add LUT folder (its subfolders with LUTs come too)".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(p))) = rx.await
                && let Some(dir) = p.into_iter().next()
            {
                let _ = this.update(cx, |v, cx| v.looks_add_folder(&dir, cx));
            }
        })
        .detach();
    }
}

/// The folders a folder chosen as LUTs brings: itself when it has .cube
/// files, and each folder below it that has (three levels down, at most 64,
/// by name); the folder itself when none has any (it shows "No .cube files").
fn lut_folders_in(dir: &std::path::Path) -> Vec<PathBuf> {
    fn has_cubes(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
            e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("cube"))
                && e.file_type().is_ok_and(|t| !t.is_dir())
        })
    }
    fn walk(dir: &std::path::Path, depth: usize, out: &mut Vec<PathBuf>) {
        if out.len() >= 64 {
            return;
        }
        if has_cubes(dir) {
            out.push(dir.to_path_buf());
        }
        if depth == 0 {
            return;
        }
        let mut subs: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .filter(|p| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
            .collect();
        subs.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
        for sub in subs {
            walk(&sub, depth - 1, out);
        }
    }
    let mut out = Vec::new();
    walk(dir, 3, &mut out);
    if out.is_empty() {
        out.push(dir.to_path_buf());
    }
    out
}

/// A level's button: its icon, accented when chosen, dim when the level
/// only inherits.
fn icon_chip(
    id: impl Into<ElementId>,
    t: Theme,
    on: bool,
    set_here: bool,
    icon: crate::icons::Icon,
    tip: String,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .cursor_pointer()
        .when(on, |d| d.bg(t.accent_soft))
        .when(!on, |d| d.hover(|s| s.bg(t.hover)))
        .child(super::widgets::icon(icon, px(15.), if on || set_here { t.text } else { t.text_dim }))
        .tooltip(super::widgets::tooltip(tip, t))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// A small icon button in a section's header (it doesn't fold the section).
fn small_button(id: impl Into<ElementId>, t: Theme, icon: crate::icons::Icon, tip: &str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .child(super::widgets::icon(icon, px(13.), t.text_dim))
        .tooltip(super::widgets::tooltip(tip.to_owned(), t))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// `image` (RGBA, untransformed) through the transform and `style`, as a
/// picture to draw (BGRA).
fn tile(
    image: &RgbaImage,
    transform: Option<&CpuLut>,
    style: &Style,
    tables: &std::collections::HashMap<PathBuf, Option<Arc<CpuLut>>>,
    backdrop: crate::engine::Backdrop,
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
    }
    // Over the backdrop after the look, which leaves the backdrop as it is.
    let (w, h) = out.dimensions();
    crate::engine::alpha::flatten_bgra(&mut out, w, h, backdrop);
    Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(out)]))
}

#[cfg(test)]
mod tests {
    use super::lut_folders_in;

    #[test]
    fn a_pack_of_lut_folders_comes_as_folders() {
        let root = std::env::temp_dir().join(format!("navp-lut-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (dir, file) in [("b", "x.cube"), ("a", "y.CUBE"), ("a/deeper", "z.cube"), ("docs", "readme.txt")] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join(file), "").unwrap();
        }
        let found = lut_folders_in(&root);
        assert_eq!(found, vec![root.join("a"), root.join("a/deeper"), root.join("b")]);
        // A folder of LUTs alone is itself.
        assert_eq!(lut_folders_in(&root.join("b")), vec![root.join("b")]);
        // None anywhere: the folder itself.
        assert_eq!(lut_folders_in(&root.join("docs")), vec![root.join("docs")]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
