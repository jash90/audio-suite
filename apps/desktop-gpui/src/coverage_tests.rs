//! Coverage across looks: every registered look, in a real headless window,
//! renders every available area's view model and reaches every registered
//! command. It fails when a command kind, an area or a look is added
//! without the other two following:
//!
//! - an area turned on in `Area::available` needs a probe in
//!   [`area_probe`] (the text its view model must put on screen), and every
//!   look must show that text after navigating there;
//! - every command kind (but the list keys, the tray's window command and
//!   ⌘↩'s toggle) must be a palette entry in every look, in one of the
//!   states below.
//!
//! The window runs on a backend that returns fixed snapshots, so states the
//! demo engine cannot make (a phone pausing automatic mode, a permission
//! denied) are covered too.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use gpui::{px, size, AppContext as _, Bounds, Point, TestAppContext, WindowBounds, WindowOptions};
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

use crate::core::activity::ActivityFeed;
use crate::core::backend::Backend;
use crate::core::command::{Area, Command, CommandKind};
use crate::core::listen::listen_vm;
use crate::core::look_id::{LookId, WindowSettingsStore};
use crate::core::network::network_vm;
use crate::core::view_model::{send_vm, Snapshot};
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
        Area::Apps | Area::Devices | Area::Settings => None,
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

fn states() -> Vec<Snapshot> {
    use crate::core::view_model::tests::{automatic_snapshot, rich_snapshot};
    let mut stopped = rich_snapshot();
    stopped.ui.sender.running = false;
    vec![
        stopped,
        automatic_snapshot(false, false),
        automatic_snapshot(true, true),
        crate::core::listen::tests::playing_snapshot(),
        crate::core::network::tests::manual_snapshot(),
        crate::core::permission::tests::permission_snapshot(),
        rich_snapshot(),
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
        for state in states() {
            *backend.0.lock().unwrap() = state;
            model.update(cx, |m, cx| m.refresh(cx));
            cx.run_until_parked();
            reached.extend(
                model
                    .read_with(cx, |m, _| m.palette_entries())
                    .into_iter()
                    .map(|e| e.command.kind()),
            );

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
            }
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
