//! Playing an image sequence (`crate::image_sequence`): its own frame rate
//! and loop, kept in its timeline file.

use super::menu::OpenMenu;
use super::player::PlayerView;
use super::widgets::icon;
use crate::engine::MediaSource;
use crate::icons::Icon;
use crate::image_sequence::{self, ImageSequence};
use gpui::{AnyElement, Context, SharedString, anchored, canvas, div, prelude::*, px};
use std::path::{Path, PathBuf};

impl PlayerView {
    /// The image sequence playing, and its timeline file.
    pub(super) fn current_image_sequence(&self) -> Option<(PathBuf, ImageSequence)> {
        let MediaSource::File(path) = self.player.with_state(|s| s.source.clone())? else { return None };
        image_sequence::read(&path).map(|seq| (path, seq))
    }

    /// A sequence starts with its own loop; leaving sequences brings back
    /// the loop the files had before.
    pub(super) fn image_sequence_loaded(&mut self) {
        match self.current_image_sequence() {
            Some((path, seq)) => {
                // NAVP's own file in its current form (Resolve reads it).
                if let Err(e) = image_sequence::rewrite_if_older(&path) {
                    log::warn!("could not update {}: {e:#}", path.display());
                }
                if self.loop_before_sequences.is_none() {
                    self.loop_before_sequences = Some(self.loop_file);
                }
                self.loop_file = seq.looped;
            }
            None => {
                if let Some(before) = self.loop_before_sequences.take() {
                    self.loop_file = before;
                }
            }
        }
    }

    /// Loop File turned on or off while a sequence of NAVP's plays: the
    /// sequence keeps it.
    pub(super) fn image_sequence_loop_changed(&mut self) {
        if let Some((path, seq)) = self.current_image_sequence()
            && seq.looped != self.loop_file
            && image_sequence::navp_made(&path)
            && let Err(e) = image_sequence::write(&path, &ImageSequence { looped: self.loop_file, ..seq })
        {
            log::warn!("could not save the sequence's loop in {}: {e:#}", path.display());
        }
    }

    /// A sequence's own frame rate, written into its file; one playing
    /// goes on at it from the frame it is at.
    pub(super) fn set_image_sequence_rate(&mut self, path: &Path, rate: f64, cx: &mut Context<Self>) {
        let Some(seq) = image_sequence::read(path) else { return };
        if (seq.rate - rate).abs() < 1e-6 {
            return;
        }
        if !image_sequence::navp_made(path) {
            self.osd("This sequence's file is not NAVP's: its frame rate stays", cx);
            return;
        }
        let playing = self.current_image_sequence().is_some_and(|(p, _)| p == path);
        let frame = (self.player.position() * seq.rate).round();
        let new = ImageSequence { rate, ..seq };
        if let Err(e) = image_sequence::write(path, &new) {
            self.osd(format!("Could not change the frame rate: {e:#}"), cx);
            return;
        }
        for item in &mut self.playlist.items {
            if matches!(&item.source, MediaSource::File(p) if p == path) {
                item.duration = Some((new.count + new.hold_frames()) as f64 / rate);
            }
        }
        self.playlist_previews.invalidate(path);
        if playing {
            let paused = self.player.paused();
            self.reset_thumbnails();
            self.player.load(
                MediaSource::File(path.to_path_buf()),
                crate::engine::LoadOptions { start_at: Some(frame / rate), start_paused: paused, ..Default::default() },
            );
        }
        self.osd(format!("{} fps", image_sequence::rate_label(rate)), cx);
        cx.notify();
    }

    /// How long a sequence's last picture stays, written into its file:
    /// the sequence gets that much longer, so the one playing is opened
    /// again where it was.
    pub(super) fn set_image_sequence_hold(&mut self, path: &Path, hold_ms: u32, cx: &mut Context<Self>) {
        let Some(seq) = image_sequence::read(path) else { return };
        if seq.hold_ms == hold_ms || !image_sequence::navp_made(path) {
            return;
        }
        let playing = self.current_image_sequence().is_some_and(|(p, _)| p == path);
        let position = self.player.position();
        let new = ImageSequence { hold_ms, ..seq };
        if let Err(e) = image_sequence::write(path, &new) {
            self.osd(format!("Could not change the hold: {e:#}"), cx);
            return;
        }
        let duration = (new.count + new.hold_frames()) as f64 / new.rate;
        for item in &mut self.playlist.items {
            if matches!(&item.source, MediaSource::File(p) if p == path) {
                item.duration = Some(duration);
            }
        }
        self.playlist_previews.invalidate(path);
        if playing {
            let paused = self.player.paused();
            self.reset_thumbnails();
            self.player.load(
                MediaSource::File(path.to_path_buf()),
                crate::engine::LoadOptions {
                    start_at: Some(position.min(duration)),
                    start_paused: paused,
                    ..Default::default()
                },
            );
        }
        self.osd(format!("Hold last frame: {}", hold_label(hold_ms)), cx);
        cx.notify();
    }

    /// A sequence's own loop, written into its file (and Loop File for
    /// the one playing).
    pub(super) fn set_image_sequence_loop(&mut self, path: &Path, looped: bool, cx: &mut Context<Self>) {
        let Some(seq) = image_sequence::read(path) else { return };
        if !image_sequence::navp_made(path) {
            return;
        }
        if let Err(e) = image_sequence::write(path, &ImageSequence { looped, ..seq }) {
            self.osd(format!("Could not change the loop: {e:#}"), cx);
            return;
        }
        if self.current_image_sequence().is_some_and(|(p, _)| p == path) {
            self.loop_file = looped;
        }
        self.osd(if looped { "Loop: on" } else { "Loop: off" }, cx);
        cx.notify();
    }
}

impl PlayerView {
    /// A new backdrop for transparent pictures: a paused picture is drawn
    /// again (playback picks it up at the next one).
    pub(super) fn backdrop_changed(&mut self) {
        // Thumbnails of sequences are made again over it (their caches
        // record the backdrop).
        let sequences: Vec<PathBuf> = self
            .playlist
            .items
            .iter()
            .filter_map(|it| match &it.source {
                MediaSource::File(p) if image_sequence::read(p).is_some() => Some(p.clone()),
                _ => None,
            })
            .collect();
        for path in &sequences {
            self.playlist_previews.invalidate(path);
        }
        if self.current_image_sequence().is_some() {
            self.reset_thumbnails();
        }
        if self.player.paused() && self.player.duration() > 0.0 {
            let at = self.player.position();
            self.player.seek(at, false, true);
        }
    }

    /// A sequence's own backdrop (`None`: the settings'), written into its file.
    pub(super) fn set_image_sequence_backdrop(
        &mut self,
        path: &Path,
        backdrop: Option<crate::engine::Backdrop>,
        cx: &mut Context<Self>,
    ) {
        let Some(seq) = image_sequence::read(path) else { return };
        if seq.backdrop == backdrop || !image_sequence::navp_made(path) {
            return;
        }
        if let Err(e) = image_sequence::write(path, &ImageSequence { backdrop, ..seq }) {
            self.osd(format!("Could not change the background: {e:#}"), cx);
            return;
        }
        if self.current_image_sequence().is_some_and(|(p, _)| p == path) {
            self.backdrop_changed();
        }
        cx.notify();
    }

    /// The image sequence a playlist item plays, and its file.
    pub(super) fn image_sequence_of_item(&self, id: u64) -> Option<(PathBuf, ImageSequence)> {
        let item = self.playlist.items.iter().find(|it| it.id == id)?;
        let MediaSource::File(path) = &item.source else { return None };
        image_sequence::read(path).map(|seq| (path.clone(), seq))
    }

    /// The image-sequence part of an item's panel: every frame rate as a
    /// button (the sequence's own marked) and its loop.
    pub(super) fn image_sequence_controls(&self, id: u64, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (path, seq) = self.image_sequence_of_item(id)?;
        let t = self.theme;
        let own = image_sequence::navp_made(&path);
        let rate = self.sequence_choice_row(
            id,
            SequenceList::Rate,
            None,
            Some("Frame rate".into()),
            div().child(format!("{} fps", image_sequence::rate_label(seq.rate))).into_any_element(),
            own,
            RATE_W,
            cx,
        );
        let button = |id: &'static str, ic: Icon, tip: &'static str| {
            div()
                .id(id)
                .flex_none()
                .h(px(26.))
                .px(px(5.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(t.border)
                .bg(t.surface_alt)
                .child(icon(ic, px(15.), t.text))
                .tooltip(super::widgets::tooltip(tip, t))
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
        };
        let export_path = path.clone();
        let export = button(
            "image-sequence-export",
            Icon::Export,
            "Export as OTIO file… · Save this sequence as a timeline file where you choose.",
        )
        .on_click(cx.listener(move |this, _, _, cx| this.export_image_sequence(&export_path, cx)));
        let copy_path = path.clone();
        let copy = button(
            "image-sequence-copy-path",
            Icon::Copy,
            "Copy OTIO file path · The path of this sequence's timeline file, e.g. to import it in Resolve.",
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            // In the form Resolve imports, if NAVP wrote it in an older one.
            if let Err(e) = image_sequence::rewrite_if_older(&copy_path) {
                log::warn!("could not update {}: {e:#}", copy_path.display());
            }
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_path.display().to_string()));
            this.osd("OTIO file path copied", cx);
        }));
        // Short in the field (its swatch shows which default); the list
        // and the tooltip name it.
        let full =
            backdrop_choice_label(seq.backdrop, self.settings.effective_backdrop(), self.settings.backdrop_color);
        let shown = if seq.backdrop.is_none() { "Default".to_owned() } else { full.clone() };
        let backdrop_tip: SharedString =
            format!("Background: {full} · What shows through the pictures' transparent parts").into();
        let backdrops = self.sequence_choice_row(
            id,
            SequenceList::Backdrop,
            None,
            Some(backdrop_tip),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(backdrop_swatch(seq.backdrop.unwrap_or(self.settings.effective_backdrop()), t))
                .child(shown)
                .into_any_element(),
            own,
            BACKDROP_W,
            cx,
        );
        let holds = self.sequence_choice_row(
            id,
            SequenceList::Hold,
            None,
            Some(SharedString::from(HOLD_TIP)),
            div().child(hold_label(seq.hold_ms)).into_any_element(),
            own,
            HOLD_W,
            cx,
        );
        let loop_path = path.clone();
        let looped = seq.looped;
        // Loop: its word and a small switch, at the end of the row.
        let toggle = div()
            .id("image-sequence-loop")
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(12.))
            .text_color(if own { t.text } else { t.text_disabled })
            .child("Loop")
            .child(
                div()
                    .flex_none()
                    .w(px(34.))
                    .h(px(18.))
                    .rounded_full()
                    .p(px(2.))
                    .flex()
                    .bg(if looped { t.accent } else { t.track })
                    .when(looped, |d| d.justify_end())
                    .child(div().size(px(14.)).rounded_full().bg(gpui::white()).shadow_sm())
                    .when(!own, |d| d.opacity(0.45)),
            )
            .tooltip(super::widgets::tooltip("Play this sequence over and over.", t))
            .when(own, |d| {
                d.cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.set_image_sequence_loop(&loop_path, !looped, cx)))
            });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().mt_1().h(px(1.)).bg(t.border))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_none()
                                .mr_1()
                                .text_size(px(11.))
                                .text_color(t.text_dim)
                                .child("IMAGE SEQUENCE"),
                        )
                        .child(export)
                        .child(copy)
                        .child(div().flex_none().w(px(6.)))
                        .child(rate)
                        .child(div().flex_1())
                        .child(toggle),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(backdrops)
                        .child(div().flex_1())
                        .child(
                            div()
                                .id("image-sequence-hold-label")
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(if own { t.text } else { t.text_disabled })
                                .child("Hold last frame")
                                .tooltip(super::widgets::tooltip(HOLD_TIP, t)),
                        )
                        .child(holds),
                )
                .when(!own, |d| {
                    d.child(div().text_size(px(11.)).text_color(t.text_disabled).child(
                        "This sequence's file is not NAVP's, so its frame rate, loop, hold and background stay as they are.",
                    ))
                })
                .into_any_element(),
        )
    }

    /// Saves a sequence's timeline where the user chooses (by default
    /// beside its pictures). A file already there is replaced only if it
    /// is an image sequence of NAVP's: other files stay untouched.
    pub(super) fn export_image_sequence(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(seq) = image_sequence::read(path) else { return };
        let name = format!("{}.otio", crate::navp_files::safe_file_name(&seq.name()));
        let picker = cx.prompt_for_new_path(&seq.dir, Some(&name));
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(mut output) = picker.await?? else { return Ok(None) };
                if output.extension().is_none_or(|ext| !ext.eq_ignore_ascii_case("otio")) {
                    output.as_mut_os_string().push(".otio");
                }
                anyhow::ensure!(
                    !output.exists() || image_sequence::navp_made(&output),
                    "{} exists and is not an image sequence of NAVP's; choose another name",
                    output.display()
                );
                image_sequence::write(&output, &seq)?;
                Ok::<_, anyhow::Error>(Some(output))
            }
            .await;
            let _ = this.update(cx, |view, cx| match result {
                Ok(Some(output)) => {
                    let shown = crate::navp_files::host_path(&output);
                    view.osd(format!("Exported {}", shown.display()), cx)
                }
                Ok(None) => {}
                Err(e) => view.osd(format!("Could not export: {e:#}"), cx),
            });
        })
        .detach();
    }

    /// A row of an image sequence's panel: its label and a field that
    /// opens its list (`image_sequence_rate_list`) over the panel.
    #[allow(clippy::too_many_arguments)]
    fn sequence_choice_row(
        &self,
        id: u64,
        kind: SequenceList,
        label: Option<&'static str>,
        tip: Option<SharedString>,
        value: AnyElement,
        own: bool,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let anchor = std::rc::Rc::new(std::cell::Cell::new(gpui::point(px(0.), px(0.))));
        let click_anchor = anchor.clone();
        let field = self.sequence_rate_field[kind as usize].clone();
        let open = self.sequence_rate_dropdown.is_some_and(|(item, _, k)| item == id && k == kind);
        let field_el = div()
            .id(SharedString::from(format!("image-sequence-field-{}", kind as usize)))
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(28.))
            .px_2()
            .gap_2()
            .flex()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .border_color(if open { t.accent } else { t.border })
            .bg(t.surface_alt)
            .text_size(px(12.))
            .text_color(if own { t.text } else { t.text_disabled })
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().child(value))
            .child(icon(Icon::DropDown, px(12.), t.text_dim))
            .child(
                canvas(
                    move |bounds, _, _| {
                        anchor.set(super::menu::below(bounds));
                        field.set(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .when(own, |d| {
                d.cursor_pointer().hover(|s| s.bg(t.hover)).on_click(cx.listener(move |this, _, _, cx| {
                    let open = this.sequence_rate_dropdown.is_some_and(|(item, _, k)| item == id && k == kind);
                    this.sequence_rate_dropdown = if open { None } else { Some((id, click_anchor.get(), kind)) };
                    if !open {
                        this.sequence_rate_scroll.set_offset(gpui::point(px(0.), px(0.)));
                    }
                    cx.notify();
                }))
            });
        // Without a label of its own the field stands alone, its tip on it.
        let Some(label) = label else {
            return field_el.when_some(tip, |d, tip| d.tooltip(super::widgets::tooltip(tip, t))).into_any_element();
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .child(
                div()
                    .id(SharedString::from(format!("image-sequence-label-{}", kind as usize)))
                    .flex_1()
                    .text_size(px(12.))
                    .text_color(t.text)
                    .child(label)
                    .when_some(tip, |d, tip| d.tooltip(super::widgets::tooltip(tip, t))),
            )
            .child(field_el)
            .into_any_element()
    }

    /// The open list of an image sequence's panel (frame rate, hold or
    /// background), over it.
    pub(super) fn image_sequence_rate_list(&self, menu: &OpenMenu, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, pos, kind) = self.sequence_rate_dropdown?;
        if menu.playlist_item != Some(id) {
            return None;
        }
        let (path, seq) = self.image_sequence_of_item(id)?;
        let t = self.theme;
        type Pick = std::rc::Rc<dyn Fn(&mut PlayerView, &Path, &mut Context<PlayerView>)>;
        let mut options: Vec<(String, Option<AnyElement>, bool, Pick)> = Vec::new();
        match kind {
            SequenceList::Rate => {
                for &rate in image_sequence::RATES {
                    options.push((
                        format!("{} fps", image_sequence::rate_label(rate)),
                        None,
                        (seq.rate - rate).abs() < 1e-6,
                        std::rc::Rc::new(move |this, path, cx| this.set_image_sequence_rate(path, rate, cx)),
                    ));
                }
            }
            SequenceList::Hold => {
                for ms in HOLDS {
                    options.push((
                        hold_label(ms),
                        None,
                        seq.hold_ms == ms,
                        std::rc::Rc::new(move |this, path, cx| this.set_image_sequence_hold(path, ms, cx)),
                    ));
                }
            }
            SequenceList::Backdrop => {
                use crate::engine::Backdrop;
                let custom = self.settings.backdrop_color;
                for value in [
                    None,
                    Some(Backdrop::Checkerboard),
                    Some(Backdrop::Black),
                    Some(Backdrop::White),
                    Some(Backdrop::Color(custom)),
                ] {
                    let selected = seq.backdrop == value
                        || (matches!(value, Some(Backdrop::Color(_)))
                            && matches!(seq.backdrop, Some(Backdrop::Color(_))));
                    let swatch = backdrop_swatch(value.unwrap_or(self.settings.effective_backdrop()), t);
                    options.push((
                        backdrop_choice_label(value, self.settings.effective_backdrop(), custom),
                        Some(swatch.into_any_element()),
                        selected,
                        std::rc::Rc::new(move |this, path, cx| this.set_image_sequence_backdrop(path, value, cx)),
                    ));
                }
            }
        }
        let mut list = div()
            .id("image-sequence-rate-list")
            .flex_1()
            .min_w_0()
            .overflow_y_scroll()
            .track_scroll(&self.sequence_rate_scroll)
            .p_1()
            .pr(px(super::widgets::SCROLLBAR_W + 2.))
            .flex()
            .flex_col();
        for (n, (label, swatch, selected, pick)) in options.into_iter().enumerate() {
            let path = path.clone();
            list = list.child(
                div()
                    .id(("image-sequence-option", n))
                    .flex_none()
                    .h(px(26.))
                    .px_2()
                    .gap_2()
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .text_size(px(12.))
                    .text_color(t.text)
                    .when(selected, |d| d.bg(t.accent_soft))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.hover))
                    .children(swatch)
                    .child(div().min_w_0().truncate().child(label))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sequence_rate_dropdown = None;
                        pick(this, &path, cx);
                        cx.notify();
                    })),
            );
        }
        let field = self.sequence_rate_field[kind as usize].clone();
        let popup = div()
            .relative()
            .w(px(FIELD_W))
            .max_h(px(320.))
            .flex()
            .rounded(px(6.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .shadow_lg()
            .occlude()
            // A press on the field that opened the list is left to the field,
            // which closes it.
            .on_mouse_down_out(cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                if !field.get().contains(&ev.position) {
                    this.sequence_rate_dropdown = None;
                    cx.notify();
                }
            }))
            .child(list)
            .child(super::widgets::scrollbar("image-sequence-rate-scrollbar", &self.sequence_rate_scroll, t));
        Some(anchored().position(pos).snap_to_window_with_margin(px(4.)).child(popup).into_any_element())
    }
}

/// Which list of an image sequence's panel is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SequenceList {
    Rate = 0,
    Hold = 1,
    Backdrop = 2,
}

/// The width of the panel's fields and their lists.
const FIELD_W: f32 = 180.0;
const HOLD_W: f32 = 104.0;
const HOLD_TIP: &str = "Keep the last picture on screen this long before the sequence ends or starts again. \
The sequence gets that much longer.";
/// The frame rate and background fields, beside Loop in one row.
const RATE_W: f32 = 96.0;
const BACKDROP_W: f32 = 118.0;

/// A small square of what shows behind transparent parts.
fn backdrop_swatch(backdrop: crate::engine::Backdrop, t: super::theme::Theme) -> gpui::Div {
    use crate::engine::Backdrop;
    let square = div().size(px(14.)).flex_none().rounded(px(2.)).border_1().border_color(t.border).overflow_hidden();
    match backdrop {
        Backdrop::Black => square.bg(gpui::black()),
        Backdrop::White => square.bg(gpui::white()),
        Backdrop::Color(c) => square.bg(gpui::rgb(c)),
        // The checkerboard's own two greys, four squares.
        Backdrop::Checkerboard => {
            let (light, dark) = (gpui::rgb(0x999999), gpui::rgb(0x666666));
            let row = |a, b| div().flex().child(div().size(px(6.)).bg(a)).child(div().size(px(6.)).bg(b));
            square.flex().flex_col().child(row(light, dark)).child(row(dark, light))
        }
    }
}

/// A background's name in the list; the default says which it is.
fn backdrop_choice_label(
    value: Option<crate::engine::Backdrop>,
    default: crate::engine::Backdrop,
    custom: u32,
) -> String {
    use crate::engine::Backdrop;
    let name = |b: Backdrop| match b {
        Backdrop::Black => "Black".to_owned(),
        Backdrop::White => "White".to_owned(),
        Backdrop::Checkerboard => "Checkerboard".to_owned(),
        Backdrop::Color(_) => format!("Color #{custom:06X}"),
    };
    match value {
        None => format!("Default ({})", name(default)),
        Some(b) => name(b),
    }
}

/// The holds offered for a sequence's last picture (ms).
const HOLDS: [u32; 7] = [0, 250, 500, 1000, 2000, 5000, 10000];

fn hold_label(ms: u32) -> String {
    match ms {
        0 => "Don't hold".into(),
        ms if ms < 1000 => format!("{ms} ms"),
        ms => format!("{} s", ms / 1000),
    }
}
