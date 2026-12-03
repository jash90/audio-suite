//! The Network form: Tailscale, the stream's path, the manual address (typed
//! here, or picked from the tailnet peers) and the way back to the
//! receivers, and the Internet quality. Rendered from [`network_vm`]; the
//! look forwards J/K and ↩ to the peer list. [`open_address_prompt`] is the
//! "Stream to an address" sheet the palette opens in any look.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, App, Context, ElementId, Entity, Focusable as _, Role, SharedString,
    Subscription, Window,
};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::TestSupportExt as _;

use crate::core::command::Command;
use crate::core::network::{network_vm, peer_title, NetworkVm, PeerVm};
use crate::core::status::Status;
use crate::ui::forms::{choices, command_button, heading, note, step_row};
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, tokens};
use crate::ui::widgets::{run_command, status_glyph};

const ADDRESS_HINT: &str = "A phone's IP address or its Tailscale name, with an optional port. It wins over the receivers.";

pub struct NetworkForm {
    model: Entity<AppModel>,
    address: Entity<InputState>,
    /// The saved address the field last showed (it follows saves, not typing).
    shown: Option<String>,
    /// The keyboard row in the peer list.
    row: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl NetworkForm {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let shown = network_vm(model.read(cx).snapshot()).manual_address;
        let start = shown.clone().unwrap_or_default();
        let address = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("100.64.0.10 or phone-name")
                .default_value(start)
        });
        let subscriptions = vec![
            cx.observe_in(&model, window, |this: &mut Self, model, window, cx| {
                let vm = network_vm(model.read(cx).snapshot());
                if vm.manual_address != this.shown {
                    this.shown = vm.manual_address.clone();
                    let text = vm.manual_address.unwrap_or_default();
                    this.address
                        .update(cx, |state, cx| state.set_value(text, window, cx));
                }
                if this.row.is_some_and(|r| r >= vm.peers.len()) {
                    this.row = None;
                }
                cx.notify();
            }),
            cx.subscribe_in(&address, window, |this, _, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.use_typed(cx);
                }
            }),
        ];
        Self {
            model,
            address,
            shown,
            row: None,
            _subscriptions: subscriptions,
        }
    }

    fn vm(&self, cx: &App) -> NetworkVm {
        network_vm(self.model.read(cx).snapshot())
    }

    fn use_typed(&mut self, cx: &mut Context<Self>) {
        let text = self.address.read(cx).value().trim().to_owned();
        if !text.is_empty() {
            run_command(&self.model, Command::UseManualAddress(text), cx);
        }
    }

    pub fn row(&self) -> Option<usize> {
        self.row
    }

    /// J/K: the next or previous peer.
    /// The address field has focus: ↩ and the arrows that propagate from a
    /// one-line field to the list keys are the field's.
    fn typing(&self, window: &Window, cx: &App) -> bool {
        self.address.read(cx).focus_handle(cx).is_focused(window)
    }

    pub fn move_row(&mut self, step: isize, window: &Window, cx: &mut Context<Self>) {
        if self.typing(window, cx) {
            return;
        }
        self.row = step_row(self.vm(cx).peers.len(), self.row, step);
        cx.notify();
    }

    /// ↩: streams to the selected peer.
    pub fn run_row(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.typing(window, cx) {
            return;
        }
        if let Some(peer) = self.row.and_then(|r| self.vm(cx).peers.get(r).cloned()) {
            run_command(&self.model, peer.command, cx);
        }
    }

    pub fn clear_row(&mut self, cx: &mut Context<Self>) {
        self.row = None;
        cx.notify();
    }
}

fn peer_label(peer: &PeerVm) -> SharedString {
    let chosen = if peer.chosen { ", streaming here" } else { "" };
    format!("{}, {}{chosen}", peer_title(peer), peer.detail).into()
}

impl Render for NetworkForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let vm = self.vm(cx);
        let model = self.model.clone();
        let row = self.row;
        let manual_line = match (&vm.manual_address, vm.manual_tag) {
            (Some(address), Some(tag)) => format!("{address} ({tag})"),
            (Some(address), None) => {
                format!("{address} (not used: the receivers on the network are)")
            }
            (None, _) => "None: the stream goes to the receivers on the network.".to_owned(),
        };
        let peers = vm.peers.iter().enumerate().map(|(i, peer)| {
            let status = if peer.chosen {
                Status::Ok
            } else if peer.online {
                Status::Info
            } else {
                Status::Off
            };
            div()
                .id(ElementId::Name(format!("peer-{i}").into()))
                .role(Role::ListItem)
                .aria_label(peer_label(peer))
                .aria_selected(row == Some(i))
                .test_support()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .when(peer.chosen, |d| d.bg(hsla(t.selection)))
                .when(row == Some(i), |d| d.border_1().border_color(hsla(t.focus)))
                .child(status_glyph(status, &t, 12.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().truncate().child(peer.name.clone()))
                        .child(note(
                            peer.dns_name
                                .clone()
                                .map_or(peer.detail.clone(), |d| format!("{d} · {}", peer.detail)),
                            &t,
                        )),
                )
                .when(!peer.chosen, |d| {
                    d.child(
                        command_button(
                            &model,
                            format!("peer-{i}-use"),
                            "Stream here",
                            peer.command.clone(),
                        )
                        .ghost(),
                    )
                })
        });
        let typed = cx.listener(|this, _, _, cx| this.use_typed(cx));
        div()
            .id("network-form")
            .role(Role::Group)
            .aria_label("Network")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .id("network-tailscale")
                    .role(Role::Status)
                    .aria_label(SharedString::from(vm.tailscale_label.clone()))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(status_glyph(vm.tailscale_status, &t, 13.))
                    .child(vm.tailscale_label.clone()),
            )
            .children(
                vm.path_label
                    .clone()
                    .map(|path| note(format!("Path: {path}"), &t)),
            )
            .child(heading("manual", "Manual address", &t))
            .child(
                div()
                    .id("manual-current")
                    .role(Role::Status)
                    .aria_label(SharedString::from(format!("Manual address: {manual_line}")))
                    .test_support()
                    .child(manual_line),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div().flex_1().child(
                            Input::new(&self.address)
                                .id("manual-address")
                                .aria_label("Manual address")
                                .small(),
                        ),
                    )
                    .child(
                        gpui_kit::component::button::Button::new("manual-use")
                            .label("Use")
                            .small()
                            .primary()
                            .on_click(typed),
                    )
                    .when(vm.manual_chosen, |d| {
                        d.child(
                            command_button(
                                &model,
                                "manual-receivers",
                                "Use receivers",
                                Command::UseReceivers,
                            )
                            .ghost(),
                        )
                    }),
            )
            .child(note(ADDRESS_HINT, &t))
            .child(heading("peers", "Tailscale devices", &t))
            .child(
                div()
                    .id("peers")
                    .role(Role::List)
                    .aria_label("Tailscale devices")
                    .test_support()
                    .flex()
                    .flex_col()
                    .children(peers)
                    .when(vm.peers.is_empty(), |d| d.child(note(vm.peers_empty, &t))),
            )
            .when(!vm.internet_qualities.is_empty(), |d| {
                d.child(heading("internet-quality", "Internet quality", &t))
                    .child(choices(
                        &model,
                        "internet-quality",
                        "Internet quality",
                        &vm.internet_qualities,
                    ))
                    .child(note(
                        vm.profile_note.clone().unwrap_or_else(|| {
                            "Used when the phone is reached over the Internet (Tailscale).".into()
                        }),
                        &t,
                    ))
            })
    }
}

/// The "Stream to an address" sheet: one field, prefilled with the saved
/// address; OK (or ↩) streams there, a refusal shows as a failure.
pub fn open_address_prompt(model: Entity<AppModel>, window: &mut Window, cx: &mut App) {
    let saved = network_vm(model.read(cx).snapshot())
        .manual_address
        .unwrap_or_default();
    let field = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("100.64.0.10 or phone-name")
            .default_value(saved)
    });
    let focused = Rc::new(Cell::new(false));
    window.open_alert_dialog(cx, move |dialog, window, cx| {
        if !focused.replace(true) {
            field.update(cx, |state, cx| state.focus(window, cx));
        }
        let model = model.clone();
        let read = field.clone();
        dialog
            .title("Stream to an address")
            .description(ADDRESS_HINT)
            .child(
                Input::new(&field)
                    .id("address-prompt")
                    .aria_label("Address"),
            )
            .ok_text("Stream")
            .cancel_text("Cancel")
            .show_cancel(true)
            .on_ok(move |_, _, cx| {
                let text = read.read(cx).value().trim().to_owned();
                if text.is_empty() {
                    return false;
                }
                run_command(&model, Command::UseManualAddress(text), cx);
                true
            })
    });
}
