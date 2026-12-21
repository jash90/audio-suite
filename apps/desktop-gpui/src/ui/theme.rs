//! Theme tokens: a look's palette for light and dark, and how it maps onto
//! gpui-component's theme, so stock components (buttons, sliders, inputs)
//! and a look's own elements draw from the same colours.

use gpui::{rgba, Hsla};
use gpui_kit::component::ThemeColor;

use crate::core::status::Status;

/// `0xRRGGBBAA` colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tokens {
    pub dark: bool,
    /// Window background.
    pub window: u32,
    /// Sidebar, title bar and status bar.
    pub side: u32,
    /// Inspector panel.
    pub inspector: u32,
    /// Cards, sheets, the palette.
    pub surface: u32,
    /// Text fields and buttons.
    pub field: u32,
    pub text: u32,
    pub muted_text: u32,
    pub line: u32,
    pub line_strong: u32,
    pub hover: u32,
    /// Selected row, pressed toggle.
    pub selection: u32,
    /// The one accent: primary action, selection, focus.
    pub accent: u32,
    pub accent_text: u32,
    pub on_accent: u32,
    pub focus: u32,
    pub danger: u32,
    pub track: u32,
    pub switch_off: u32,
    pub banner_bad: u32,
    pub banner_warn: u32,
    pub status_ok: u32,
    pub status_warn: u32,
    pub status_bad: u32,
    pub status_off: u32,
    pub status_run: u32,
    pub status_info: u32,
    /// The mark drawn on a filled status glyph.
    pub status_ink: u32,
}

pub fn hsla(color: u32) -> Hsla {
    rgba(color).into()
}

impl Tokens {
    pub fn status(&self, status: Status) -> u32 {
        match status {
            Status::Problem => self.status_bad,
            Status::Attention => self.status_warn,
            Status::Progress => self.status_run,
            Status::Ok => self.status_ok,
            Status::Off => self.status_off,
            Status::Info => self.status_info,
        }
    }

    /// Writes these tokens into gpui-component's colours.
    pub fn apply(&self, c: &mut ThemeColor) {
        let h = hsla;
        c.background = h(self.window);
        c.foreground = h(self.text);
        c.border = h(self.line_strong);
        c.input = h(self.line_strong);
        c.ring = h(self.focus);
        c.caret = h(self.accent);
        c.selection = h(self.selection);
        c.muted = h(self.side);
        c.muted_foreground = h(self.muted_text);
        c.primary = h(self.accent);
        c.primary_hover = h(self.accent);
        c.primary_active = h(self.accent);
        c.primary_foreground = h(self.on_accent);
        // gpui-component's buttons read their own colours: without these a
        // selected option keeps the stock (white or black) fill.
        c.button_primary = h(self.accent);
        c.button_primary_hover = h(self.accent);
        c.button_primary_active = h(self.accent);
        c.button_primary_foreground = h(self.on_accent);
        c.button = h(self.field);
        c.button_hover = h(self.hover);
        c.button_active = h(self.selection);
        c.button_foreground = h(self.text);
        c.accent = h(self.selection);
        c.accent_foreground = h(self.text);
        c.secondary = h(self.field);
        c.secondary_hover = h(self.hover);
        c.secondary_active = h(self.selection);
        c.secondary_foreground = h(self.text);
        c.danger = h(self.danger);
        c.danger_foreground = h(self.on_accent);
        c.success = h(self.status_ok);
        c.warning = h(self.status_warn);
        c.info = h(self.status_info);
        c.popover = h(self.surface);
        c.popover_foreground = h(self.text);
        c.list = h(self.window);
        c.list_hover = h(self.hover);
        c.list_active = h(self.selection);
        c.list_active_border = h(self.focus);
        c.sidebar = h(self.side);
        c.sidebar_foreground = h(self.text);
        c.sidebar_border = h(self.line);
        c.sidebar_accent = h(self.selection);
        c.sidebar_accent_foreground = h(self.text);
        c.sidebar_primary = h(self.accent);
        c.sidebar_primary_foreground = h(self.on_accent);
        c.title_bar = h(self.side);
        c.title_bar_border = h(self.line);
        c.status_bar = h(self.side);
        c.status_bar_border = h(self.line);
        c.switch = h(self.switch_off);
        c.switch_thumb = h(0xffffffff);
        c.slider_bar = h(self.accent);
        c.slider_thumb = h(if *self == Self::standard(self.dark) { self.accent } else { 0xffffffff });
        c.progress_bar = h(self.accent);
        c.skeleton = h(self.track);
        c.link = h(self.accent_text);
        c.link_hover = h(self.accent_text);
        c.link_active = h(self.accent_text);
        c.window_border = h(self.line_strong);
        c.overlay = h(if self.dark { 0x00000099 } else { 0x14161a40 });
    }
}

/// WCAG relative luminance of an opaque `0xRRGGBBAA` colour.
pub fn luminance(color: u32) -> f64 {
    let channel = |shift: u32| {
        let c = f64::from((color >> shift) & 0xff) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(24) + 0.7152 * channel(16) + 0.0722 * channel(8)
}

/// WCAG contrast ratio of two opaque colours.
pub fn contrast(a: u32, b: u32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

impl Tokens {
    /// The standard palette (the P3 command centre's): cool greys, one
    /// blue accent, status colours that keep 3:1 against their background.
    pub const fn standard(dark: bool) -> Tokens {
        if dark {
            Tokens {
                dark: true,
                window: 0x121a2cff,
                side: 0x121315ff,
                inspector: 0x1a1b1eff,
                surface: 0x202a40ff,
                field: 0x222428ff,
                text: 0xececeeff,
                muted_text: 0xb6c4e0ff,
                line: 0xffffff16,
                line_strong: 0xffffff2b,
                hover: 0xffffff0d,
                selection: 0x303e60ff,
                accent: 0x95aaffff,
                accent_text: 0xafbeffff,
                on_accent: 0x052029ff,
                focus: 0x5fd0f0ff,
                danger: 0xff8d78ff,
                track: 0xffffff1a,
                switch_off: 0x6b7079ff,
                banner_bad: 0x35201bff,
                banner_warn: 0x33291aff,
                status_ok: 0x3ccf98ff,
                status_warn: 0xf2b13cff,
                status_bad: 0xff7b5fff,
                status_off: 0x9a9aa3ff,
                status_run: 0x63b4f2ff,
                status_info: 0x63b4f2ff,
                status_ink: 0x1a1a1cff,
            }
        } else {
            Tokens {
                dark: false,
                window: 0xf4f6fbff,
                side: 0xedf1ffff,
                inspector: 0xf6f6f4ff,
                surface: 0xffffffff,
                field: 0xffffffff,
                text: 0x17203aff,
                muted_text: 0x596681ff,
                line: 0xe1e6f0ff,
                line_strong: 0x14161a33,
                hover: 0x14161a0d,
                selection: 0xedf1ffff,
                accent: 0x354fe1ff,
                accent_text: 0x2b45cdff,
                on_accent: 0xffffffff,
                focus: 0x354fe1ff,
                danger: 0xb42318ff,
                track: 0x14161a1a,
                switch_off: 0x8b8f97ff,
                banner_bad: 0xfcefecff,
                banner_warn: 0xfbf3e6ff,
                status_ok: 0x00805aff,
                status_warn: 0xa65800ff,
                status_bad: 0xc2321bff,
                status_off: 0x6e6e76ff,
                status_run: 0x0866b3ff,
                status_info: 0x0866b3ff,
                status_ink: 0xffffffff,
            }
        }
    }
}

/// The tokens the window draws with now (set by [`apply`]).
#[derive(Clone, Copy, Debug)]
pub struct ActiveTokens(pub Tokens);

impl gpui::Global for ActiveTokens {}

/// The current tokens; the standard light ones before anything was applied.
pub fn tokens(cx: &gpui::App) -> Tokens {
    cx.try_global::<ActiveTokens>().map_or(Tokens::standard(false), |t| t.0)
}

/// Switches gpui-component to the tokens' mode, then writes the colours
/// over the stock theme (after the mode change, which reloads colours).
pub fn apply(tokens: Tokens, cx: &mut gpui::App) {
    use gpui_kit::component::{Theme, ThemeMode};
    let mode = if tokens.dark { ThemeMode::Dark } else { ThemeMode::Light };
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| {
        tokens.apply(&mut theme.colors);
        theme.radius = gpui::px(6.);
    });
    cx.set_global(ActiveTokens(tokens));
}

/// The window is dark (system appearance).
pub fn is_dark(appearance: gpui::WindowAppearance) -> bool {
    matches!(appearance, gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Composites a translucent colour over an opaque background.
    fn over(color: u32, background: u32) -> u32 {
        let alpha = f64::from(color & 0xff) / 255.0;
        let mix = |shift: u32| {
            let fg = f64::from((color >> shift) & 0xff);
            let bg = f64::from((background >> shift) & 0xff);
            ((fg * alpha + bg * (1.0 - alpha)).round() as u32) << shift
        };
        mix(24) | mix(16) | mix(8) | 0xff
    }

    #[test]
    fn text_keeps_aa_contrast_on_every_panel() {
        for dark in [false, true] {
            let t = Tokens::standard(dark);
            for panel in [t.window, t.side, t.inspector, t.surface, t.selection] {
                assert!(contrast(t.text, panel) >= 7.0, "text on {panel:08x} (dark {dark})");
                assert!(contrast(t.muted_text, panel) >= 4.5, "muted text on {panel:08x} (dark {dark})");
            }
            assert!(contrast(t.on_accent, t.accent) >= 4.5, "button label (dark {dark})");
            assert!(contrast(t.accent_text, t.window) >= 4.5, "links (dark {dark})");
        }
    }

    #[test]
    fn status_colours_and_focus_are_visible() {
        for dark in [false, true] {
            let t = Tokens::standard(dark);
            for status in Status::ALL {
                let colour = t.status(status);
                assert!(contrast(colour, t.window) >= 3.0, "{status:?} glyph (dark {dark})");
                assert!(contrast(colour, t.side) >= 3.0, "{status:?} glyph on the sidebar (dark {dark})");
            }
            assert!(contrast(t.status_ink, t.status_ok) >= 3.0, "check mark ink (dark {dark})");
            assert!(contrast(t.focus, t.window) >= 3.0, "focus ring (dark {dark})");
            assert!(contrast(over(t.line_strong, t.window), t.window) > 1.2, "strong lines show (dark {dark})");
        }
    }

    #[test]
    fn tokens_land_in_the_component_theme() {
        let t = Tokens::standard(true);
        let mut colors = ThemeColor::default();
        t.apply(&mut colors);
        assert_eq!(colors.background, hsla(t.window));
        assert_eq!(colors.primary, hsla(t.accent));
        assert_eq!(colors.primary_foreground, hsla(t.on_accent));
        assert_eq!(colors.ring, hsla(t.focus));
        assert_eq!(colors.danger, hsla(t.danger));
        assert_eq!(colors.sidebar, hsla(t.side));
        assert_eq!(colors.list_active, hsla(t.selection));
    }

    #[test]
    fn status_maps_one_to_one_except_progress_and_info() {
        let t = Tokens::standard(false);
        assert_eq!(t.status(Status::Problem), t.status_bad);
        assert_eq!(t.status(Status::Attention), t.status_warn);
        assert_eq!(t.status(Status::Ok), t.status_ok);
        assert_eq!(t.status(Status::Off), t.status_off);
        assert_ne!(t.status(Status::Problem), t.status(Status::Attention));
    }
}
