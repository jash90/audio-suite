//! Layer 2: each area's controls as look-independent forms, driven by the
//! core view models. A look composes a form (places it, frames it, in what
//! order) and forwards its list keys to it; it never rebuilds an area's
//! controls, so a new look gets every area's controls for free. A form
//! runs commands through the app model only, so every control it shows is
//! also a palette entry.
//!
//! - [`listen`]: the Listen area (play another Mac here).
//! - [`network`]: Tailscale, the manual address, tailnet peers, Internet
//!   quality, and the "Stream to an address" prompt.
//! - [`mic_meter`]: the Talk through iPhone level meter.
//! - [`permission`]: the banner for a privacy permission in the way.
//! - [`now_playing`], [`apps`], [`devices`], [`settings`], [`bt_idle`]:
//!   the Send area's track line, per-app audio, handoff between Macs, the
//!   preferences and the Bluetooth idle disconnect. Each has a root element
//!   with a stable id ([`FORMS`]), a role and an accessible name; every
//!   control in it has one too.

pub mod apps;
pub mod bt_idle;
pub mod devices;
pub mod listen;
pub mod mic_meter;
pub mod network;
pub mod now_playing;
pub mod permission;
pub mod settings;

use gpui::{div, prelude::*, px, AnyElement, ElementId, Entity, Role, SharedString};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::TestSupportExt as _;

use crate::core::command::{Area, Command};
use crate::core::view_model::OptionVm;
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, Tokens};
use crate::ui::widgets::run_command;

/// A small button that runs `command`.
pub fn command_button(
    model: &Entity<AppModel>,
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    command: Command,
) -> Button {
    let model = model.clone();
    Button::new(ElementId::Name(id.into()))
        .label(label.into())
        .small()
        .on_click(move |_, _, cx| run_command(&model, command.clone(), cx))
}

pub fn heading(id: &str, text: &str, t: &Tokens) -> AnyElement {
    div()
        .id(ElementId::Name(format!("{id}-heading").into()))
        .role(Role::Heading)
        .pt(px(12.))
        .pb(px(4.))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(hsla(t.muted_text))
        .child(text.to_uppercase())
        .into_any_element()
}

pub fn note(text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    div()
        .text_size(px(12.))
        .text_color(hsla(t.muted_text))
        .child(text.into())
        .into_any_element()
}

/// A row of choices (a radio group of toggle buttons).
pub fn choices(
    model: &Entity<AppModel>,
    id: &str,
    label: &str,
    options: &[OptionVm],
) -> AnyElement {
    div()
        .id(ElementId::Name(id.to_owned().into()))
        .role(Role::RadioGroup)
        .aria_label(SharedString::from(label.to_owned()))
        .test_support()
        .flex()
        .flex_wrap()
        .gap(px(4.))
        .children(options.iter().enumerate().map(|(i, o)| {
            command_button(
                model,
                format!("{id}-{i}"),
                o.label.clone(),
                o.command.clone(),
            )
            .ghost()
            .toggled(o.selected)
        }))
        .into_any_element()
}

/// One keyboard step through `len` rows from `at` (wrapping).
pub fn step_row(len: usize, at: Option<usize>, step: isize) -> Option<usize> {
    (len > 0).then(|| {
        at.map_or(if step > 0 { 0 } else { len - 1 }, |p| {
            (p as isize + step).rem_euclid(len as isize) as usize
        })
    })
}

/// Every form: its root element id and the area it belongs to. The
/// coverage test opens each area in every look and checks the form is there.
pub const FORMS: [(&str, Area); 5] = [
    ("form-now-playing", Area::Send),
    ("form-apps", Area::Apps),
    ("form-devices", Area::Devices),
    ("form-settings", Area::Settings),
    ("form-bt-idle", Area::Settings),
];

/// The forms of `area`, by id.
pub fn forms_in(area: Area) -> impl Iterator<Item = &'static str> {
    FORMS.into_iter().filter(move |(_, a)| *a == area).map(|(id, _)| id)
}

/// A form's root: a labelled group of `children`.
pub fn group(id: &'static str, label: impl Into<SharedString>, children: Vec<AnyElement>) -> AnyElement {
    div().id(id).role(Role::Group).aria_label(label.into()).test_support().flex().flex_col().gap(px(8.)).children(children).into_any_element()
}

/// A heading inside a form (no id of its own to pass).
pub fn subheading(text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    let text: SharedString = text.into();
    div()
        .id(ElementId::Name(format!("form-heading-{text}").into()))
        .role(Role::Heading)
        .pt(px(6.))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(hsla(t.muted_text))
        .child(text.to_uppercase())
        .into_any_element()
}

pub fn muted(text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    div().text_size(px(12.)).text_color(hsla(t.muted_text)).child(text.into()).into_any_element()
}

/// A button that runs `command`; its label is its accessible name unless
/// `label` says otherwise.
pub fn button(model: &Entity<AppModel>, id: impl Into<String>, label: impl Into<SharedString>, command: Command) -> Button {
    let model = model.clone();
    Button::new(ElementId::Name(id.into().into()))
        .label(label.into())
        .small()
        .on_click(move |_, _, cx| run_command(&model, command.clone(), cx))
}

/// A pick list as a row of toggle buttons (one selected).
pub fn segmented(model: &Entity<AppModel>, id: &str, label: impl Into<SharedString>, options: &[OptionVm]) -> AnyElement {
    let label: SharedString = label.into();
    div()
        .id(ElementId::Name(id.to_owned().into()))
        .role(Role::RadioGroup)
        .aria_label(label.clone())
        .test_support()
        .flex()
        .flex_wrap()
        .gap(px(4.))
        .children(options.iter().enumerate().map(|(i, o)| {
            button(model, format!("{id}-{i}"), o.label.clone(), o.command.clone())
                .ghost()
                .toggled(o.selected)
                .accessibility_label(format!("{label}: {}{}", o.label, if o.selected { ", selected" } else { "" }))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::step_row;

    #[test]
    fn rows_wrap_both_ways() {
        assert_eq!(step_row(0, None, 1), None);
        assert_eq!(step_row(3, None, 1), Some(0));
        assert_eq!(step_row(3, None, -1), Some(2));
        assert_eq!(step_row(3, Some(2), 1), Some(0));
        assert_eq!(step_row(3, Some(0), -1), Some(2));
    }
}
