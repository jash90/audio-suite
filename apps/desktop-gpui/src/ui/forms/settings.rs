//! The Settings form: launch at login (with the approval macOS may ask
//! for) and the latency a receiver starts with. The driver card and the
//! Bluetooth idle form sit beside it.

use gpui::{prelude::*, AnyElement, App, Entity};
use gpui_kit::component::switch::Switch;

use super::{button, group, muted, segmented, subheading};
use crate::core::settings_area::{settings_vm, LATENCY_NOTE, LOGIN_APPROVAL_DETAIL, LOGIN_APPROVAL_TITLE, OPEN_LOGIN_ITEMS};
use crate::core::status::Status;
use crate::ui::model::AppModel;
use crate::ui::theme::Tokens;
use crate::ui::widgets::{banner, run_command};

pub fn render(model: &Entity<AppModel>, t: &Tokens, cx: &App) -> AnyElement {
    let vm = settings_vm(model.read(cx).snapshot());
    let toggle_model = model.clone();
    let toggle = vm.login_toggle.clone();
    let mut children = vec![Switch::new("login-switch")
        .checked(vm.launch_at_login)
        .label("Launch at login")
        .accessibility_label("Launch at login")
        .on_click(move |_, _, cx| run_command(&toggle_model, toggle.clone(), cx))
        .into_any_element()];
    if vm.login_needs_approval {
        children.push(banner("login-approval", Status::Attention, LOGIN_APPROVAL_TITLE, LOGIN_APPROVAL_DETAIL, t).into_any_element());
        children.push(button(model, "login-approval-open", OPEN_LOGIN_ITEMS, vm.open_login_items.clone()).into_any_element());
    }
    children.extend([
        subheading("Latency", t),
        segmented(model, "latency", "Latency", &vm.latencies),
        muted(LATENCY_NOTE, t),
    ]);
    group("form-settings", "Settings", children)
}
