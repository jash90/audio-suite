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
        c.slider_thumb = h(0xffffffff);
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
