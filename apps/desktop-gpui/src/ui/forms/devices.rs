//! The Devices form: the handoff switch and status, the Bluetooth devices
//! with their moves, the paired Macs, pairing (a code here, or the code of
//! the other Mac through the text prompt) and the recent moves.

use gpui::{div, prelude::*, px, AnyElement, App, ElementId, Entity, Role, SharedString};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::TestSupportExt as _;

use super::{button, group, muted, subheading};
use crate::core::devices_area::{devices_vm, HandoffAction};
use crate::core::command::Command;
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, Tokens};
use crate::core::status::Status;
use crate::ui::widgets::{run_command, status_glyph};

fn line(id: String, label: String, status: Status, title: String, detail: String, trailing: Option<AnyElement>, t: &Tokens) -> AnyElement {
    div()
        .id(ElementId::Name(id.into()))
        .role(Role::ListItem)
        .aria_label(SharedString::from(label))
        .test_support()
        .flex()
        .items_center()
        .gap(px(8.))
        .py(px(4.))
        .child(status_glyph(status, t, 11.))
        .child(div().flex_1().min_w_0().flex().flex_col().child(title).when(!detail.is_empty(), |d| d.child(muted(detail, t))))
        .children(trailing)
        .into_any_element()
}

fn list(id: &'static str, label: &'static str, rows: Vec<AnyElement>) -> AnyElement {
    div().id(id).role(Role::List).aria_label(label).test_support().flex().flex_col().children(rows).into_any_element()
}

pub fn render(model: &Entity<AppModel>, t: &Tokens, cx: &App) -> AnyElement {
    let vm = devices_vm(model.read(cx).snapshot());
    let toggle_model = model.clone();
    let label = format!("Handoff between Macs: {}", vm.headline);
    let mut form: Vec<AnyElement> = vec![
        Switch::new("handoff-switch")
            .checked(vm.enabled)
            .label("Move Bluetooth devices between my Macs")
            .accessibility_label("Move Bluetooth devices between my Macs")
            .on_click(move |checked, _, cx| run_command(&toggle_model, Command::Handoff(HandoffAction::SetEnabled(*checked)), cx))
            .into_any_element(),
        div()
            .id("handoff-status")
            .role(Role::Status)
            .aria_label(SharedString::from(format!("{}: {}", vm.status.label(), vm.headline)))
            .test_support()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(status_glyph(vm.status, t, 13.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(vm.headline.clone())
                    .when(!vm.detail.is_empty(), |d| d.child(div().id("handoff-detail").test_support().child(muted(vm.detail.clone(), t)))),
            )
            .into_any_element(),
    ];
    if !vm.ready {
        return group("form-devices", label, form);
    }

    form.push(subheading("Urządzenia Bluetooth", t));
    let devices = vm
        .devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let label = format!("{}: {}{}", d.name, d.location, if d.busy { ", moving" } else { "" });
            let actions = div()
                .flex()
                .gap(px(4.))
                .children(d.actions.iter().enumerate().map(|(j, (label, command))| {
                    button(model, format!("bt-device-{i}-{j}"), label.clone(), command.clone()).accessibility_label(command.title())
                }))
                .into_any_element();
            line(format!("bt-device-{i}"), label, d.status, d.name.clone(), d.location.clone(), Some(actions), t)
        })
        .collect();
    form.push(list("bt-devices", "Bluetooth devices", devices));
    if vm.devices.is_empty() {
        form.push(muted(if vm.computers.is_empty() { "Pair a Mac or iPhone to move devices." } else { "No paired Bluetooth devices." }, t));
    }
    if let Some(note) = &vm.devices_note {
        form.push(muted(note.clone(), t));
    }

    form.push(subheading("Moje komputery Mac i iPhone’y", t));
    let macs = vm
        .computers
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let forget = button(model, format!("mac-{i}-forget"), "Forget…", c.forget.clone()).ghost().accessibility_label(format!("Forget {}", c.name));
            line(format!("mac-{i}"), format!("{}: {}", c.name, c.detail), c.status, c.name.clone(), c.detail.clone(), Some(forget.into_any_element()), t)
        })
        .collect();
    form.push(list("macs", "My Macs and iPhones", macs));
    if vm.computers.is_empty() {
        form.push(muted("No Mac or iPhone paired yet.", t));
    }
    if let Some(pairing) = &vm.pairing {
        form.push(
            div()
                .id("pairing-code")
                .role(Role::Status)
                .aria_label(SharedString::from(format!("Pairing code: {}. {}", pairing.code, pairing.detail)))
                .test_support()
                .p(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(hsla(t.line))
                .child(div().flex().gap(px(6.)).child("Pairing code:").child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(pairing.code.clone())))
                .child(muted(pairing.detail.clone(), t))
                .into_any_element(),
        );
    }
    let mut actions = div().flex().flex_wrap().gap(px(6.));
    if let Some((label, command)) = &vm.pairing_action {
        actions = actions.child(button(model, "pairing-action", label.clone(), command.clone()).accessibility_label(command.title()));
    }
    for (i, (label, command)) in vm.join.iter().enumerate() {
        actions = actions.child(button(model, format!("join-{i}"), label.clone(), command.clone()).ghost());
    }
    if let Some(refresh) = &vm.refresh {
        actions = actions.child(button(model, "bt-refresh", "Read devices again", refresh.clone()).ghost());
    }
    form.push(actions.into_any_element());

    if !vm.activity.is_empty() {
        form.push(subheading("Aktywność", t));
        let rows = vm
            .activity
            .iter()
            .enumerate()
            .map(|(i, (status, text))| line(format!("handoff-activity-{i}"), format!("{}: {text}", status.label()), *status, text.clone(), String::new(), None, t))
            .collect();
        form.push(list("handoff-activity", "Handoff activity", rows));
    }
    group("form-devices", label, form)
}
