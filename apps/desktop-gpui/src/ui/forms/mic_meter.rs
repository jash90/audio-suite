//! The Talk through iPhone level meter. Its own entity, so the ten reads a
//! second redraw the meter only, and the reads run only while the meter
//! shows (mic audio arrives) and the app model says the window is open. A
//! closed window's snapshot is not refreshed (it may still say "mic live"),
//! so the window state stops the reads, not the snapshot.

use gpui::{div, prelude::*, px, Context, Entity, Role, SharedString, Subscription, Task, Window};
use gpui_kit::TestSupportExt as _;

use crate::core::mic_meter::{meter_visible, meter_vm, METER_FLOOR_DB, METER_POLL};
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, tokens};

pub struct MicMeter {
    model: Entity<AppModel>,
    db: f32,
    poll: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl MicMeter {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.observe(&model, |this, _, cx| this.sync(cx))];
        let mut meter = Self {
            model,
            db: METER_FLOOR_DB,
            poll: None,
            _subscriptions: subscriptions,
        };
        meter.sync(cx);
        meter
    }

    /// Reading the level now.
    pub fn polling(&self) -> bool {
        self.poll.is_some()
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let visible = model.window_open() && meter_visible(model.snapshot());
        if visible && self.poll.is_none() {
            let backend = self.model.read(cx).backend();
            self.poll = Some(cx.spawn(async move |this, cx| loop {
                let reader = backend.clone();
                let db = cx
                    .background_executor()
                    .spawn(async move { reader.mic_level() })
                    .await;
                let updated = this.update(cx, |meter, cx| {
                    if meter.db != db {
                        meter.db = db;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
                cx.background_executor().timer(METER_POLL).await;
            }));
            cx.notify();
        } else if !visible && self.poll.is_some() {
            self.poll = None;
            self.db = METER_FLOOR_DB;
            cx.notify();
        }
    }
}

impl Render for MicMeter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.poll.is_none() {
            return div().into_any_element();
        }
        let t = tokens(cx);
        let vm = meter_vm(self.db);
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .id("mic-meter")
                    .role(Role::Meter)
                    .aria_label("Phone mic level")
                    .aria_value(SharedString::from(vm.text.clone()))
                    .aria_numeric_value(f64::from(vm.db))
                    .aria_min_numeric_value(f64::from(METER_FLOOR_DB))
                    .aria_max_numeric_value(0.0)
                    .test_support()
                    .flex_1()
                    .h(px(6.))
                    .rounded(px(3.))
                    .bg(hsla(t.track))
                    .child(
                        div()
                            .h_full()
                            .rounded(px(3.))
                            .bg(hsla(t.accent))
                            .w(gpui::relative(vm.fraction)),
                    ),
            )
            .child(
                div()
                    .w(px(48.))
                    .text_size(px(11.))
                    .text_color(hsla(t.muted_text))
                    .child(vm.text),
            )
            .into_any_element()
    }
}
