//! The app model: one entity for the whole app (it outlives the window).
//! It owns the backend, the last snapshot, the activity feed and the look
//! choice, and it is the single place a command is run:
//!
//! - backend commands go to a background thread (the core may block);
//! - commands that need a confirmation are handed to the window first;
//! - shell and look commands become [`ModelEvent::Intent`]s, which the
//!   window shell, the current look and the app react to.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, EventEmitter, Task};
use suite_desktop_core::app_nap::NapGuard;
use suite_desktop_core::updater::UpdateState;

use crate::core::activity::ActivityFeed;
use crate::core::apps_area::AppAction;
use crate::core::backend::Backend;
use crate::core::command::{palette_entries, Command, PaletteEntry, Target};
use crate::core::look_id::{LookId, WindowSettingsStore};
use crate::core::window_place::Rect;
use crate::core::telemetry::History;
use crate::core::tray_model::{tray_from_activity, tray_from_snapshot, TrayVm};
use crate::core::view_model::Snapshot;

/// How often the state is read while the window is open (and, cheaper,
/// only `(sending, receiving)` while it is closed).
pub const POLL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub enum ModelEvent {
    /// A shell or look command for whoever handles it.
    Intent(Command),
    /// Asks before running (an administrator prompt follows, or a Mac is
    /// unpaired).
    Confirm(Command),
    /// Asks for a line of text, then runs `command.with_text(text)`.
    Ask(Command),
    /// A backend command failed; also recorded in the feed.
    Failed { command: Command, error: String },
}

pub struct AppModel {
    backend: Arc<dyn Backend>,
    snapshot: Snapshot,
    // Preserve the last slider position until the audio worker acknowledges it.
    volume_writes: VecDeque<Command>,
    volume_preview: Option<Snapshot>,
    volume_revision: u64,
    /// A first snapshot arrived (until then the window shows "loading").
    loaded: bool,
    activity: (bool, bool),
    feed: ActivityFeed,
    look: LookId,
    store: WindowSettingsStore,
    started: Instant,
    /// Backend commands still running.
    pending: usize,
    /// Of those, the ones the title bar's send toggle runs (see
    /// [`AppModel::toggle_busy`]).
    toggle_pending: usize,
    handoff_pending: usize,
    window_open: bool,
    /// The menu-bar panel is open: it shows the full state too.
    panel_open: bool,
    poll: Option<Task<()>>,
    /// Keeps the app out of App Nap while it streams (either side); the
    /// poll runs with the window closed too, so it follows the activity.
    nap: NapGuard,
    /// The Now Playing artwork shown: its key and picture.
    artwork: Option<(String, Arc<gpui::Image>)>,
    /// The artwork key being fetched.
    artwork_fetch: Option<String>,
    /// The menu's Bluetooth idle line (`None`: no listener on this Mac).
    bt_idle_line: Option<String>,
    app_activity: Option<String>,
    /// Window places per look, written to the file when the window closes.
    windows: BTreeMap<String, Rect>,
    windows_dirty: bool,
    /// The stream numbers of the last seconds, for timelines.
    history: History,
}

impl EventEmitter<ModelEvent> for AppModel {}

impl AppModel {
    pub fn new(backend: Arc<dyn Backend>, store: WindowSettingsStore) -> Self {
        let saved = store.load();
        let look = saved.look();
        // Asked once here: the tray adds its Bluetooth line only where the
        // listener exists.
        let bt_idle_line = backend.bt_idle_line();
        Self {
            backend,
            snapshot: Snapshot::empty(),
            volume_writes: VecDeque::new(),
            volume_preview: None,
            volume_revision: 0,
            loaded: false,
            activity: (false, false),
            feed: ActivityFeed::new(),
            look,
            store,
            started: Instant::now(),
            pending: 0,
            toggle_pending: 0,
            handoff_pending: 0,
            window_open: false,
            panel_open: false,
            poll: None,
            nap: NapGuard::system(),
            artwork: None,
            artwork_fetch: None,
            bt_idle_line,
            app_activity: None,
            windows: saved.windows,
            windows_dirty: false,
            history: History::default(),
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

    /// The backend, for a meter or form that reads more often than the poll
    /// (the output level meter, the mic meter), off the main thread.
    pub fn backend(&self) -> Arc<dyn Backend> {
        self.backend.clone()
    }

    pub fn snapshot(&self) -> &Snapshot {
        self.volume_preview.as_ref().unwrap_or(&self.snapshot)
    }

    // Only the presentation gets speculative values. Activity and telemetry
    // continue to use confirmed backend snapshots, including after a failure.
    fn update_volume_preview(&mut self) {
        self.volume_preview = None;
        if self.volume_writes.is_empty() {
            return;
        }
        let mut next = self.snapshot.clone();
        for command in &self.volume_writes {
            match command {
                Command::SetSystemVolume(value) => {
                    if let Some(sound) = &mut next.ui.system_sound {
                        if sound.output_volume.is_some() {
                            sound.output_volume = Some(*value);
                        }
                    }
                }
                Command::SetSendVolume(value) => next.ui.sender.volume = *value,
                Command::SetListenVolume(value) => next.ui.receiver.volume = *value,
                Command::App(AppAction::SetVolume { key, volume, .. }) => {
                    if let Some(app) = next.apps.apps.iter_mut().find(|a| a.key == *key) {
                        app.volume = *volume;
                    }
                }
                _ => unreachable!("only volume commands are queued"),
            }
        }
        self.volume_preview = Some(next);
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

    /// Only handoff commands lock the Bluetooth buttons. A volume write
    /// must not dim them while the audio worker is applying it.
    pub fn handoff_busy(&self) -> bool {
        self.handoff_pending > 0
    }

    pub fn busy(&self) -> bool {
        self.pending > 0
    }

    /// A command of the title bar's send toggle is running (its spinner).
    /// Other backend commands (an app's volume, a setting) do not count:
    /// the spinner widens the button and shifts the whole header, which
    /// must not happen for a change elsewhere.
    pub fn toggle_busy(&self) -> bool {
        self.toggle_pending > 0
    }

    /// The last seconds of stream numbers (one point per snapshot).
    pub fn history(&self) -> &History {
        &self.history
    }

    /// What the menu-bar icon shows.
    pub fn tray(&self) -> TrayVm {
        let mut vm = if (self.window_open || self.panel_open) && self.loaded {
            tray_from_snapshot(&self.snapshot)
        } else {
            let mut tray = tray_from_activity(self.activity);
            if let Some(activity) = self.app_activity.as_ref().filter(|_| self.activity == (false, false)) {
                tray.status_line = format!("{activity} · Stream off");
                tray.tooltip = format!("Audio Suite · {}", tray.status_line);
            }
            tray
        };
        vm.bt_idle_line = self.bt_idle_line.clone();
        vm
    }

    /// The Now Playing picture, while it belongs to what plays now.
    pub fn artwork(&self) -> Option<Arc<gpui::Image>> {
        let key = self.snapshot.ui.media.now_playing.as_ref()?.artwork_key.as_deref()?;
        self.artwork.as_ref().filter(|(k, _)| k == key).map(|(_, image)| image.clone())
    }

    /// Where the window was last in `look`.
    pub fn window_place(&self, look: LookId) -> Option<Rect> {
        self.windows.get(look.key()).copied()
    }

    /// The window moved or was resized in `look` (kept in memory; written
    /// by [`AppModel::save_window_places`]).
    pub fn note_window_place(&mut self, look: LookId, rect: Rect) {
        if self.windows.get(look.key()) != Some(&rect) {
            self.windows.insert(look.key().to_owned(), rect);
            self.windows_dirty = true;
        }
    }

    /// Writes the window places (window closed, look switched, quit).
    pub fn save_window_places(&mut self) {
        if !self.windows_dirty {
            return;
        }
        self.windows_dirty = false;
        let windows = self.windows.clone();
        if let Err(error) = self.store.update(|s| s.windows = windows) {
            let at = self.now();
            self.feed.record_error(&Command::HideWindow, &format!("The window place was not saved: {error}"), at);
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
        if command.needs_text() {
            cx.emit(ModelEvent::Ask(command));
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
                Command::ClearDone => {
                    self.feed.clear_done();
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
        let volume = matches!(&command, Command::SetSystemVolume(_) | Command::SetSendVolume(_)
            | Command::SetListenVolume(_) | Command::App(AppAction::SetVolume { .. }));
        if volume {
            // Serialize releases so an earlier write cannot finish last.
            self.volume_writes.push_back(command.clone());
            self.update_volume_preview();
            if self.volume_writes.len() > 1 {
                cx.notify();
                return;
            }
        }
        self.dispatch_backend(command, volume, cx);
    }

    fn dispatch_backend(&mut self, command: Command, volume: bool, cx: &mut Context<Self>) {
        let revision = self.volume_revision;
        log::debug!("command: {}", command.title());
        let backend = self.backend.clone();
        let toggles = usize::from(command.is_send_toggle());
        let handoff = usize::from(matches!(&command, Command::Handoff(_)));
        self.handoff_pending += handoff;
        self.pending += 1;
        self.toggle_pending += toggles;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ran = command.clone();
            let result = cx.background_executor().spawn(async move { backend.run(&ran) }).await;
            this.update(cx, |model, cx| {
                model.handoff_pending -= handoff;
                model.pending -= 1;
                model.toggle_pending -= toggles;
                if volume {
                    model.volume_writes.pop_front();
                    model.volume_revision += 1;
                }
                match result {
                    Ok(_) if !volume && revision != model.volume_revision => model.refresh(cx),
                    Ok(snapshot) => model.apply(snapshot, cx),
                    Err(error) => {
                        if volume {
                            model.update_volume_preview();
                        }
                        log::warn!("command \"{}\" failed: {error}", command.title());
                        let at = model.now();
                        model.feed.record_error(&command, &error, at);
                        cx.emit(ModelEvent::Failed { command, error });
                    }
                }
                if volume {
                    if let Some(next) = model.volume_writes.front().cloned() {
                        model.dispatch_backend(next, true, cx);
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
        // An update is staged: quit, and the swap script brings the new
        // version up (the same Quit as the menu's, so everything stops).
        let restart = matches!(next.update.state, UpdateState::Restarting(_))
            && !previous.is_some_and(|p| matches!(p.update.state, UpdateState::Restarting(_)));
        if restart {
            cx.emit(ModelEvent::Intent(Command::Quit));
        }
        self.feed.observe(previous, &next, at);
        self.history.push(at, &next);
        self.set_activity(next.activity());
        if next.ui.bluetooth_idle.supported {
            self.bt_idle_line = Some(next.ui.bluetooth_idle.status.clone());
        }
        self.app_activity = next.apps.supported.then(|| crate::core::view_model::app_activity(&next.apps));
        self.snapshot = next;
        self.update_volume_preview();
        self.loaded = true;
        self.fetch_artwork(cx);
        cx.notify();
    }

    /// Fetches the Now Playing picture when its key changed (off the main
    /// thread; the bytes stay out of the polled snapshot).
    fn fetch_artwork(&mut self, cx: &mut Context<Self>) {
        let key = self.snapshot.ui.media.now_playing.as_ref().and_then(|n| n.artwork_key.clone());
        let Some(key) = key else {
            self.artwork = None;
            return;
        };
        let have = self.artwork.as_ref().is_some_and(|(k, _)| *k == key);
        if have || self.artwork_fetch.as_ref() == Some(&key) {
            return;
        }
        self.artwork_fetch = Some(key.clone());
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let asked = key.clone();
            let bytes = cx.background_executor().spawn(async move { backend.artwork(&asked) }).await;
            this.update(cx, |model, cx| {
                if model.artwork_fetch.as_ref() == Some(&key) {
                    model.artwork_fetch = None;
                }
                if let Some(bytes) = bytes {
                    model.artwork = Some((key, Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Jpeg, bytes))));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_look(&mut self, look: LookId, cx: &mut Context<Self>) {
        if look != self.look {
            self.look = look;
            if let Err(error) = self.store.update(|s| s.look = Some(look.key().to_owned())) {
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

    /// The menu-bar panel opened or closed: while it is open the full state
    /// is polled too, as for the window (the panel is often the only view).
    pub fn set_panel_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.panel_open = open;
        if open {
            self.refresh(cx);
        }
        cx.notify();
    }

    pub fn panel_open(&self) -> bool {
        self.panel_open
    }

    fn apply_read(&mut self, snapshot: Snapshot, revision: u64, cx: &mut Context<Self>) {
        // A poll started before a completed write may still contain the old level.
        if self.volume_revision == revision {
            self.apply(snapshot, cx);
        }
    }

    /// Reads the state once (off the main thread).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let revision = self.volume_revision;
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let snapshot = cx.background_executor().spawn(async move { backend.snapshot() }).await;
            this.update(cx, |model, cx| model.apply_read(snapshot, revision, cx)).ok();
        })
        .detach();
    }

    /// Polls every [`POLL`] until the model is dropped.
    pub fn start_polling(&mut self, cx: &mut Context<Self>) {
        self.poll = Some(cx.spawn(async move |this, cx| loop {
            let Ok((backend, full, revision)) = this.update(cx, |model, _| {
                (model.backend.clone(), model.window_open || model.panel_open, model.volume_revision)
            }) else {
                break;
            };
            let executor = cx.background_executor().clone();
            let applied = if full {
                let snapshot = executor.spawn(async move { backend.snapshot() }).await;
                this.update(cx, |model, cx| model.apply_read(snapshot, revision, cx))
            } else {
                let (activity, line, apps) = executor
                    .spawn(async move { (backend.activity(), backend.bt_idle_line(), backend.app_activity()) })
                    .await;
                this.update(cx, |model, cx| {
                    if model.activity != activity || model.bt_idle_line != line || model.app_activity != apps {
                        model.app_activity = apps;
                        model.set_activity(activity);
                        model.bt_idle_line = line;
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
    /// Stops the engine on this thread, for a quit that did not go through
    /// [`Self::shutdown`] (the Dock's Quit, a logout or restart). A stop
    /// after a stop does nothing.
    pub fn shutdown_now(&mut self) {
        self.save_window_places();
        self.poll = None;
        self.backend.shutdown();
    }

    pub fn shutdown(&mut self, cx: &mut Context<Self>, done: impl FnOnce(&mut gpui::App) + 'static) {
        self.save_window_places();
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

    /// Plays the fixture's track; hands out a picture for any key and
    /// counts how often it is asked.
    struct ArtworkBackend {
        asked: std::sync::Mutex<Vec<String>>,
    }

    impl Backend for ArtworkBackend {
        fn snapshot(&self) -> Snapshot {
            crate::core::view_model::tests::rich_snapshot()
        }
        fn activity(&self) -> (bool, bool) {
            (true, false)
        }
        fn run(&self, _: &Command) -> Result<Snapshot, String> {
            Err("not in this test".into())
        }
        fn shutdown(&self) {}
        fn artwork(&self, key: &str) -> Option<Vec<u8>> {
            self.asked.lock().unwrap().push(key.to_owned());
            Some(vec![0xff, 0xd8, 0xff, 0xd9])
        }
    }

    #[gpui::test]
    fn artwork_is_fetched_once_per_key_and_dropped_with_the_track(cx: &mut TestAppContext) {
        let backend = Arc::new(ArtworkBackend { asked: std::sync::Mutex::new(Vec::new()) });
        let model = cx.new(|_| AppModel::new(backend.clone(), WindowSettingsStore::memory()));
        let with_key = |key: Option<&str>| {
            let mut s = crate::core::view_model::tests::rich_snapshot();
            s.ui.media.now_playing.as_mut().unwrap().artwork_key = key.map(str::to_owned);
            s
        };
        for _ in 0..3 {
            model.update(cx, |m, cx| m.apply(with_key(Some("art-1")), cx));
            cx.run_until_parked();
        }
        assert_eq!(*backend.asked.lock().unwrap(), ["art-1"], "one fetch for a key that stays");
        assert!(model.read_with(cx, |m, _| m.artwork().is_some()));

        // A new track: the old picture is not shown while the new one loads.
        model.update(cx, |m, cx| m.apply(with_key(Some("art-2")), cx));
        assert!(model.read_with(cx, |m, _| m.artwork().is_none()));
        cx.run_until_parked();
        assert_eq!(*backend.asked.lock().unwrap(), ["art-1", "art-2"]);
        assert!(model.read_with(cx, |m, _| m.artwork().is_some()));

        model.update(cx, |m, cx| m.apply(with_key(None), cx));
        assert!(model.read_with(cx, |m, _| m.artwork().is_none()), "no key, no picture");
    }

    #[gpui::test]
    fn released_volumes_survive_old_reads_and_rapid_changes(cx: &mut TestAppContext) {
        let model = demo_model(cx);
        model.update(cx, |m, cx| m.refresh(cx));
        cx.run_until_parked();
        let stale = model.read_with(cx, |m, _| m.snapshot().clone());
        let level = |m: &AppModel| m.snapshot().ui.system_sound.as_ref().unwrap().output_volume;
        model.update(cx, |m, cx| {
            m.run(Command::SetSystemVolume(0.25), cx);
            assert_eq!(level(m), Some(0.25));
            m.run(Command::SetSystemVolume(0.75), cx);
            m.run(Command::SetSendVolume(0.44), cx);
            m.run(Command::SetListenVolume(0.33), cx);
            let app = &stale.apps.apps[0];
            m.run(Command::App(AppAction::SetVolume { key: app.key.clone(), name: app.name.clone(), volume: 0.21 }), cx);
            m.apply_read(stale.clone(), 0, cx);
            assert_eq!(level(m), Some(0.75));
            assert_eq!(m.snapshot().ui.sender.volume, 0.44);
            assert_eq!(m.snapshot().ui.receiver.volume, 0.33);
            assert_eq!(m.snapshot().apps.apps[0].volume, 0.21);
        });
        cx.run_until_parked();
        model.update(cx, |m, cx| {
            assert!(!m.busy() && m.volume_preview.is_none());
            m.apply_read(stale.clone(), 0, cx);
            assert_eq!(level(m), Some(0.75));
            // A subsequent change from the Mac's volume keys must still win.
            m.apply_read(stale.clone(), m.volume_revision, cx);
            assert_eq!(level(m), stale.ui.system_sound.unwrap().output_volume);
        });
    }

    #[gpui::test]
    fn failed_volume_write_restores_confirmed_level(cx: &mut TestAppContext) {
        let backend = Arc::new(ArtworkBackend { asked: std::sync::Mutex::new(Vec::new()) });
        let model = cx.new(|_| AppModel::new(backend, WindowSettingsStore::memory()));
        model.update(cx, |m, cx| {
            m.run(Command::SetSendVolume(0.23), cx);
            assert_eq!(m.snapshot().ui.sender.volume, 0.23);
        });
        cx.run_until_parked();
        model.read_with(cx, |m, _| {
            assert_eq!(m.snapshot().ui.sender.volume, Snapshot::empty().ui.sender.volume);
            assert!(!m.busy());
        });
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
    fn a_stream_running_when_the_model_is_built_shows_in_the_feed(cx: &mut TestAppContext) {
        // The engine already sends (automatic streaming at launch) when the
        // first snapshot arrives: no earlier snapshot to diff against.
        let model = demo_model(cx);
        let mut running = crate::core::view_model::tests::automatic_snapshot(true, false);
        running.driver.state = suite_desktop_core::driver::DriverState::Current;
        model.update(cx, |m, cx| m.apply(running, cx));
        model.read_with(cx, |m, _| {
            assert!(m.snapshot().sending());
            assert_eq!(m.feed().events().iter().filter(|e| e.key == Some("sender")).count(), 1);
            assert_eq!(m.feed().open_count(crate::core::status::Status::Progress), 1);
            assert_ne!(m.feed().summary(), "0 lines · 0 need a look");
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
    fn bluetooth_controls_stay_enabled_during_volume_writes(cx: &mut TestAppContext) {
        use crate::core::devices_area::HandoffAction;
        let model = demo_model(cx);
        model.update(cx, |m, cx| {
            m.run(Command::SetSystemVolume(0.35), cx);
            m.run(Command::SetSendVolume(0.65), cx);
            assert!(m.busy());
            assert!(!m.handoff_busy());
            m.run(Command::Handoff(HandoffAction::SetEnabled(true)), cx);
            assert!(m.handoff_busy());
        });
        cx.run_until_parked();
        assert!(!model.read_with(cx, |m, _| m.handoff_busy()));
    }

    #[gpui::test]
    fn only_the_send_toggles_own_commands_make_it_busy(cx: &mut TestAppContext) {
        // The toggle's spinner widens the title-bar button, which shifts the
        // Filter field beside it: a per-app volume change must not show it.
        let model = demo_model(cx);
        model.update(cx, |m, cx| m.refresh(cx));
        cx.run_until_parked();
        let volume = Command::App(crate::core::apps_area::AppAction::SetVolume {
            key: "com.example.player".into(),
            name: "Test Player".into(),
            volume: 0.4,
        });
        model.update(cx, |m, cx| m.run(volume, cx));
        model.read_with(cx, |m, _| {
            assert!(m.busy(), "the volume command is running");
            assert!(!m.toggle_busy(), "but it is not the toggle's");
        });
        cx.run_until_parked();
        for command in [Command::ToggleSending, Command::UseIphoneOutput, Command::SwitchBackOutput] {
            model.update(cx, |m, cx| m.run(command.clone(), cx));
            assert!(model.read_with(cx, |m, _| m.toggle_busy()), "{command:?} shows the spinner");
            cx.run_until_parked();
            assert!(model.read_with(cx, |m, _| !m.toggle_busy() && !m.busy()), "{command:?} finished");
        }
    }

    #[gpui::test]
    fn snapshots_feed_the_history(cx: &mut TestAppContext) {
        let model = demo_model(cx);
        model.update(cx, |m, cx| m.refresh(cx));
        cx.run_until_parked();
        let point = model.read_with(cx, |m, _| *m.history().latest().expect("a point per snapshot"));
        assert!(!point.sending, "nothing sent yet");
        assert!(!model.read_with(cx, |m, _| m.window_open()));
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
        model.update(cx, |m, cx| m.run(Command::SwitchLook(LookId::Rack), cx));
        assert_eq!(model.read_with(cx, |m, _| m.look()), LookId::Rack);
        // A new start comes back in the saved look.
        let again = demo_model_with(cx, WindowSettingsStore::file(&file));
        assert_eq!(again.read_with(cx, |m, _| m.look()), LookId::Rack);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(seen.borrow().as_slice(), [ModelEvent::Intent(Command::SwitchLook(LookId::Rack))]);
        model.update(cx, |m, cx| m.run(Command::ListNext, cx));
        assert_eq!(seen.borrow().last(), Some(&ModelEvent::Intent(Command::ListNext)));
    }
}
