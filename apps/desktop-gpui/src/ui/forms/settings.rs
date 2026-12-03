//! The Settings form: launch at login and the latency a receiver starts
//! with. The driver card and the Bluetooth idle form sit beside it.

use gpui::{prelude::*, AnyElement, App, Entity};
use gpui_kit::component::switch::Switch;

use super::{group, muted, segmented, subheading};
use crate::core::settings_area::{settings_vm, LATENCY_NOTE};
use crate::ui::model::AppModel;
use crate::ui::theme::Tokens;
use crate::ui::widgets::run_command;

pub fn render(model: &Entity<AppModel>, t: &Tokens, cx: &App) -> AnyElement {
    let vm = settings_vm(model.read(cx).snapshot());
    let toggle_model = model.clone();
    let toggle = vm.login_toggle.clone();
    group(
        "form-settings",
        "Settings",
        vec![
            Switch::new("login-switch")
                .checked(vm.launch_at_login)
                .label("Launch at login")
                .accessibility_label("Launch at login")
                .on_click(move |_, _, cx| run_command(&toggle_model, toggle.clone(), cx))
                .into_any_element(),
            subheading("Latency", t),
            segmented(model, "latency", "Latency", &vm.latencies),
            muted(LATENCY_NOTE, t),
        ],
    )
}
