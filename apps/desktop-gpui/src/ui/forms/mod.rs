//! Layer 2: each area's controls as look-independent forms, driven by the
//! core view models. A look composes a form (places it, frames it) and
//! forwards its list keys to it; it never rebuilds an area's controls. A
//! form runs commands through the app model only, so every control it
//! shows is also a palette entry.
//!
//! - [`listen`]: the Listen area (play another Mac here).
//! - [`network`]: Tailscale, the manual address, tailnet peers, Internet
//!   quality, and the "Stream to an address" prompt.
//! - [`mic_meter`]: the Talk through iPhone level meter.
//! - [`permission`]: the banner for a privacy permission in the way.

pub mod listen;
pub mod mic_meter;
pub mod network;
pub mod permission;

use gpui::{div, prelude::*, px, AnyElement, ElementId, Entity, Role, SharedString};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::TestSupportExt as _;

use crate::core::command::Command;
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
