//! The output level for meters. It lives in an entity of its own, which a
//! look creates for its meters. That entity polls the backend several times
//! a second, but only while the window is open and the stream goes out.
//! This keeps the app model, and every view observing it, from being
//! notified at meter rate. Under Reduce Motion it reads at most twice a
//! second and the meters jump without ballistics.

use std::time::{Duration, Instant};

use gpui::{Context, Entity, Subscription, Task};

use crate::core::telemetry::{LevelVm, Levels};
use crate::ui::model::AppModel;

/// How often a shown meter reads the level (about 15 Hz).
pub const LEVEL_POLL: Duration = Duration::from_millis(66);
/// The same under Reduce Motion: at most 2 updates a second.
pub const REDUCED_LEVEL_POLL: Duration = Duration::from_millis(500);

pub struct LevelMeter {
    model: Entity<AppModel>,
    levels: Levels,
    /// The poll, while the stream goes out and the window is open.
    poll: Option<Task<()>>,
    _observe: Subscription,
}

impl LevelMeter {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&model, |this, _, cx| this.sync(cx));
        let mut meter = Self { model, levels: Levels::default(), poll: None, _observe: observe };
        meter.sync(cx);
        meter
    }

    pub fn vm(&self) -> LevelVm {
        self.levels.vm()
    }

    /// Polling now.
    pub fn live(&self) -> bool {
        self.poll.is_some()
    }

    fn should_poll(&self, cx: &gpui::App) -> bool {
        let model = self.model.read(cx);
        model.window_open() && model.snapshot().sending()
    }

    /// Starts or stops the poll as the stream and the window come and go.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let wanted = self.should_poll(cx);
        if wanted == self.poll.is_some() {
            return;
        }
        if !wanted {
            self.poll = None;
            self.levels.reset();
            cx.notify();
            return;
        }
        self.poll = Some(cx.spawn(async move |this, cx| {
            let mut last = Instant::now();
            loop {
                let Ok((backend, reduce)) =
                    this.update(cx, |this, cx| (this.model.read(cx).backend(), cx.reduce_motion()))
                else {
                    break;
                };
                let executor = cx.background_executor().clone();
                let peaks = executor.spawn(async move { backend.send_level() }).await;
                let dt = last.elapsed().as_secs_f32();
                last = Instant::now();
                let updated = this.update(cx, |this, cx| {
                    this.levels.update(peaks, dt, reduce);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
                executor.timer(if reduce { REDUCED_LEVEL_POLL } else { LEVEL_POLL }).await;
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use gpui::{AppContext as _, TestAppContext};

    use crate::core::command::Command;
    use crate::core::look_id::WindowSettingsStore;

    #[gpui::test]
    fn the_meter_polls_only_while_sending_with_the_window_open(cx: &mut TestAppContext) {
        let backend = Arc::new(crate::core::demo::backend_with(Some("1.0"), false, |e| e.connect_after = 0.0));
        let model = cx.new(|_| AppModel::new(backend, WindowSettingsStore::memory()));
        let meter = cx.new(|cx| LevelMeter::new(model.clone(), cx));
        model.update(cx, |m, cx| m.run(Command::StartSending, cx));
        cx.run_until_parked();
        assert!(!meter.read_with(cx, |m, _| m.live()), "the window is closed");

        model.update(cx, |m, cx| m.set_window_open(true, cx));
        cx.run_until_parked();
        assert!(meter.read_with(cx, |m, _| m.live()));
        cx.executor().advance_clock(LEVEL_POLL * 3);
        cx.run_until_parked();
        assert!(meter.read_with(cx, |m, _| m.vm().active), "the demo stream moves the meter");

        model.update(cx, |m, cx| m.run(Command::StopSending, cx));
        cx.run_until_parked();
        assert!(!meter.read_with(cx, |m, _| m.live()), "no poll without a stream");
        assert!(!meter.read_with(cx, |m, _| m.vm().active), "back to silence");
    }
}
