//! The rack's hardware parts: rails, unit plates with screws and
//! silkscreen, LCD / VFD / seven-segment windows, LEDs, key caps, the power
//! key, a VU meter, LED bars and the packet strip. Presentation only: each
//! takes values and the palette and returns an element; behaviour comes
//! from the drawing kit (`ui::draw`).

use std::rc::Rc;

use gpui::{
    canvas, div, fill, img, linear_color_stop, linear_gradient, point, prelude::*, px, size, AnyElement, App, Bounds,
    BoxShadow, Div, ElementId, FocusHandle, FontWeight, ObjectFit, Role, SharedString, Window,
};
use gpui_kit::TestSupportExt as _;

use crate::core::status::Status;
use crate::core::telemetry::{Cell, ChannelVm, LevelVm};
use crate::looks::rack::palette::RackPalette;
use crate::ui::draw::controls::{focus_ring, glow, inset, key_cap, ControlColors};
use crate::ui::draw::geometry::{arc_points, needle_angle, polar};
use crate::ui::draw::{paint, texture};
use crate::ui::theme::hsla;

/// The monospaced face of LCDs, VFDs and segment displays.
pub const MONO: &str = "Menlo";
/// A rail's width; the holes repeat every [`RAIL_PITCH`].
pub const RAIL_WIDTH: f32 = 18.0;
pub const RAIL_PITCH: f32 = 22.0;

/// The colours drawn controls take on a plate.
pub fn control_colors(p: &RackPalette) -> ControlColors {
    ControlColors {
        cap_light: if p.dark { 0x5c5e63ff } else { 0xffffffff },
        cap_dark: if p.dark { 0x1b1c1eff } else { 0xb9bcc1ff },
        mark: p.pointer,
        scale: p.silk_dim,
        legend: p.silk_dim,
        legend_on: p.silk,
        focus: p.focus,
    }
}

/// A rack rail: a metal strip with mounting holes, as tall as its column.
pub fn rail(p: &RackPalette) -> AnyElement {
    let (light, dark, hole) = (p.rail_light, p.rail_dark, p.cabinet);
    div()
        .w(px(RAIL_WIDTH))
        .flex_none()
        .rounded(px(2.))
        .bg(linear_gradient(90., linear_color_stop(hsla(light), 0.0), linear_color_stop(hsla(dark), 1.0)))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let x = f32::from(bounds.center().x);
                    let top = f32::from(bounds.origin.y);
                    let bottom = top + f32::from(bounds.size.height);
                    let mut y = top + RAIL_PITCH / 2.0;
                    while y < bottom - 4.0 {
                        paint::disc(window, (x, y), 3.2, hsla(hole));
                        y += RAIL_PITCH;
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

fn screw(p: &RackPalette) -> impl IntoElement {
    let _ = p;
    div()
        .size(px(11.))
        .rounded_full()
        .bg(linear_gradient(155., linear_color_stop(hsla(0xd8d9dcff), 0.0), linear_color_stop(hsla(0x3b3c3fff), 1.0)))
        .shadow(vec![BoxShadow::new(px(0.), px(1.), hsla(0x000000aa)).blur_radius(px(1.))])
        .child(div().absolute().left(px(2.)).top(px(5.)).w(px(7.)).h(px(1.)).bg(hsla(0x00000099)))
}

/// One rack unit: a brushed plate with screws, the model number, its name
/// in silkscreen, a tint stripe, and the unit's controls. `focus` makes the
/// whole unit a navigation target (⌘1…⌘7 scroll to it and focus it).
#[allow(clippy::too_many_arguments)]
pub fn unit(
    p: &RackPalette,
    id: &str,
    model: &str,
    name: &str,
    tint: u32,
    focus: Option<&FocusHandle>,
    focused: bool,
    header_key: Option<AnyElement>,
    children: Vec<AnyElement>,
) -> AnyElement {
    let stripe_end = tint & 0xffffff00;
    let header = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .mb(px(12.))
        .child(div().font_family(MONO).text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(hsla(p.silk)).child(model.to_owned()))
        .child(div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(hsla(p.silk_dim)).child(name.to_uppercase()))
        .child(div().flex_1().h(px(2.)).bg(linear_gradient(90., linear_color_stop(hsla(tint), 0.0), linear_color_stop(hsla(stripe_end), 1.0))))
        .children(header_key);
    let mut plate = div()
        .id(ElementId::Name(id.to_owned().into()))
        .role(Role::Region)
        .aria_label(SharedString::from(format!("{model} {name}")))
        .test_support()
        .relative()
        .rounded(px(3.))
        .pt(px(12.))
        .pb(px(16.))
        .px(px(32.))
        .text_size(px(13.))
        .text_color(hsla(p.silk))
        .bg(linear_gradient(180., linear_color_stop(hsla(p.plate_top), 0.0), linear_color_stop(hsla(p.plate_bottom), 1.0)))
        .shadow(if focused {
            focus_ring(p.focus)
        } else {
            vec![
                BoxShadow::new(px(0.), px(1.), hsla(p.bevel)).inset(),
                BoxShadow::new(px(0.), px(-2.), hsla(0x00000066)).inset(),
                BoxShadow::new(px(0.), px(2.), hsla(0x000000ff)),
            ]
        })
        // The brushed texture over the plate's gradient, then the parts.
        .child(img(texture::brushed()).absolute().inset_0().size_full().object_fit(ObjectFit::Fill).rounded(px(3.)))
        .child(div().absolute().left(px(10.)).top_0().bottom_0().flex().items_center().child(screw(p)))
        .child(div().absolute().right(px(10.)).top_0().bottom_0().flex().items_center().child(screw(p)))
        .child(div().relative().flex().flex_col().child(header).children(children));
    if let Some(focus) = focus {
        plate = plate.track_focus(focus);
    }
    plate.into_any_element()
}

/// A silkscreen legend: 11 px, upper case; `on` is the brighter colour.
pub fn legend(p: &RackPalette, text: impl Into<SharedString>, on: bool) -> AnyElement {
    let text: SharedString = text.into();
    div()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(hsla(if on { p.silk } else { p.silk_dim }))
        .child(text.to_uppercase())
        .into_any_element()
}

/// Small explanatory text in the plate's dim colour.
pub fn note(p: &RackPalette, text: impl Into<SharedString>) -> AnyElement {
    div().text_size(px(12.)).text_color(hsla(p.silk_dim)).child(text.into()).into_any_element()
}

/// A recessed display window.
fn window_box(background: u32, foreground: u32) -> Div {
    div()
        .rounded(px(2.))
        .px(px(8.))
        .py(px(4.))
        .bg(hsla(background))
        .text_color(hsla(foreground))
        .font_family(MONO)
        .shadow(vec![
            BoxShadow::new(px(0.), px(2.), hsla(0x000000cc)).blur_radius(px(6.)).inset(),
            BoxShadow::new(px(0.), px(0.), hsla(0x00000088)).spread_radius(px(2.)),
        ])
}

/// A green LCD window.
pub fn lcd(p: &RackPalette) -> Div {
    window_box(p.lcd_bg, p.lcd_fg).text_size(px(13.))
}

/// A cyan VFD window.
pub fn vfd(p: &RackPalette) -> Div {
    window_box(p.vfd_bg, p.vfd_fg).text_size(px(13.))
}

/// A seven-segment readout with its legend above it.
/// The narrowest a segment readout gets; a row of them wraps below it.
pub const SEGMENT_MIN_WIDTH: f32 = 132.0;

pub fn segment(p: &RackPalette, id: &str, label: &str, value: impl Into<SharedString>, green: bool) -> AnyElement {
    let value: SharedString = value.into();
    let colour = if green { p.seg_green } else { p.seg_red };
    // A long reading ("1 receiver found") gets a smaller digit, and what
    // still does not fit loses its end, never its start.
    let size = if value.chars().count() > 9 { 12. } else { 15. };
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .flex_1()
        .min_w(px(SEGMENT_MIN_WIDTH))
        .child(legend(p, label.to_owned(), false))
        .child(
            window_box(p.seg_bg, colour)
                .id(ElementId::Name(id.to_owned().into()))
                .role(Role::Status)
                .aria_label(SharedString::from(format!("{label}: {value}")))
                .test_support()
                .py(px(6.))
                .h(px(32.))
                .text_size(px(size))
                .font_weight(FontWeight::SEMIBOLD)
                .flex()
                .items_center()
                .justify_end()
                .child(div().min_w_0().truncate().child(value)),
        )
        .into_any_element()
}

/// A status LED, `size` px: shape and colour by status, a glow when lit.
pub fn led(p: &RackPalette, status: Status, size: f32) -> AnyElement {
    let colour = p.led(status);
    let off = p.led_off;
    let shape = status.shape();
    let lit = !matches!(status, Status::Off);
    div()
        .size(px(size))
        .flex_none()
        .rounded_full()
        .when(lit && matches!(status, Status::Ok | Status::Problem), |d| d.shadow(glow(colour, size)))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let (center, r) = paint::circle_in(bounds);
                    paint::led(window, shape, center, r, colour, off);
                },
            )
            .size_full(),
        )
        .into_any_element()
}

/// A key cap (secondary action): flat, raised, upper-case label.
/// `pressed` makes it a toggle; the label is its accessible name.
#[allow(clippy::too_many_arguments)]
pub fn key(
    p: &RackPalette,
    id: &str,
    label: impl Into<SharedString>,
    hint: Option<&str>,
    pressed: Option<bool>,
    disabled: bool,
    window: &mut Window,
    cx: &mut App,
    on_press: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let label: SharedString = label.into();
    let focus = crate::ui::draw::controls::keyed_focus(ElementId::Name(format!("{id}-focus").into()), window, cx);
    let focused = focus.is_focused(window);
    let down = pressed == Some(true);
    let mut shadows = if down { inset(2.0, p.bevel) } else { vec![BoxShadow::new(px(0.), px(2.), hsla(p.cap_edge))] };
    if focused {
        shadows.extend(focus_ring(p.focus));
    }
    let cap = div()
        .id(ElementId::Name(id.to_owned().into()))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .min_h(px(28.))
        .min_w(px(28.))
        .px(px(12.))
        .rounded(px(4.))
        .bg(if down {
            linear_gradient(180., linear_color_stop(hsla(p.cap_dark), 0.0), linear_color_stop(hsla(p.cap_light), 1.0))
        } else {
            linear_gradient(180., linear_color_stop(hsla(p.cap_light), 0.0), linear_color_stop(hsla(p.cap_dark), 1.0))
        })
        .shadow(shadows)
        .text_color(hsla(p.silk))
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .when(pressed.is_some(), |d| d.child(led(p, if down { Status::Attention } else { Status::Off }, 8.)))
        .child(label.to_uppercase())
        .when_some(hint, |d, hint| d.child(div().text_size(px(12.)).child(hint.to_owned())));
    key_cap(cap, &focus, label, pressed, disabled, Rc::new(on_press))
}

/// The power key: the one accent-filled control, the primary action. Its
/// ring shows the state's colour; `label` changes with the state.
#[allow(clippy::too_many_arguments)]
pub fn power_key(
    p: &RackPalette,
    status: Status,
    label: impl Into<SharedString>,
    hint: &str,
    disabled: bool,
    window: &mut Window,
    cx: &mut App,
    on_press: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let label: SharedString = label.into();
    let focus = crate::ui::draw::controls::keyed_focus("power-key-focus", window, cx);
    let focused = focus.is_focused(window);
    let ring = if matches!(status, Status::Off) { 0x98989dff } else { RackPalette::new(true).led(status) };
    let mut shadows = vec![
        BoxShadow::new(px(0.), px(0.), hsla(0x00000099)).spread_radius(px(3.)),
        BoxShadow::new(px(0.), px(4.), hsla(0x000000aa)).blur_radius(px(10.)),
    ];
    shadows.extend(glow(p.accent, 18.0));
    if focused {
        shadows.extend(focus_ring(p.focus));
    }
    let cap = div()
        .id("power-key")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(12.))
        .min_h(px(48.))
        .pl(px(4.))
        .pr(px(16.))
        .rounded(px(28.))
        .bg(hsla(p.accent))
        .text_color(hsla(p.on_accent))
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .shadow(shadows)
        .child(
            div()
                .size(px(40.))
                .flex_none()
                .rounded_full()
                .bg(linear_gradient(180., linear_color_stop(hsla(0x3a3c40ff), 0.0), linear_color_stop(hsla(0x111111ff), 1.0)))
                .shadow(vec![BoxShadow::new(px(0.), px(0.), hsla(ring)).spread_radius(px(2.)).inset()])
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            // The power symbol: an open ring and a bar.
                            let (c, _) = paint::circle_in(bounds);
                            let gap = 0.35;
                            let start = -std::f32::consts::FRAC_PI_2 + gap;
                            let end = start + 2.0 * std::f32::consts::PI - 2.0 * gap;
                            paint::stroke(window, &arc_points(c, 8.0, start, end, 24), 2.4, false, hsla(ring));
                            paint::stroke(window, &[(c.0, c.1 - 10.0), (c.0, c.1 - 2.0)], 2.4, false, hsla(ring));
                        },
                    )
                    .size_full(),
                ),
        )
        .child(label.clone())
        .child(div().text_size(px(12.)).child(hint.to_owned()));
    key_cap(cap, &focus, label, None, disabled, Rc::new(on_press))
}

/// A twin-needle VU meter for the output level.
pub fn vu_meter(p: &RackPalette, level: &LevelVm) -> AnyElement {
    let (face, ink) = (p.vu_face, p.vu_ink);
    let (left, right) = (level.left.fraction, level.right.fraction);
    let red = p.led_red;
    let label = format!("Output level: left {}, right {}", level.left.text, level.right.text);
    div()
        .id("vu-meter")
        .role(Role::Meter)
        .aria_label(SharedString::from(label))
        .test_support()
        .w(px(140.))
        .h(px(80.))
        .flex_none()
        .rounded(px(3.))
        .bg(linear_gradient(180., linear_color_stop(hsla(face), 0.0), linear_color_stop(hsla(0xe8d79cff), 1.0)))
        .shadow(inset(2.0, p.bevel))
        .overflow_hidden()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    let pivot = (f32::from(bounds.origin.x) + w / 2.0, f32::from(bounds.origin.y) + h + 18.0);
                    let r = h + 4.0;
                    // The scale, its red top end, and ticks.
                    let (a0, a1) = (needle_angle(0.0), needle_angle(1.0));
                    let red_from = needle_angle(0.8);
                    paint::stroke(window, &arc_points(pivot, r - 10.0, a0, red_from, 24), 1.2, false, hsla(ink));
                    paint::stroke(window, &arc_points(pivot, r - 10.0, red_from, a1, 8), 3.0, false, hsla(red));
                    for i in 0..=10 {
                        let a = needle_angle(i as f32 / 10.0);
                        let len = if i % 5 == 0 { 7.0 } else { 4.0 };
                        let colour = if i >= 8 { red } else { ink };
                        paint::stroke(window, &[polar(pivot, r - 10.0, a), polar(pivot, r - 10.0 + len, a)], 1.2, false, hsla(colour));
                    }
                    // Two needles: left darker, right in red ink.
                    paint::needle(window, pivot, 22.0, r - 4.0, needle_angle(left), 1.6, ink);
                    paint::needle(window, pivot, 22.0, r - 4.0, needle_angle(right), 1.6, 0x8a1c10ff);
                },
            )
            .size_full(),
        )
        .child(div().absolute().left(px(8.)).bottom(px(4.)).text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(hsla(ink)).child("L"))
        .child(div().absolute().right(px(8.)).bottom(px(4.)).text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(hsla(0x8a1c10ff)).child("R"))
        .into_any_element()
}

/// A horizontal LED bar for one channel: green, then amber, then red, lit up
/// to the level, with the held peak lit on its own. Drawn as quads.
pub fn led_bar(p: &RackPalette, channel: &ChannelVm, segments: usize) -> AnyElement {
    let (green, amber, red, off) = (p.led_green, p.led_amber, p.led_red, p.led_off);
    let (level, peak) = (channel.fraction, channel.peak_fraction);
    div()
        .h(px(8.))
        .flex_1()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let gap = 2.0;
                    let w = (f32::from(bounds.size.width) - gap * (segments as f32 - 1.0)) / segments as f32;
                    let peak_ix = ((peak * segments as f32).ceil() as usize).min(segments);
                    for i in 0..segments {
                        let at = (i as f32 + 1.0) / segments as f32;
                        let colour = if at > 0.9 { red } else if at > 0.7 { amber } else { green };
                        let lit = at <= level + 1e-6 || (i + 1 == peak_ix && peak > 0.0);
                        let x = f32::from(bounds.origin.x) + i as f32 * (w + gap);
                        let b = Bounds::new(point(px(x), bounds.origin.y), size(px(w), bounds.size.height));
                        window.paint_quad(fill(b, hsla(if lit { colour } else { (off & 0xffffff00) | 0x55 })));
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

/// The packet strip: one bar per cell, full height for audio, half for
/// silence, a stub for nothing sent; the height tells it, not only colour.
pub fn packet_strip(p: &RackPalette, cells: Vec<Cell>) -> AnyElement {
    let (sent, silent, idle) = (p.led_green, p.led_amber, p.led_off);
    let count = cells.len();
    let audio = cells.iter().filter(|c| **c == Cell::Sent).count();
    div()
        .id("packet-strip")
        .role(Role::Image)
        .aria_label(SharedString::from(format!(
            "Packets, last 12 seconds: {} of {count} moments with audio",
            audio
        )))
        .test_support()
        .h(px(24.))
        .p(px(3.))
        .rounded(px(3.))
        .bg(hsla(0x050806ff))
        .shadow(inset(2.0, p.bevel))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let n = cells.len().max(1) as f32;
                    let w = f32::from(bounds.size.width) / n;
                    let h = f32::from(bounds.size.height);
                    for (i, cell) in cells.iter().enumerate() {
                        let (colour, height) = match cell {
                            Cell::Sent => (sent, h),
                            Cell::Silent => (silent, h * 0.5),
                            Cell::Idle => (idle, 2.0),
                        };
                        let x = f32::from(bounds.origin.x) + i as f32 * w;
                        let y = f32::from(bounds.origin.y) + h - height;
                        let b = Bounds::new(point(px(x), px(y)), size(px((w - 1.0).max(1.0)), px(height)));
                        window.paint_quad(fill(b, hsla(colour)));
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

/// A paper receipt: the activity log as the printer prints it.
pub fn receipt(p: &RackPalette, title: &str, lines: Vec<AnyElement>) -> AnyElement {
    div()
        .id("receipt")
        .flex()
        .flex_col()
        .px(px(8.))
        .pt(px(8.))
        .pb(px(12.))
        .bg(hsla(p.paper))
        .text_color(hsla(p.ink))
        .font_family(MONO)
        .text_size(px(12.))
        .shadow(vec![BoxShadow::new(px(0.), px(3.), hsla(0x00000066)).blur_radius(px(6.))])
        .child(div().flex().justify_center().font_weight(FontWeight::SEMIBOLD).pb(px(4.)).child(title.to_owned()))
        .children(lines)
        .into_any_element()
}
