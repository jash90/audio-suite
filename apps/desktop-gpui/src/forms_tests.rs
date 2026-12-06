//! Headless window tests of the shared forms (Listen, Network, the mic
//! meter, the permission banner) in every look: keys, clicks and the
//! accessibility tree, on the demo backend or a wrapper that adds the
//! state the demo cannot make (mic audio arriving, a permission denied).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    px, size, AppContext as _, Bounds, Point, Role, TestAppContext, WindowBounds, WindowOptions,
};
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

use crate::core::backend::Backend;
use crate::core::command::{Area, Command, CommandKind};
use crate::core::demo::{self, DemoBackend};
use crate::core::look_id::{LookId, WindowSettingsStore};
use crate::core::view_model::Snapshot;
use crate::ui::model::AppModel;
use crate::ui::shell::Shell;
use crate::window_tests::{exists, label, open, run, Opened};

fn press(cx: &mut TestAppContext, o: &Opened, keys: &str) {
    cx.update_window(o.window, |_, window, cx| window.press(keys, cx))
        .unwrap();
    cx.run_until_parked();
}

fn click(cx: &mut TestAppContext, o: &Opened, id: &str) {
    cx.update_window(o.window, |_, window, cx| {
        window.render_frame(cx);
        window.click(id.to_owned(), cx);
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn listen_plays_a_mac_from_the_keys_and_both_looks_show_it(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    // An Activity line with a secondary action ("Stop sending") selected,
    // then Listen: ⌥↩ there must not run the line that is off screen.
    run(cx, &o.model, Command::StartSending);
    let at = o.model.read_with(cx, |m, _| {
        let feed = m.feed();
        let id = feed
            .events()
            .iter()
            .find(|e| e.secondary.is_some())
            .unwrap()
            .id;
        feed.order().iter().position(|o| *o == id).unwrap()
    });
    for _ in 0..=at {
        press(cx, &o, "j");
    }
    press(cx, &o, "cmd-3");
    press(cx, &o, "alt-enter");
    assert!(
        o.model.read_with(cx, |m, _| m.snapshot().ui.sender.running),
        "⌥↩ in Listen does nothing"
    );
    run(cx, &o.model, Command::StopSending);
    assert_eq!(
        label(cx, o.window, "listen-headline").as_deref(),
        Some("Off: Not playing")
    );
    assert_eq!(
        label(cx, o.window, "listen-mac-0").as_deref(),
        Some("Test Mac (1)")
    );

    // J selects the first Mac, ↩ plays it here.
    press(cx, &o, "j");
    press(cx, &o, "enter");
    let receiver = o
        .model
        .read_with(cx, |m, _| m.snapshot().ui.receiver.clone());
    assert!(receiver.running);
    assert_eq!(receiver.mac.as_deref(), Some("Test Mac (1)"));
    assert_eq!(
        label(cx, o.window, "listen-headline").as_deref(),
        Some("OK: Playing Test Mac (1)")
    );
    assert_eq!(
        label(cx, o.window, "listen-mac-0").as_deref(),
        Some("Test Mac (1), playing here")
    );
    assert!(o.model.read_with(cx, |m, _| m
        .feed()
        .events()
        .iter()
        .any(|e| e.area == Area::Receive)));

    // The other Mac's "Play here instead".
    click(cx, &o, "listen-mac-1-action");
    assert_eq!(
        o.model
            .read_with(cx, |m, _| m.snapshot().ui.receiver.mac.clone())
            .as_deref(),
        Some("Test Mac (2)")
    );
    cx.update_window(o.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find_by_label("Listen volume").is_some());
        // The latency is set in Settings only.
        assert!(window.try_find_by_label("Listen latency").is_none());
    })
    .unwrap();

    run(cx, &o.model, Command::SwitchLook(LookId::PlainList));
    let row = label(cx, o.window, "row-listen").expect("the plain list shows the Listen row");
    assert!(row.contains("Playing Test Mac (2)"), "{row}");
    assert!(exists(cx, o.window, "listen-mac-0-action-0"));
    run(cx, &o.model, Command::StopListening);
    assert!(label(cx, o.window, "row-listen")
        .unwrap()
        .contains("Not playing"));
}

#[gpui::test]
fn network_lists_peers_and_streams_to_a_pick_or_a_typed_name(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    press(cx, &o, "cmd-6");
    assert!(exists(cx, o.window, "network-tailscale"));
    let peer = label(cx, o.window, "peer-0").unwrap();
    assert_eq!(
        peer,
        "test-phone (test-phone.tailnet-example.ts.net), 100.64.0.10 · online"
    );

    // J and ↩ stream to the first peer.
    press(cx, &o, "j");
    press(cx, &o, "enter");
    let internet = o
        .model
        .read_with(cx, |m, _| m.snapshot().ui.internet.clone());
    assert!(internet.use_manual_address);
    assert!(internet
        .manual_address
        .as_deref()
        .is_some_and(|a| a.starts_with("100.64.0.10:")));
    assert!(label(cx, o.window, "peer-0")
        .unwrap()
        .ends_with(", streaming here"));

    // A typed tailnet name, sent with ↩ in the field.
    click(cx, &o, "manual-address");
    cx.update_window(o.window, |_, window, cx| {
        window.press("cmd-a", cx);
        window.input("test-tablet", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("manual-address").value(),
            Some("test-tablet"),
            "list keys (E) do not eat typing"
        );
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let address = o
        .model
        .read_with(cx, |m, _| m.snapshot().ui.internet.manual_address.clone())
        .unwrap();
    assert!(address.starts_with("100.64.0.20:"), "{address}");

    // An unknown name is refused and the line is in Network.
    run(
        cx,
        &o.model,
        Command::UseManualAddress("elsewhere.example".into()),
    );
    let line = o.model.read_with(cx, |m, _| m.feed().events()[0].clone());
    assert_eq!(
        (line.area, line.detail.contains("no device on your tailnet")),
        (Area::Network, true),
        "{line:?}"
    );

    // Back to the receivers; the Internet quality buttons.
    click(cx, &o, "manual-receivers");
    assert!(!o
        .model
        .read_with(cx, |m, _| m.snapshot().ui.internet.use_manual_address));
    click(cx, &o, "internet-quality-0");
    assert_eq!(
        o.model
            .read_with(cx, |m, _| m.snapshot().ui.internet.internet_quality.clone()),
        "high"
    );
}

#[gpui::test]
fn the_palette_asks_for_an_address_in_every_look(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let o = open(cx, look);
        run(cx, &o.model, Command::EnterManualAddress);
        assert!(
            cx.update_window(o.window, |_, window, cx| window.has_active_dialog(cx))
                .unwrap(),
            "{look:?}"
        );
        cx.update_window(o.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find_by_label("Address").is_some());
            window.input("test-tablet:50000", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let address = o
            .model
            .read_with(cx, |m, _| m.snapshot().ui.internet.manual_address.clone());
        assert_eq!(address.as_deref(), Some("100.64.0.20:50000"), "{look:?}");
        assert!(!cx
            .update_window(o.window, |_, window, cx| window.has_active_dialog(cx))
            .unwrap());
    }
}

/// The demo backend plus what the demo cannot make: mic audio arriving
/// (and how often the meter reads it) and a denied permission.
pub(crate) struct ExtraBackend {
    inner: DemoBackend,
    pub mic_live: AtomicBool,
    pub level_reads: AtomicUsize,
    pub permission: Mutex<Option<suite_desktop_core::permissions::PermissionView>>,
    /// The login item waits for the user's approval.
    pub login_pending: AtomicBool,
    /// The commands the backend ran.
    pub ran: Mutex<Vec<Command>>,
}

impl ExtraBackend {
    pub(crate) fn new() -> Self {
        Self {
            inner: demo::backend(Some("1.0"), false),
            mic_live: AtomicBool::new(false),
            level_reads: AtomicUsize::new(0),
            permission: Mutex::new(None),
            login_pending: AtomicBool::new(false),
            ran: Mutex::new(Vec::new()),
        }
    }

    fn extra(&self, mut snapshot: Snapshot) -> Snapshot {
        if self.mic_live.load(Ordering::SeqCst) {
            snapshot.ui.mic.available = true;
            snapshot.ui.mic.meter = true;
            snapshot.ui.mic.tone = "live".into();
            snapshot.ui.mic.text = "Mic: Test Phone sending".into();
        }
        snapshot.ui.sender.permission = self.permission.lock().unwrap().clone();
        snapshot.ui.login_needs_approval = self.login_pending.load(Ordering::SeqCst);
        snapshot
    }
}

impl Backend for ExtraBackend {
    fn snapshot(&self) -> Snapshot {
        self.extra(self.inner.snapshot())
    }
    fn activity(&self) -> (bool, bool) {
        self.inner.activity()
    }
    fn run(&self, command: &Command) -> Result<Snapshot, String> {
        self.ran.lock().unwrap().push(command.clone());
        self.inner.run(command).map(|s| self.extra(s))
    }
    fn shutdown(&self) {
        self.inner.shutdown()
    }
    fn mic_level(&self) -> f32 {
        self.level_reads.fetch_add(1, Ordering::SeqCst);
        -24.0
    }
}

pub(crate) fn open_on(cx: &mut TestAppContext, look: LookId, backend: Arc<ExtraBackend>) -> Opened {
    cx.update(crate::ui::app::init);
    let model = cx.new(|_| AppModel::new(backend, WindowSettingsStore::memory()));
    model.update(cx, |m, cx| m.run(Command::SwitchLook(look), cx));
    let shell_model = model.clone();
    let (window, shell) = cx
        .update(|cx| {
            let bounds = Bounds {
                origin: Point::default(),
                size: size(px(1200.), px(800.)),
            };
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| Shell::new(shell_model, window, cx))
            })
        })
        .expect("test window");
    // As `ui::app::open_window` does after opening it.
    model.update(cx, |m, cx| m.set_window_open(true, cx));
    cx.run_until_parked();
    Opened {
        window,
        shell,
        model,
    }
}

fn refresh(cx: &mut TestAppContext, o: &Opened) {
    o.model.update(cx, |m, cx| m.refresh(cx));
    cx.run_until_parked();
}

#[gpui::test]
fn the_mic_meter_reads_only_while_mic_audio_arrives(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let backend = Arc::new(ExtraBackend::new());
        let o = open_on(cx, look, backend.clone());
        run(cx, &o.model, Command::StartSending);
        run(cx, &o.model, Command::Navigate(Area::Send));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(
            backend.level_reads.load(Ordering::SeqCst),
            0,
            "no mic audio: no reads in {look:?}"
        );
        assert!(!exists(cx, o.window, "mic-meter"));

        backend.mic_live.store(true, Ordering::SeqCst);
        refresh(cx, &o);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let reads = backend.level_reads.load(Ordering::SeqCst);
        assert!(
            (5..=12).contains(&reads),
            "about ten reads a second, got {reads} in {look:?}"
        );
        cx.update_window(o.window, |_, window, cx| {
            window.render_frame(cx);
            let meter = window.find("mic-meter");
            assert_eq!(meter.role(), Some(Role::Meter));
            assert_eq!(meter.label(), Some("Phone mic level"));
            assert_eq!(meter.value(), Some("−24 dB"));
        })
        .unwrap();

        backend.mic_live.store(false, Ordering::SeqCst);
        refresh(cx, &o);
        let stopped = backend.level_reads.load(Ordering::SeqCst);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(
            backend.level_reads.load(Ordering::SeqCst) <= stopped + 1,
            "the reads stop with the mic in {look:?}"
        );
        assert!(!exists(cx, o.window, "mic-meter"));

        // Closing the window stops the reads too (the closed app polls
        // only the activity, so the snapshot still says "meter").
        backend.mic_live.store(true, Ordering::SeqCst);
        refresh(cx, &o);
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert!(
            backend.level_reads.load(Ordering::SeqCst) > stopped + 1,
            "reading again in {look:?}"
        );
        // As the app's window-closed handler does.
        cx.update_window(o.window, |_, window, _| window.remove_window())
            .unwrap();
        o.model.update(cx, |m, cx| m.set_window_open(false, cx));
        cx.run_until_parked();
        let closed = backend.level_reads.load(Ordering::SeqCst);
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(
            backend.level_reads.load(Ordering::SeqCst) <= closed + 1,
            "the reads stop with the window in {look:?}"
        );
    }
}

#[gpui::test]
fn a_permission_in_the_way_shows_with_its_fix_in_every_look(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let backend = Arc::new(ExtraBackend::new());
        *backend.permission.lock().unwrap() =
            Some(suite_desktop_core::permissions::local_network_view());
        let o = open_on(cx, look, backend.clone());
        run(cx, &o.model, Command::Navigate(Area::Send));
        let entry = o
            .model
            .read_with(cx, |m, _| m.palette_entries())
            .into_iter()
            .find(|e| e.command.kind() == CommandKind::OpenSystemSettings)
            .expect("the palette offers the fix");
        assert_eq!(entry.label, "Fix: Local Network access is off");
        match look {
            LookId::CommandCentre => {
                assert_eq!(
                    label(cx, o.window, "permission").as_deref(),
                    Some("Problem: Local Network access is off")
                );
                click(cx, &o, "permission-open");
            }
            LookId::PlainList => {
                assert!(label(cx, o.window, "row-permission")
                    .unwrap()
                    .starts_with("Problem: Local Network access is off"));
                click(cx, &o, "permission-action-0");
            }
            LookId::Rack => {
                assert_eq!(
                    label(cx, o.window, "permission").as_deref(),
                    Some("Problem: Local Network access is off")
                );
                click(cx, &o, "permission-open");
            }
        }
        let opened = cx.opened_url().expect("System Settings opened");
        assert!(opened.starts_with("x-apple.systempreferences:"), "{opened}");
        assert!(o.model.read_with(cx, |m, _| m
            .feed()
            .events()
            .iter()
            .any(|e| e.title == "Local Network access is off")));

        *backend.permission.lock().unwrap() = None;
        refresh(cx, &o);
        assert!(o.model.read_with(cx, |m, _| m
            .feed()
            .events()
            .iter()
            .all(|e| e.title != "Local Network access is off")));
    }
}

#[gpui::test]
fn a_login_item_waiting_for_approval_shows_with_its_fix_in_every_look(cx: &mut TestAppContext) {
    use crate::core::settings_area::LOGIN_APPROVAL_TITLE;
    for look in LookId::ALL {
        let backend = Arc::new(ExtraBackend::new());
        backend.login_pending.store(true, Ordering::SeqCst);
        let o = open_on(cx, look, backend.clone());
        run(cx, &o.model, Command::Navigate(Area::Settings));
        let waiting = |cx: &mut TestAppContext| {
            o.model.read_with(cx, |m, _| m.feed().events().iter().any(|e| e.title == LOGIN_APPROVAL_TITLE))
        };
        assert!(waiting(cx), "the feed says so in {look:?}");
        let attention = format!("{}: {LOGIN_APPROVAL_TITLE}", crate::core::status::Status::Attention.label());
        // Both looks show the Settings form (the plain list as a form section).
        assert_eq!(label(cx, o.window, "login-approval"), Some(attention));
        click(cx, &o, "login-approval-open");
        let open = Command::Preference(crate::core::settings_area::PreferenceAction::OpenLoginItems);
        assert!(backend.ran.lock().unwrap().contains(&open), "the button opens Login Items in {look:?}");
        // The demo login item opens nothing, and nothing failed.
        assert!(o.model.read_with(cx, |m, _| m.feed().events().iter().all(|e| !e.title.ends_with("did not work"))));

        backend.login_pending.store(false, Ordering::SeqCst);
        refresh(cx, &o);
        assert!(!waiting(cx), "allowed: the line goes in {look:?}");
        assert!(!exists(cx, o.window, "login-approval"));
    }
}
