//! The "Disconnect idle Bluetooth headphones" form: the switch, the idle
//! time and the listener's status line (the menu-bar menu shows it too).

use gpui::{div, prelude::*, px, AnyElement, App, Entity, Role, SharedString};
use gpui_kit::component::switch::Switch;
use gpui_kit::TestSupportExt as _;

use super::{group, muted, segmented};
use crate::core::settings_area::settings_vm;
use crate::ui::model::AppModel;
use crate::ui::theme::Tokens;
use crate::ui::widgets::{run_command, status_glyph};

/// `None` where this Mac has no idle listener.
pub fn render(model: &Entity<AppModel>, t: &Tokens, cx: &App) -> Option<AnyElement> {
    let bt = settings_vm(model.read(cx).snapshot()).bt_idle?;
    let toggle_model = model.clone();
    let toggle = bt.toggle.clone();
    let detail = match &bt.error {
        Some(error) if !bt.line.contains(error.as_str()) => format!("{}. {error}", bt.line),
        _ => bt.line.clone(),
    };
    Some(
        group(
            "form-bt-idle",
            "Disconnect idle Bluetooth headphones",
            vec![
                Switch::new("bt-idle-switch")
                    .checked(bt.enabled)
                    .label("Odłączaj nieaktywne słuchawki Bluetooth")
                    .accessibility_label("Disconnect idle Bluetooth headphones")
                    .on_click(move |_, _, cx| run_command(&toggle_model, toggle.clone(), cx))
                    .into_any_element(),
                segmented(model, "bt-idle-time", "Idle time", &bt.times),
                div()
                    .id("bt-idle-status")
                    .role(Role::Status)
                    .aria_label(SharedString::from(format!("{}: {detail}", bt.status.label())))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(status_glyph(bt.status, t, 11.))
                    .child(muted(detail, t))
                    .into_any_element(),
            ],
        ),
    )
}
