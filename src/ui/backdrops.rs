//! What shows behind transparent pictures, as it is chosen: one square,
//! one name and one order of choices for every place a background is
//! picked (Preferences, an image sequence's panel, Export Video).

use gpui::{div, prelude::*, px};

use super::theme::Theme;
use crate::engine::Backdrop;

/// The backgrounds offered, in the order every list shows them; Color is
/// the one set in Preferences.
pub(super) fn choices(color: u32) -> [Backdrop; 4] {
    [Backdrop::Checkerboard, Backdrop::Black, Backdrop::White, Backdrop::Color(color)]
}

/// The same choice (any Color is Color).
pub(super) fn same(a: Backdrop, b: Backdrop) -> bool {
    std::mem::discriminant(&a) == std::mem::discriminant(&b)
}

/// A background's name.
pub(super) fn name(backdrop: Backdrop) -> String {
    match backdrop {
        Backdrop::Black => "Black".to_owned(),
        Backdrop::White => "White".to_owned(),
        Backdrop::Checkerboard => "Checkerboard".to_owned(),
        Backdrop::Color(c) => format!("Color #{c:06X}"),
    }
}

/// The name of a choice that may be the default (`None`), which says
/// which it is.
pub(super) fn label(value: Option<Backdrop>, default: Backdrop) -> String {
    match value {
        None => format!("Default ({})", name(default)),
        Some(b) => name(b),
    }
}

/// A small square of the background, before its name.
pub(super) fn swatch(backdrop: Backdrop, t: Theme) -> gpui::Div {
    let square = div().size(px(14.)).flex_none().rounded(px(2.)).border_1().border_color(t.border).overflow_hidden();
    match backdrop {
        Backdrop::Black => square.bg(gpui::black()),
        Backdrop::White => square.bg(gpui::white()),
        Backdrop::Color(c) => square.bg(gpui::rgb(c)),
        // The checkerboard's own two greys, four squares.
        Backdrop::Checkerboard => {
            let [light, dark] = {
                let (a, b) = crate::engine::alpha::backdrop_colors(Backdrop::Checkerboard);
                [a, b].map(|c| gpui::rgb((u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2])))
            };
            let row = |a, b| div().flex().child(div().size(px(6.)).bg(a)).child(div().size(px(6.)).bg(b));
            square.flex().flex_col().child(row(light, dark)).child(row(dark, light))
        }
    }
}
