//! The rack's two finishes: "Black anodised" (dark) and "Brushed silver"
//! (light), and the standard tokens they map onto, so stock controls, the
//! ⌘K palette and the shared forms inside a unit match the hardware.
//! Every text colour keeps 4.5:1 on what it sits on (tests below).

use crate::ui::theme::Tokens;

/// `0xRRGGBBAA` colours of the hardware.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RackPalette {
    pub dark: bool,
    /// Behind the rails: the cabinet.
    pub cabinet: u32,
    /// The rails' light and dark edges.
    pub rail_light: u32,
    pub rail_dark: u32,
    /// A unit's face plate, top and bottom of its gradient.
    pub plate_top: u32,
    pub plate_bottom: u32,
    /// Silkscreen text on a plate, and its dimmer legend colour.
    pub silk: u32,
    pub silk_dim: u32,
    /// The highlight along a plate's top edge.
    pub bevel: u32,
    /// LCD: background, segments, dim text.
    pub lcd_bg: u32,
    pub lcd_fg: u32,
    pub lcd_dim: u32,
    /// VFD: background and glow colour.
    pub vfd_bg: u32,
    pub vfd_fg: u32,
    /// Seven-segment displays: red and green.
    pub seg_bg: u32,
    pub seg_red: u32,
    pub seg_green: u32,
    /// LEDs.
    pub led_green: u32,
    pub led_amber: u32,
    pub led_red: u32,
    pub led_blue: u32,
    pub led_off: u32,
    /// Key caps: light and dark ends, and the edge under them.
    pub cap_light: u32,
    pub cap_dark: u32,
    pub cap_edge: u32,
    /// The one accent: the power key.
    pub accent: u32,
    pub on_accent: u32,
    /// The pointer of a knob.
    pub pointer: u32,
    /// Receipt paper and ink.
    pub paper: u32,
    pub ink: u32,
    /// VU meter face and its needle.
    pub vu_face: u32,
    pub vu_ink: u32,
    pub focus: u32,
}

impl RackPalette {
    pub const fn new(dark: bool) -> Self {
        if dark {
            // Black anodised.
            Self {
                dark: true,
                cabinet: 0x0a0a0bff,
                rail_light: 0x6b6d72ff,
                rail_dark: 0x2b2c2fff,
                plate_top: 0x2b2c30ff,
                plate_bottom: 0x17181aff,
                silk: 0xece6d5ff,
                silk_dim: 0xb0ab9dff,
                bevel: 0xffffff1c,
                lcd_bg: 0x172210ff,
                lcd_fg: 0xb9ff6eff,
                lcd_dim: 0x93c25cff,
                vfd_bg: 0x03151aff,
                vfd_fg: 0x64f3ffff,
                seg_bg: 0x160606ff,
                seg_red: 0xff5a3cff,
                seg_green: 0x49ff7dff,
                led_green: 0x39ff6aff,
                led_amber: 0xffb020ff,
                led_red: 0xff3b30ff,
                led_blue: 0x3aa0ffff,
                led_off: 0x6b6b6eff,
                cap_light: 0x45474cff,
                cap_dark: 0x26272aff,
                cap_edge: 0x000000ff,
                accent: 0xf5a623ff,
                on_accent: 0x241400ff,
                pointer: 0xffb020ff,
                paper: 0xf3efe4ff,
                ink: 0x2a2620ff,
                vu_face: 0xf4e6b4ff,
                vu_ink: 0x2a2014ff,
                focus: 0x64f3ffff,
            }
        } else {
            // Brushed silver.
            Self {
                dark: false,
                cabinet: 0x2b2c2eff,
                rail_light: 0xe7e8eaff,
                rail_dark: 0x7a7c80ff,
                plate_top: 0xeef0f2ff,
                plate_bottom: 0xc9ccd1ff,
                silk: 0x1d1d1fff,
                silk_dim: 0x45484dff,
                bevel: 0xffffffaa,
                lcd_bg: 0x9dbf57ff,
                lcd_fg: 0x1a2610ff,
                lcd_dim: 0x2c3d17ff,
                vfd_bg: 0x03151aff,
                vfd_fg: 0x64f3ffff,
                seg_bg: 0x160606ff,
                seg_red: 0xff6a4cff,
                seg_green: 0x49ff7dff,
                led_green: 0x117f30ff,
                led_amber: 0x9a5400ff,
                led_red: 0xd0261cff,
                led_blue: 0x1268c4ff,
                led_off: 0x5f6166ff,
                cap_light: 0xfbfbfcff,
                cap_dark: 0xd4d6daff,
                cap_edge: 0x7d8085ff,
                accent: 0xf5a623ff,
                on_accent: 0x241400ff,
                pointer: 0xb35c00ff,
                paper: 0xfbf8f0ff,
                ink: 0x2a2620ff,
                vu_face: 0xf4e6b4ff,
                vu_ink: 0x2a2014ff,
                focus: 0x0b3a8aff,
            }
        }
    }

    /// The colour of a status LED.
    pub fn led(&self, status: crate::core::status::Status) -> u32 {
        use crate::core::status::Status;
        match status {
            Status::Ok => self.led_green,
            Status::Attention => self.led_amber,
            Status::Problem => self.led_red,
            Status::Progress | Status::Info => self.led_blue,
            Status::Off => self.led_off,
        }
    }

    /// The standard tokens in the rack's finish: stock controls, the
    /// palette and the shared forms draw from these.
    pub fn tokens(&self) -> Tokens {
        let mut t = Tokens::standard(self.dark);
        // The look paints its own cabinet; the shell's background (seen only
        // while a look builds) and stock controls use a panel colour.
        t.window = if self.dark { self.cabinet } else { 0xe3e5e8ff };
        t.side = if self.dark { 0x141517ff } else { 0xe3e5e8ff };
        t.inspector = t.side;
        t.surface = if self.dark { 0x1d1e21ff } else { 0xf7f8f9ff };
        t.field = if self.dark { 0x232427ff } else { 0xffffffff };
        t.text = if self.dark { self.silk } else { 0x1d1d1fff };
        t.muted_text = if self.dark { 0xbdb8aaff } else { 0x44474cff };
        t.accent = self.accent;
        t.on_accent = self.on_accent;
        t.accent_text = if self.dark { 0xffc04aff } else { 0x8a4a00ff };
        t.selection = if self.dark { 0x3a2e14ff } else { 0xf6e3c0ff };
        t.focus = self.focus;
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::status::Status;
    use crate::ui::theme::contrast;

    #[test]
    fn every_text_colour_reads_on_its_surface_in_both_finishes() {
        for dark in [true, false] {
            let p = RackPalette::new(dark);
            for plate in [p.plate_top, p.plate_bottom] {
                assert!(contrast(p.silk, plate) >= 7.0, "silk (dark {dark})");
                assert!(contrast(p.silk_dim, plate) >= 4.5, "legends on {plate:08x} (dark {dark})");
            }
            assert!(contrast(p.lcd_fg, p.lcd_bg) >= 4.5, "LCD (dark {dark})");
            assert!(contrast(p.lcd_dim, p.lcd_bg) >= 4.5, "LCD dim text (dark {dark})");
            assert!(contrast(p.vfd_fg, p.vfd_bg) >= 4.5, "VFD (dark {dark})");
            assert!(contrast(p.seg_red, p.seg_bg) >= 4.5, "red segments (dark {dark})");
            assert!(contrast(p.seg_green, p.seg_bg) >= 4.5, "green segments (dark {dark})");
            assert!(contrast(p.on_accent, p.accent) >= 4.5, "power key label (dark {dark})");
            assert!(contrast(p.ink, p.paper) >= 7.0, "receipt (dark {dark})");
            assert!(contrast(p.vu_ink, p.vu_face) >= 4.5, "VU scale (dark {dark})");
            assert!(contrast(p.silk, p.cap_dark) >= 4.5 && contrast(p.silk, p.cap_light) >= 4.5, "key caps (dark {dark})");
        }
    }

    #[test]
    fn leds_and_focus_stand_out_from_the_plate() {
        for dark in [true, false] {
            let p = RackPalette::new(dark);
            for status in Status::ALL {
                assert!(contrast(p.led(status), p.plate_bottom) >= 3.0, "{status:?} LED (dark {dark})");
            }
            assert!(contrast(p.focus, p.plate_top) >= 3.0 && contrast(p.focus, p.plate_bottom) >= 3.0, "focus ring (dark {dark})");
            assert!(contrast(p.pointer, p.cap_dark) >= 3.0, "knob pointer (dark {dark})");
        }
    }

    #[test]
    fn the_tokens_keep_the_standard_contrast() {
        for dark in [true, false] {
            let t = RackPalette::new(dark).tokens();
            for panel in [t.window, t.side, t.surface] {
                assert!(contrast(t.text, panel) >= 7.0, "text on {panel:08x} (dark {dark})");
                assert!(contrast(t.muted_text, panel) >= 4.5, "muted text on {panel:08x} (dark {dark})");
            }
            assert!(contrast(t.on_accent, t.accent) >= 4.5);
            assert!(contrast(t.accent_text, t.surface) >= 4.5, "links (dark {dark})");
            assert!(contrast(t.text, t.selection) >= 4.5, "selected rows (dark {dark})");
        }
    }
}
