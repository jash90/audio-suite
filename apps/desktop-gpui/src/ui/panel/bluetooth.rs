//! Quick handoff uses only actions offered by the paired peers in the latest snapshot.
use super::*;
use crate::core::devices_area::{devices_vm, DeviceVm, HandoffAction};
use crate::core::status::Status;

impl MenuBarPanel {
    fn bluetooth_action(&self, id: String, label: String, command: Command, cx: &Context<Self>) -> Button {
        Button::new(ElementId::Name(id.into()))
            .label(label.clone())
            .accessibility_label(label)
            .small()
            .disabled(self.model.read(cx).handoff_busy())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.bluetooth_error = None;
                run_command(&this.model, command.clone(), cx);
                cx.notify();
            }))
    }

    pub(super) fn bluetooth_section(&self, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let model = self.model.read(cx);
        let vm = devices_vm(model.snapshot());
        let note = |text: String| div().text_size(px(12.)).text_color(hsla(t.muted_text)).child(text);
        let mut page = div()
            .id("panel-bluetooth")
            .role(Role::Group)
            .aria_label("Bluetooth między Macami")
            .test_support()
            .flex_none()
            .flex()
            .flex_col()
            .bg(hsla(t.surface))
            .border_b_1()
            .border_color(hsla(t.line))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(38.))
                    .px(px(16.))
                    .gap(px(8.))
                    .child(
                        gpui_kit::component::Icon::default()
                            .data(include_bytes!("../../../assets/icons/bluetooth.svg"))
                            .size(px(18.))
                            .text_color(hsla(t.accent)),
                    )
                    .child(div().flex_1().font_weight(gpui::FontWeight::SEMIBOLD).child("Bluetooth między Macami"))
                    .when(model.loaded() && !vm.enabled, |d| {
                        d.child(self.bluetooth_action("panel-bt-enable".into(), "Włącz".into(), vm.toggle.clone(), cx).primary())
                    })
                    .when_some(vm.refresh, |d, cmd| {
                        d.child(self.bluetooth_action("panel-bt-refresh".into(), "Odśwież".into(), cmd, cx).ghost().text_color(hsla(t.accent)))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .px(px(16.))
                    .gap(px(6.))
                    .text_size(px(12.))
                    .when_some(self.bluetooth_error.clone(), |d, error| d.child(div().text_color(hsla(t.danger)).child(error)))
                    .when(!model.loaded(), |d| d.child("Odczytuję urządzenia…"))
                    .when(vm.enabled && !vm.ready, |d| d.child(vm.headline.clone()))
                    .when(vm.enabled && !vm.detail.is_empty() && vm.detail != crate::core::devices_area::IDLE, |d| d.child(note(vm.detail.clone())))
                    .when(vm.ready && vm.computers.is_empty(), |d| d.child("Sparuj drugi komputer w sekcji Urządzenia."))
                    .when(vm.ready && !vm.computers.is_empty() && !vm.computers.iter().any(|c| c.status == Status::Ok), |d| {
                        d.child("Brak dostępnych komputerów. Otwórz Audio Suite na drugim Macu.")
                    })
                    .when(vm.ready && vm.devices.is_empty(), |d| d.child(note("Nie znaleziono urządzeń Bluetooth.".into())))
                    .when_some(vm.devices_note, |d, text| d.child(note(text))),
            );
        if vm.ready {
            let card_for = |(i, device): (usize, &DeviceVm)| {
                let location = match device.location.as_str() {
                    _ if device.busy => "Przełączanie…",
                    "Connected here" | "Here" => "Ten Mac",
                    "Not connected" => "Brak połączenia",
                    other => other.strip_prefix("On ").unwrap_or(other),
                };
                let mut card = div()
                    .id(ElementId::Name(format!("panel-bt-device-{i}").into()))
                    .role(Role::Group)
                    .aria_label(SharedString::from(device.name.clone()))
                    .test_support()
                    .mx(px(14.))
                    .mb(px(10.))
                    .p(px(8.))
                    .rounded(px(12.))
                    .bg(hsla(t.window))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div().flex().items_center().gap(px(8.)).child(status_glyph(device.status, t, 11.)).child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_weight(gpui::FontWeight::BOLD).child(device.name.clone()))
                                .child(note(location.into())),
                        ),
                    );
                if !device.busy {
                    for (j, (fallback, command)) in device.actions.iter().enumerate() {
                        let Command::Handoff(HandoffAction::Move { computer, plan, .. }) = command else { continue };
                        let target = vm.computers.iter().find(|c| &c.id == computer);
                        let label = match (plan.as_str(), target) {
                            ("give", Some(c)) => format!("Przenieś na {}", c.name),
                            ("take", Some(c)) => format!("Przejmij z {}", c.name),
                            _ => fallback.clone(),
                        };
                        card =
                            card.child(self.bluetooth_action(format!("panel-bt-{i}-{j}"), label, command.clone(), cx).primary().h(px(32.)).w_full());
                    }
                    if device.actions.is_empty() && vm.computers.iter().any(|c| c.status == Status::Ok) {
                        card = card.child(note("Brak dostępnego przełączenia. Sprawdź parowanie urządzenia na obu Macach.".into()));
                    }
                }
                card
            };
            // Keep the original indices for control IDs even when the groups change.
            let (available, others): (Vec<_>, Vec<_>) =
                vm.devices.iter().enumerate().partition(|(_, device)| !device.busy && !device.actions.is_empty());
            if others.iter().any(|(_, device)| device.busy) {
                page = page.child(div().px(px(16.)).pb(px(10.)).child("Trwa przełączanie…"));
            } else if available.is_empty() && !others.is_empty() && vm.computers.iter().any(|c| c.status == Status::Ok) {
                page = page.child(div().px(px(16.)).pb(px(10.)).child("Teraz nie można przełączyć żadnego urządzenia."));
            }
            page = page.children(available.into_iter().map(&card_for));
            if !others.is_empty() {
                let expanded = self.show_other_devices;
                let label = format!("Pozostałe urządzenia ({})", others.len());
                page = page.child(
                    div()
                        .id("panel-bt-others")
                        .role(Role::Button)
                        .aria_label(SharedString::from(label.clone()))
                        .test_support()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(16.))
                        .h(px(32.))
                        .mb(px(8.))
                        .text_color(hsla(t.accent))
                        .cursor_pointer()
                        .hover(|d| d.bg(hsla(t.hover)))
                        .child(label)
                        .child(if expanded { "⌃" } else { "⌄" })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_other_devices = !this.show_other_devices;
                            cx.notify();
                        })),
                );
                if expanded {
                    page = page.children(others.into_iter().map(card_for));
                }
            }
            if let Some((status, text)) = vm.activity.first().filter(|(status, _)| *status == Status::Problem) {
                page = page
                    .child(div().px(px(16.)).pb(px(10.)).flex().gap(px(8.)).child(status_glyph(*status, t, 11.)).child(note(text.clone()).flex_1()));
            }
        }
        page.when(vm.ready && vm.computers.is_empty(), |d| d.child(self.link("panel-bt-settings", Area::Devices, "Urządzenia i parowanie", "", t)))
            .into_any_element()
    }
}
