//! The Listen form: what plays here, the Macs on the network with their
//! Play / Stop buttons, the latency and the listen volume. Rendered from
//! [`listen_vm`]; the look forwards J/K and ↩ to [`ListenForm::move_row`]
//! and [`ListenForm::run_row`].

use gpui::{
    div, prelude::*, px, Context, ElementId, Entity, Role, SharedString, Subscription, Window,
};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::TestSupportExt as _;

use crate::core::command::Command;
use crate::core::listen::{listen_vm, ListenVm, MacVm};
use crate::core::status::Status;
use crate::ui::forms::{choices, command_button, heading, note, step_row};
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, tokens};
use crate::ui::widgets::{banner, run_command, status_glyph};

pub struct ListenForm {
    model: Entity<AppModel>,
    volume: Entity<SliderState>,
    dragging: bool,
    /// The keyboard row in the Mac list.
    row: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl ListenForm {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let start = f32::from(listen_vm(model.read(cx).snapshot()).volume_percent);
        let volume = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(start)
        });
        let subscriptions = vec![
            cx.observe_in(&model, window, |this: &mut Self, model, window, cx| {
                let vm = listen_vm(model.read(cx).snapshot());
                if !this.dragging {
                    let value = f32::from(vm.volume_percent);
                    if (this.volume.read(cx).value().start() - value).abs() > 0.5 {
                        this.volume
                            .update(cx, |state, cx| state.set_value(value, window, cx));
                    }
                }
                if this.row.is_some_and(|r| r >= vm.macs.len()) {
                    this.row = None;
                }
                cx.notify();
            }),
            cx.subscribe_in(
                &volume,
                window,
                |this, _, event: &SliderEvent, _, cx| match event {
                    SliderEvent::Change(_) => this.dragging = true,
                    SliderEvent::Release(value) => {
                        this.dragging = false;
                        run_command(
                            &this.model,
                            Command::SetListenVolume(value.start() / 100.0),
                            cx,
                        );
                    }
                },
            ),
        ];
        Self {
            model,
            volume,
            dragging: false,
            row: None,
            _subscriptions: subscriptions,
        }
    }

    fn vm(&self, cx: &gpui::App) -> ListenVm {
        listen_vm(self.model.read(cx).snapshot())
    }

    pub fn row(&self) -> Option<usize> {
        self.row
    }

    /// J/K: the next or previous Mac.
    pub fn move_row(&mut self, step: isize, _: &Window, cx: &mut Context<Self>) {
        self.row = step_row(self.vm(cx).macs.len(), self.row, step);
        cx.notify();
    }

    /// ↩: the selected Mac's button.
    pub fn run_row(&mut self, _: &Window, cx: &mut Context<Self>) {
        if let Some(mac) = self.row.and_then(|r| self.vm(cx).macs.get(r).cloned()) {
            run_command(&self.model, mac.action, cx);
        }
    }

    pub fn clear_row(&mut self, cx: &mut Context<Self>) {
        self.row = None;
        cx.notify();
    }
}

fn mac_label(mac: &MacVm) -> SharedString {
    let mut label = mac.name.clone();
    if let Some(note) = mac.note {
        label.push_str(&format!(", {note}"));
    }
    if mac.current {
        label.push_str(", playing here");
    }
    label.into()
}

impl Render for ListenForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let vm = self.vm(cx);
        let model = self.model.clone();
        let status = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .p(px(14.))
            .rounded(px(10.))
            .border_1()
            .border_color(hsla(t.line))
            .bg(hsla(t.surface))
            .child(status_glyph(vm.status, &t, 18.))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .id("listen-headline")
                            .role(Role::Status)
                            .aria_label(SharedString::from(format!(
                                "{}: {}",
                                vm.status.label(),
                                vm.headline
                            )))
                            .test_support()
                            .text_size(px(15.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(vm.headline.clone()),
                    )
                    .child(note(vm.detail.clone(), &t)),
            )
            .when(vm.running, |d| {
                d.child(
                    command_button(&model, "listen-stop", "Stop", Command::StopListening).primary(),
                )
            });
        let row = self.row;
        let macs = vm.macs.iter().enumerate().map(|(i, mac)| {
            div()
                .id(ElementId::Name(format!("listen-mac-{i}").into()))
                .role(Role::ListItem)
                .aria_label(mac_label(mac))
                .aria_selected(row == Some(i))
                .test_support()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .when(mac.current, |d| d.bg(hsla(t.selection)))
                .when(row == Some(i), |d| d.border_1().border_color(hsla(t.focus)))
                .child(status_glyph(
                    if mac.current { vm.status } else { Status::Info },
                    &t,
                    12.,
                ))
                .child(div().flex_1().min_w_0().truncate().child(mac.name.clone()))
                .children(mac.note.map(|n| note(n, &t)))
                .child({
                    let button = command_button(
                        &model,
                        format!("listen-mac-{i}-action"),
                        mac.action_label,
                        mac.action.clone(),
                    );
                    if mac.current {
                        button.ghost()
                    } else {
                        button.primary()
                    }
                })
        });
        div()
            .id("listen-form")
            .role(Role::Group)
            .aria_label("Listen")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(status)
            .children(vm.note.clone().map(|n| banner("listen-note", Status::Attention, n, "", &t)))
            .child(heading("listen-macs", "Macs on the network", &t))
            .child(
                div()
                    .id("listen-macs")
                    .role(Role::List)
                    .aria_label("Macs on the network")
                    .test_support()
                    .flex()
                    .flex_col()
                    .children(macs)
                    .when(vm.macs.is_empty(), |d| d.child(note(vm.empty_text, &t))),
            )
            .child(heading("listen-latency", "Latency", &t))
            .child(choices(&model, "listen-latency", "Listen latency", &vm.latencies))
            .child(note("Lower is quicker but drops out more easily on a busy network. A running receiver restarts.", &t))
            .child(heading("listen-volume", "Volume", &t))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().flex_1().child(Slider::new(&self.volume).accessibility_label("Listen volume")))
                    .child(div().w(px(40.)).child(format!("{} %", vm.volume_percent))),
            )
    }
}
