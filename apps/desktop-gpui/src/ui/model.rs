//! The app model: one entity for the whole app (it outlives the window).
//! It owns the backend, the last snapshot, the activity feed and the look
//! choice, and it is the single place a command is run:
//!
//! - backend commands go to a background thread (the core may block);
//! - commands that need a confirmation are handed to the window first;
//! - shell and look commands become [`ModelEvent::Intent`]s, which the
//!   window shell, the current look and the app react to.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, EventEmitter, Task};
use suite_desktop_core::app_nap::NapGuard;

use crate::core::activity::ActivityFeed;
use crate::core::backend::Backend;
use crate::core::command::{palette_entries, Command, PaletteEntry, Target};
use crate::core::look_id::{LookId, WindowSettings, WindowSettingsStore};
use crate::core::tray_model::{tray_from_activity, tray_from_snapshot, TrayVm};
use crate::core::view_model::Snapshot;

/// How often the state is read while the window is open (and, cheaper,
/// only `(sending, receiving)` while it is closed).
pub const POLL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub enum ModelEvent {
    /// A shell or look command for whoever handles it.
    Intent(Command),
    /// Asks before running (an administrator prompt follows).
    Confirm(Command),
    /// A backend command failed; also recorded in the feed.
    Failed { command: Command, error: String },
}

pub struct AppModel {
    backend: Arc<dyn Backend>,
    snapshot: Snapshot,
    /// A first snapshot arrived (until then the window shows "loading").
    loaded: bool,
    activity: (bool, bool),
    feed: ActivityFeed,
    look: LookId,
    store: WindowSettingsStore,
    started: Instant,
    /// Backend commands still running.
    pending: usize,
    window_open: bool,
    poll: Option<Task<()>>,
    /// Keeps the app out of App Nap while it streams (either side); the
    /// poll runs with the window closed too, so it follows the activity.
    nap: NapGuard,
}

impl EventEmitter<ModelEvent> for AppModel {}

impl AppModel {
    pub fn new(backend: Arc<dyn Backend>, store: WindowSettingsStore) -> Self {
        let look = store.load().look();
        Self {
            backend,
            snapshot: Snapshot::empty(),
            loaded: false,
            activity: (false, false),
            feed: ActivityFeed::new(),
            look,
            store,
            started: Instant::now(),
            pending: 0,
            window_open: false,
            poll: None,
            nap: NapGuard::system(),
        }
    }

    /// Replaces the App Nap guard (tests count its calls).
    pub fn set_nap_guard(&mut self, guard: NapGuard) {
        self.nap = guard;
        self.nap.set(self.activity.0 || self.activity.1);
    }

    /// `(sending, receiving)` changed: the App Nap guard follows.
    fn set_activity(&mut self, activity: (bool, bool)) {
        self.activity = activity;
        self.nap.set(activity.0 || activity.1);
    }

    /// The backend, for a form that reads more often than the poll (the
    /// mic meter), off the main thread.
    pub fn backend(&self) -> Arc<dyn Backend> {
        self.backend.clone()
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn feed(&self) -> &ActivityFeed {
        &self.feed
    }

    pub fn look(&self) -> LookId {
        self.look
    }

    /// The window is open (the app polls the full state only then).
    pub fn window_open(&self) -> bool {
        self.window_open
    }

    pub fn busy(&self) -> bool {
        self.pending > 0
    }

    /// What the menu-bar icon shows.
    pub fn tray(&self) -> TrayVm {
        if self.window_open && self.loaded {
            tray_from_snapshot(&self.snapshot)
        } else {
            tray_from_activity(self.activity)
        }
    }

    /// The ⌘K entries for the current state and look.
    pub fn palette_entries(&self) -> Vec<PaletteEntry> {
        palette_entries(&self.snapshot, self.look)
    }

    fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// Runs `command` wherever it belongs (see the module comment).
    pub fn run(&mut self, command: Command, cx: &mut Context<Self>) {
        if command.needs_confirmation() {
            cx.emit(ModelEvent::Confirm(command));
            return;
        }
        self.run_confirmed(command, cx);
    }

    /// Runs `command` without asking (the confirmation was given).
    pub fn run_confirmed(&mut self, command: Command, cx: &mut Context<Self>) {
        match command.target() {
            Target::Backend => self.run_backend(command, cx),
            Target::Shell => match command {
                Command::SwitchLook(look) => self.set_look(look, cx),
                other => cx.emit(ModelEvent::Intent(other)),
            },
            Target::Look => match command {
                Command::MarkAllDone => {
                    self.feed.mark_all_done();
                    cx.notify();
                }
                other => cx.emit(ModelEvent::Intent(other)),
            },
        }
    }

    /// Flips an activity line's done mark (a look's E key or button).
    pub fn toggle_done(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.feed.toggle_done(id) {
            cx.notify();
        }
    }

    fn run_backend(&mut self, command: Command, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.pending += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ran = command.clone();
            let result = cx.background_executor().spawn(async move { backend.run(&ran) }).await;
            this.update(cx, |model, cx| {
                model.pending -= 1;
                match result {
                    Ok(snapshot) => model.apply(snapshot, cx),
                    Err(error) => {
                        let at = model.now();
                        model.feed.record_error(&command, &error, at);
                        cx.emit(ModelEvent::Failed { command, error });
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Takes a new snapshot: feeds the activity diff, then replaces it.
    pub fn apply(&mut self, next: Snapshot, cx: &mut Context<Self>) {
        let at = self.now();
        let previous = self.loaded.then_some(&self.snapshot);
        self.feed.observe(previous, &next, at);
        self.set_activity(next.activity());
        self.snapshot = next;
        self.loaded = true;
        cx.notify();
    }

    fn set_look(&mut self, look: LookId, cx: &mut Context<Self>) {
        if look != self.look {
            self.look = look;
            let settings = WindowSettings { look: Some(look.key().to_owned()) };
            if let Err(error) = self.store.save(&settings) {
                let at = self.now();
                self.feed.record_error(&Command::SwitchLook(look), &format!("The look was not saved: {error}"), at);
            }
        }
        cx.emit(ModelEvent::Intent(Command::SwitchLook(look)));
        cx.notify();
    }

    /// The window opened or closed: polls the full state only while open.
    pub fn set_window_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.window_open = open;
        if open {
            self.refresh(cx);
        }
        cx.notify();
    }

    /// Reads the state once (off the main thread).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let snapshot = cx.background_executor().spawn(async move { backend.snapshot() }).await;
            this.update(cx, |model, cx| model.apply(snapshot, cx)).ok();
        })
        .detach();
    }

    /// Polls every [`POLL`] until the model is dropped.
    pub fn start_polling(&mut self, cx: &mut Context<Self>) {
        self.poll = Some(cx.spawn(async move |this, cx| loop {
            let Ok((backend, full)) = this.update(cx, |model, _| (model.backend.clone(), model.window_open)) else {
                break;
            };
            let executor = cx.background_executor().clone();
            let applied = if full {
                let snapshot = executor.spawn(async move { backend.snapshot() }).await;
                this.update(cx, |model, cx| model.apply(snapshot, cx))
            } else {
                let activity = executor.spawn(async move { backend.activity() }).await;
                this.update(cx, |model, cx| {
                    if model.activity != activity {
                        model.set_activity(activity);
                        cx.notify();
                    }
                })
            };
            if applied.is_err() {
                break;
            }
            executor.timer(POLL).await;
        }));
    }

    /// Stops both sides off the main thread, then `done` runs on it.
    pub fn shutdown(&mut self, cx: &mut Context<Self>, done: impl FnOnce(&mut gpui::App) + 'static) {
        let backend = self.backend.clone();
        self.poll = None;
        cx.spawn(async move |_, cx| {
            cx.background_executor().spawn(async move { backend.shutdown() }).await;
            cx.update(done);
        })
        .detach();
    }
}

/// The app model as a global, for the app-level handlers (tray, quit).
pub struct GlobalModel(pub gpui::Entity<AppModel>);

impl gpui::Global for GlobalModel {}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, Entity, TestAppContext};

    fn demo_model_with(cx: &mut TestAppContext, store: WindowSettingsStore) -> Entity<AppModel> {
        let backend = Arc::new(crate::core::demo::backend(Some("1.0"), false));
        cx.new(|_| AppModel::new(backend, store))
    }

    fn demo_model(cx: &mut TestAppContext) -> Entity<AppModel> {
        demo_model_with(cx, WindowSettingsStore::memory())
    }

    fn events(cx: &mut TestAppContext, model: &Entity<AppModel>) -> std::rc::Rc<std::cell::RefCell<Vec<ModelEvent>>> {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|cx| {
            cx.subscribe(model, move |_, event: &ModelEvent, _| sink.borrow_mut().push(event.clone())).detach();
        });
        seen
    }

    #[gpui::test]
    fn backend_commands_update_the_snapshot_and_feed(cx: &mut TestAppContext) {
        let model = demo_model(cx);
        model.update(cx, |m, cx| m.refresh(cx));
        cx.run_until_parked();
        assert!(model.read_with(cx, |m, _| m.loaded()));
        model.update(cx, |m, cx| m.run(Command::StartSending, cx));
        cx.run_until_parked();
        model.read_with(cx, |m, _| {
            assert!(m.snapshot().ui.sender.running);
            assert!(!m.busy());
            assert_eq!(m.feed().events()[0].title, "Sending started");
            assert!(m.tray().stop_enabled);
        });
    }

    #[gpui::test]
    fn the_app_stays_out_of_app_nap_only_while_streaming(cx: &mut TestAppContext) {
        struct Counting(std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>);
        impl suite_desktop_core::app_nap::ActivityHold for Counting {
            fn begin(&mut self) {
                self.0.borrow_mut().push("begin");
            }
            fn end(&mut self) {
                self.0.borrow_mut().push("end");
            }
        }
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let model = demo_model(cx);
        let guard = NapGuard::new(Box::new(Counting(calls.clone())));
        model.update(cx, |m, _| m.set_nap_guard(guard));
        model.update(cx, |m, cx| m.refresh(cx));
        cx.run_until_parked();
        assert!(calls.borrow().is_empty(), "idle: nothing held");
        model.update(cx, |m, cx| m.run(Command::StartSending, cx));
        cx.run_until_parked();
        model.update(cx, |m, cx| m.refresh(cx));
        cx.run_until_parked();
        assert_eq!(*calls.borrow(), ["begin"], "held once while sending");
        model.update(cx, |m, cx| m.run(Command::StartListening("Test Mac (1)".into()), cx));
        cx.run_until_parked();
        model.update(cx, |m, cx| m.run(Command::StopSending, cx));
        cx.run_until_parked();
        assert_eq!(*calls.borrow(), ["begin"], "still held while listening");
        model.update(cx, |m, cx| m.run(Command::StopAll, cx));
        cx.run_until_parked();
        assert_eq!(*calls.borrow(), ["begin", "end"]);
    }

    #[gpui::test]
    fn failures_are_events_and_feed_lines(cx: &mut TestAppContext) {
        let model = demo_model(cx);
        let seen = events(cx, &model);
        model.update(cx, |m, cx| m.run(Command::ToggleMute, cx));
        cx.run_until_parked();
        assert!(matches!(seen.borrow()[0], ModelEvent::Failed { command: Command::ToggleMute, .. }));
        assert_eq!(model.read_with(cx, |m, _| m.feed().needs_look()), 1);
    }

    #[gpui::test]
    fn driver_actions_ask_first(cx: &mut TestAppContext) {
        let model = demo_model(cx);
        let seen = events(cx, &model);
        model.update(cx, |m, cx| m.run(Command::InstallDriver, cx));
        cx.run_until_parked();
        assert_eq!(seen.borrow().as_slice(), [ModelEvent::Confirm(Command::InstallDriver)]);
        model.update(cx, |m, cx| m.run_confirmed(Command::InstallDriver, cx));
        cx.run_until_parked();
        assert_eq!(model.read_with(cx, |m, _| m.snapshot().driver.state), suite_desktop_core::driver::DriverState::Current);
    }

    #[gpui::test]
    fn look_switch_is_saved_and_announced(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("suite-desktop-gpui-model-{}", std::process::id()));
        let file = dir.join("desktop-gpui.json");
        let model = demo_model_with(cx, WindowSettingsStore::file(&file));
        let seen = events(cx, &model);
        model.update(cx, |m, cx| m.run(Command::SwitchLook(LookId::PlainList), cx));
        assert_eq!(model.read_with(cx, |m, _| m.look()), LookId::PlainList);
        // A new start comes back in the saved look.
        let again = demo_model_with(cx, WindowSettingsStore::file(&file));
        assert_eq!(again.read_with(cx, |m, _| m.look()), LookId::PlainList);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(seen.borrow().as_slice(), [ModelEvent::Intent(Command::SwitchLook(LookId::PlainList))]);
        model.update(cx, |m, cx| m.run(Command::ListNext, cx));
        assert_eq!(seen.borrow().last(), Some(&ModelEvent::Intent(Command::ListNext)));
    }
}
