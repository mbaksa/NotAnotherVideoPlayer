//! Colors. Follows the system light/dark preference unless overridden.
//!
//! The palette follows the app icon: neutral charcoal like its disc, and its
//! orange-to-lavender gradient for the accent.

use crate::settings::ThemeMode;
use gpui::{Background, Hsla, Window, WindowAppearance, linear_color_stop, linear_gradient, rgb, rgba};

#[derive(Clone, Copy)]
pub struct Theme {
    /// Window chrome (menu bar, control bar).
    pub chrome: Hsla,
    pub chrome_border: Hsla,
    pub surface: Hsla,
    pub surface_alt: Hsla,
    pub popup: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub text_dim: Hsla,
    pub text_disabled: Hsla,
    /// The icon's cyan: solid accents (toggles, checks, focus rings). The
    /// greys around them are neutral (no tint), so as not to shift how
    /// the picture's colors are seen.
    pub accent: Hsla,
    /// The icon's purple, where the brand gradient ends.
    pub accent_end: Hsla,
    pub accent_soft: Hsla,
    pub on_accent: Hsla,
    pub hover: Hsla,
    pub pressed: Hsla,
    pub track: Hsla,
    pub backdrop: Hsla,
    pub osd_bg: Hsla,
    pub danger: Hsla,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            chrome: rgb(0x1a1a1a).into(),
            chrome_border: rgb(0x2a2a2a).into(),
            surface: rgb(0x212121).into(),
            surface_alt: rgb(0x2b2b2b).into(),
            popup: rgb(0x262626).into(),
            border: rgb(0x3c3c3c).into(),
            text: rgb(0xeeeeee).into(),
            text_dim: rgb(0xa8a8a8).into(),
            text_disabled: rgb(0x6c6c6c).into(),
            accent: rgb(0x1cbfd6).into(),
            accent_end: rgb(0xa548a5).into(),
            accent_soft: rgba(0x1cbfd633).into(),
            on_accent: rgb(0xffffff).into(),
            hover: rgba(0xffffff14).into(),
            pressed: rgba(0xffffff22).into(),
            track: rgba(0xffffff2e).into(),
            backdrop: rgba(0x0000008c).into(),
            osd_bg: rgba(0x141414d0).into(),
            danger: rgb(0xff5d6e).into(),
        }
    }

    pub fn light() -> Self {
        Self {
            chrome: rgb(0xf4f4f4).into(),
            chrome_border: rgb(0xe0e0e0).into(),
            surface: rgb(0xffffff).into(),
            surface_alt: rgb(0xefefef).into(),
            popup: rgb(0xffffff).into(),
            border: rgb(0xd6d6d6).into(),
            text: rgb(0x202020).into(),
            text_dim: rgb(0x5e5e5e).into(),
            text_disabled: rgb(0xa4a4a4).into(),
            accent: rgb(0x0e9db3).into(),
            accent_end: rgb(0x7a1f7a).into(),
            accent_soft: rgba(0x0e9db324).into(),
            on_accent: rgb(0xffffff).into(),
            hover: rgba(0x0000000f).into(),
            pressed: rgba(0x0000001c).into(),
            track: rgba(0x00000024).into(),
            backdrop: rgba(0x00000066).into(),
            osd_bg: rgba(0x141414d0).into(),
            danger: rgb(0xd42f45).into(),
        }
    }

    /// The icon's cyan → purple gradient. `angle` follows CSS: 180° runs
    /// top to bottom (as on the icon), 90° left to right.
    pub fn brand(&self, angle: f32) -> Background {
        linear_gradient(angle, linear_color_stop(self.accent, 0.), linear_color_stop(self.accent_end, 1.))
    }

    pub fn resolve(mode: ThemeMode, window: &Window) -> Self {
        let dark = match mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark),
        };
        if dark { Self::dark() } else { Self::light() }
    }
}

/// Colors used for controls drawn on top of video (always light-on-dark).
pub fn overlay_theme(base: &Theme) -> Theme {
    let mut t = Theme::dark();
    t.accent = base.accent;
    t.accent_end = base.accent_end;
    t.accent_soft = base.accent_soft;
    t.chrome = rgba(0x00000000).into();
    t
}

/// The chosen camera of a sequence's grid (its frame, its label): the
/// icon's purple, so the grid isn't all the cyan accent.
pub fn chosen_camera(alpha: f32) -> gpui::Hsla {
    gpui::Hsla::from(gpui::rgb(0xa548a5)).opacity(alpha)
}
