//! This Mac's sound: its output, its volume and its input as System
//! Settings > Sound shows them (the same devices, the same selection). A
//! pick here changes the system default, for every app; the volume is the
//! one the volume keys change. The Send area's "Send from" only picks what
//! the phone hears.

use gpui::{div, prelude::*, px, Context, Entity, Subscription, Window};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};

use super::{group, muted, segmented, subheading};
use crate::core::command::Command;
use crate::core::view_model::sound_vm;
use crate::ui::model::AppModel;
use crate::ui::theme::tokens;
use crate::ui::widgets::run_command;

pub struct SoundForm {
    model: Entity<AppModel>,
    volume: Entity<SliderState>,
    dragging: bool,
    _subscriptions: Vec<Subscription>,
}

impl SoundForm {
    pub(crate) fn volume_control(&self, percent: Option<u8>, t: &crate::ui::theme::Tokens) -> gpui::AnyElement {
        match percent {
            Some(percent) => div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(div().flex_1().child(Slider::new(&self.volume).accessibility_label("Mac volume")))
                .child(div().w(px(40.)).child(format!("{percent} %")))
                .into_any_element(),
            None => muted("Set volume on the device.", t),
        }
    }


    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let start = sound_vm(model.read(cx).snapshot()).and_then(|vm| vm.volume_percent).unwrap_or(0);
        let volume = cx.new(|_| SliderState::new().min(0.).max(100.).step(1.).default_value(f32::from(start)));
        let subscriptions = vec![
            // The keys or the Sound menu moved it: follow, unless dragging.
            cx.observe_in(&model, window, |this: &mut Self, model, window, cx| {
                let percent = sound_vm(model.read(cx).snapshot()).and_then(|vm| vm.volume_percent);
                if let (Some(percent), false) = (percent, this.dragging) {
                    let value = f32::from(percent);
                    if (this.volume.read(cx).value().start() - value).abs() > 0.5 {
                        this.volume.update(cx, |state, cx| state.set_value(value, window, cx));
                    }
                }
                cx.notify();
            }),
            cx.subscribe_in(&volume, window, |this, _, event: &SliderEvent, _, cx| match event {
                SliderEvent::Change(_) => this.dragging = true,
                SliderEvent::Release(value) => {
                    this.dragging = false;
                    run_command(&this.model, Command::SetSystemVolume(value.start() / 100.0), cx);
                }
            }),
        ];
        Self { model, volume, dragging: false, _subscriptions: subscriptions }
    }
}

impl Render for SoundForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // Nothing where the system devices are not known (not macOS).
        let Some(vm) = sound_vm(self.model.read(cx).snapshot()) else { return div() };
        let volume = self.volume_control(vm.volume_percent, &t);
        div().child(group(
            "form-sound",
            "This Mac's sound",
            vec![
                subheading("Wyjście", &t),
                segmented(&self.model, "sound-output", "Mac output", &vm.outputs),
                subheading("Głośność lokalna", &t),
                volume,
                subheading("Wejście", &t),
                segmented(&self.model, "sound-input", "Mac input", &vm.inputs),
                muted("Changes it for every app, as System Settings does.", &t),
            ],
        ))
    }
}
