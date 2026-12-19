//! Coverage across looks: every registered look, in a real headless window,
//! renders every available area's view model and shared forms, and reaches
//! every registered command. It fails when a command kind, an area, a form
//! or a look is added without the others following, so a look can never
//! quietly drop a feature:
//!
//! - an area turned on in `Area::available` needs a probe in
//!   [`area_probe`] (the text its view model must put on screen), and every
//!   look must show that text after navigating there;
//! - every form in `ui::forms::FORMS` must be rendered in every look when
//!   its area is shown (in the state that fills every form);
//! - every command kind (but the list keys, the tray's window command and
//!   ⌘↩'s toggle), and every App, Handoff and Preference action, must be a
//!   palette entry in every look, in one of the states below.
//!
//! The window runs on a backend that returns fixed snapshots, so states the
//! demo engine cannot make (a phone pausing automatic mode, a permission
//! denied) are covered too.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use gpui::{px, size, AppContext as _, Bounds, Point, TestAppContext, WindowBounds, WindowOptions};
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

use crate::core::activity::ActivityFeed;
use crate::core::apps_area::{apps_vm, AppActionKind};
use crate::core::backend::Backend;
use crate::core::command::{Area, Command, CommandKind};
use crate::core::devices_area::{devices_vm, HandoffActionKind};
use crate::core::listen::listen_vm;
use crate::core::look_id::{LookId, WindowSettingsStore};
use crate::core::network::network_vm;
use crate::core::settings_area::PreferenceActionKind;
use crate::core::view_model::{send_vm, Snapshot};
use crate::ui::forms::{forms_in, FORMS};
use crate::ui::model::AppModel;
use crate::ui::shell::Shell;

/// The text an area's view model must show in every look (`None`: the area
/// has no view model yet, so it must not be available).
fn area_probe(area: Area, snapshot: &Snapshot, feed: &ActivityFeed) -> Option<String> {
    match area {
        // An empty feed has nothing to show yet.
        Area::Activity => Some(
            feed.events()
                .first()
                .map(|e| e.title.clone())
                .unwrap_or_default(),
        ),
        Area::Send => Some(send_vm(snapshot).headline),
        Area::Receive => Some(listen_vm(snapshot).headline),
        Area::Network => Some(network_vm(snapshot).tailscale_label),
        Area::Apps => Some(apps_vm(snapshot).apps.first().map(|a| a.name.clone()).unwrap_or_default()),
        Area::Devices => Some(devices_vm(snapshot).headline),
        Area::Settings => Some("Launch at login".into()),
    }
}

/// Areas with no shared form: the activity feed is each look's own list.
/// (Send has one, Now Playing; its stream controls are still P3's own.)
const WITHOUT_FORM: [Area; 1] = [Area::Activity];

#[test]
fn every_shown_area_has_a_shared_form_and_every_form_is_shown() {
    for area in Area::ALL.into_iter().filter(|a| a.available()) {
        let has_form = forms_in(area).next().is_some()
            || matches!(area, Area::Receive | Area::Network); // ListenForm, NetworkForm (entities)
        assert!(has_form || WITHOUT_FORM.contains(&area), "{area:?} is shown but has no shared form");
        assert!(!(has_form && WITHOUT_FORM.contains(&area)), "{area:?} has a form now: take it off WITHOUT_FORM");
    }
    for (_, area) in FORMS {
        assert!(area.available(), "a form for {area:?}, which no look shows yet");
    }
}

/// Returns whatever snapshot the test sets; commands change nothing.
struct FixedBackend(Mutex<Snapshot>);

impl Backend for FixedBackend {
    fn snapshot(&self) -> Snapshot {
        self.0.lock().unwrap().clone()
    }
    fn activity(&self) -> (bool, bool) {
        self.snapshot().activity()
    }
    fn run(&self, _: &Command) -> Result<Snapshot, String> {
        Ok(self.snapshot())
    }
    fn shutdown(&self) {}
}

/// The state that fills every form (a track playing, handoff on, an app
/// list, Bluetooth idle here); the forms are checked in it.
fn every_form_state() -> Snapshot {
    crate::core::settings_area::tests::with_update(crate::core::view_model::tests::with_sound(crate::core::view_model::tests::rich_snapshot()))
}

fn states() -> Vec<Snapshot> {
    use crate::core::view_model::tests::{automatic_snapshot, rich_snapshot};
    let mut stopped = rich_snapshot();
    stopped.ui.sender.running = false;
    // A code shown here for the other Mac: Cancel instead of Pair.
    let mut pairing = rich_snapshot();
    pairing.peers.pairing_code = Some("123456".into());
    pairing.peers.pairing_seconds = 60;
    // Handoff off: Turn on.
    // "Launch at login" waits for the user's approval.
    let mut login_pending = rich_snapshot();
    login_pending.ui.settings.launch_at_login = true;
    login_pending.ui.login_needs_approval = true;
    let mut handoff_off = rich_snapshot();
    handoff_off.peers.enabled = false;
    handoff_off.peers.ready = false;
    vec![
        pairing,
        handoff_off,
        stopped,
        automatic_snapshot(false, false),
        automatic_snapshot(true, true),
        crate::core::listen::tests::playing_snapshot(),
        crate::core::network::tests::manual_snapshot(),
        crate::core::permission::tests::permission_snapshot(),
        login_pending,
        every_form_state(),
    ]
}

#[gpui::test]
fn every_look_renders_every_area_and_reaches_every_command(cx: &mut TestAppContext) {
    cx.update(crate::ui::app::init);
    for look in LookId::ALL {
        let backend = Arc::new(FixedBackend(Mutex::new(Snapshot::empty())));
        let model = cx.new(|_| AppModel::new(backend.clone(), WindowSettingsStore::memory()));
        model.update(cx, |m, cx| m.run(Command::SwitchLook(look), cx));
        let shell_model = model.clone();
        let (window, _) = cx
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

        let mut reached = HashSet::new();
        let mut commands = Vec::new();
        for state in states() {
            let fills_forms = state == every_form_state();
            *backend.0.lock().unwrap() = state;
            model.update(cx, |m, cx| m.refresh(cx));
            cx.run_until_parked();
            let entries = model.read_with(cx, |m, _| m.palette_entries());
            reached.extend(entries.iter().map(|e| e.command.kind()));
            commands.extend(entries.into_iter().map(|e| e.command));

            for area in Area::ALL {
                let probe = model.read_with(cx, |m, _| area_probe(area, m.snapshot(), m.feed()));
                let Some(text) = probe else {
                    assert!(
                        !area.available(),
                        "{area:?} is available but has no probe in coverage_tests::area_probe"
                    );
                    continue;
                };
                if !area.available() {
                    continue;
                }
                model.update(cx, |m, cx| m.run(Command::Navigate(area), cx));
                cx.run_until_parked();
                let shown = cx
                    .update_window(window, |_, window, cx| {
                        window.render_frame(cx);
                        window
                            .elements()
                            .iter()
                            .any(|e| e.label().is_some_and(|l| l.contains(text.as_str())))
                    })
                    .unwrap();
                assert!(shown, "{look:?} does not show {area:?}'s \"{text}\"");
                if fills_forms {
                    for id in forms_in(area) {
                        let rendered = crate::window_tests::exists(cx, window, id);
                        assert!(rendered, "{id} ({area:?}) is not rendered in {look:?}");
                    }
                }
            }
        }

        let has = |pred: &dyn Fn(&Command) -> bool| commands.iter().any(pred);
        for kind in AppActionKind::ALL {
            assert!(has(&|c| matches!(c, Command::App(a) if a.kind() == kind)), "{kind:?} is not in the palette in {look:?}");
        }
        for kind in HandoffActionKind::ALL {
            assert!(has(&|c| matches!(c, Command::Handoff(a) if a.kind() == kind)), "{kind:?} is not in the palette in {look:?}");
        }
        for kind in PreferenceActionKind::ALL {
            assert!(has(&|c| matches!(c, Command::Preference(a) if a.kind() == kind)), "{kind:?} is not in the palette in {look:?}");
        }

        for kind in CommandKind::ALL {
            let elsewhere = kind.key_only()
                || matches!(kind, CommandKind::ShowWindow | CommandKind::ToggleSending);
            if !elsewhere {
                assert!(
                    reached.contains(&kind),
                    "{kind:?} is not reachable in {look:?}"
                );
            }
        }
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
    }
}
