//! The Settings form: the look (Standard or the Rack),
//! launch at login (with the approval macOS may ask for), the latency a
//! receiver starts with and the logs. The driver card and the Bluetooth
//! idle form sit beside it.

use gpui::{prelude::*, AnyElement, App, Entity};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::switch::Switch;

use super::{button, group, muted, segmented, subheading};
use crate::core::settings_area::{settings_vm, DIAGNOSTIC_LOGS_NOTE, EXPORT_LOGS, LATENCY_NOTE, LOGIN_APPROVAL_DETAIL, LOGIN_APPROVAL_TITLE, OPEN_LOGIN_ITEMS};
use crate::core::command::Command;
use crate::core::look_id::LookId;
use crate::core::status::Status;
use crate::core::view_model::OptionVm;
use crate::ui::model::AppModel;
use crate::ui::theme::Tokens;
use crate::ui::widgets::{banner, run_command};

pub fn render(model: &Entity<AppModel>, t: &Tokens, cx: &App) -> AnyElement {
    let vm = settings_vm(model.read(cx).snapshot());
    let current = model.read(cx).look();
    let looks: Vec<OptionVm> = LookId::ALL
        .into_iter()
        .map(|look| OptionVm { label: look.name().to_owned(), note: None, selected: look == current, command: Command::SwitchLook(look) })
        .collect();
    let toggle_model = model.clone();
    let toggle = vm.login_toggle.clone();
    let mut children = vec![Switch::new("login-switch")
        .checked(vm.launch_at_login)
        .label("Uruchamiaj po zalogowaniu")
        .accessibility_label("Launch at login")
        .on_click(move |_, _, cx| run_command(&toggle_model, toggle.clone(), cx))
        .into_any_element()];
    if vm.login_needs_approval {
        children.push(banner("login-approval", Status::Attention, LOGIN_APPROVAL_TITLE, LOGIN_APPROVAL_DETAIL, t).into_any_element());
        children.push(button(model, "login-approval-open", OPEN_LOGIN_ITEMS, vm.open_login_items.clone()).into_any_element());
    }
    children.extend([
        subheading("Wygląd", t),
        segmented(model, "look", "Look", &looks),
        subheading("Opóźnienie", t),
        segmented(model, "latency", "Latency", &vm.latencies),
        muted(LATENCY_NOTE, t),
    ]);
    let logs_model = model.clone();
    let logs_toggle = vm.logs_toggle.clone();
    children.extend([
        subheading("Dzienniki", t),
        Switch::new("logs-switch")
            .checked(vm.diagnostic_logs)
            .label("Szczegółowe dzienniki")
            .accessibility_label("Detailed logs")
            .on_click(move |_, _, cx| run_command(&logs_model, logs_toggle.clone(), cx))
            .into_any_element(),
        muted(DIAGNOSTIC_LOGS_NOTE, t),
        button(model, "logs-export", EXPORT_LOGS, vm.export_logs.clone()).into_any_element(),
    ]);
    if let Some(update) = &vm.update {
        children.push(subheading("Aktualizacje", t));
        children.push(muted(update.line.clone(), t));
        if let Some((label, command)) = &update.action {
            let b = button(model, "update-action", label.clone(), command.clone());
            children.push(if update.available { b.primary() } else { b }.into_any_element());
        }
    }
    group("form-settings", "Settings", children)
}
