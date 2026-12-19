//! The rack in GPUI's test platform: its units render in both finishes,
//! every drawn control is labelled, and the controls run their commands.

use std::sync::Arc;

use gpui::{px, size, AnyWindowHandle, AppContext as _, Bounds, Entity, Point, Role, TestAppContext, WindowBounds, WindowOptions};
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

use crate::core::command::{Area, Command};
use crate::core::look_id::{LookId, WindowSettingsStore};
use crate::core::view_model::send_vm;
use crate::ui::model::AppModel;
use crate::ui::shell::Shell;

fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppModel>) {
    cx.update(crate::ui::app::init);
    let backend = Arc::new(crate::core::demo::backend(Some("1.0"), false));
    let model = cx.new(|_| AppModel::new(backend, WindowSettingsStore::memory()));
    model.update(cx, |m, cx| m.run(Command::SwitchLook(LookId::Rack), cx));
    let shell_model = model.clone();
    let (window, _) = cx
        .update(|cx| {
            let bounds = Bounds { origin: Point::default(), size: size(px(1200.), px(800.)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| Shell::new(shell_model, window, cx)))
        })
        .expect("test window");
    model.update(cx, |m, cx| m.refresh(cx));
    cx.run_until_parked();
    (window, model)
}

fn run(cx: &mut TestAppContext, model: &Entity<AppModel>, command: Command) {
    model.update(cx, |m, cx| m.run(command, cx));
    cx.run_until_parked();
}

fn on_window<R>(cx: &mut TestAppContext, window: AnyWindowHandle, f: impl FnOnce(&mut gpui::Window, &mut gpui::App) -> R) -> R {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window, cx)
    })
    .unwrap()
}

#[gpui::test]
fn every_unit_renders_and_every_control_is_labelled(cx: &mut TestAppContext) {
    let (window, model) = open(cx);
    for sending in [false, true] {
        if sending {
            run(cx, &model, Command::StartSending);
        }
        on_window(cx, window, |window, _| {
            for id in [
                "unit-master",
                "unit-send",
                "unit-settings",
                "unit-activity",
                "unit-listen",
                "unit-apps",
                "unit-devices",
                "unit-network",
            ] {
                assert!(window.try_find(id.to_owned()).is_some(), "{id} (sending {sending})");
            }
            for role in [Role::Slider, Role::Button, Role::Switch, Role::RadioButton, Role::ListBoxOption, Role::Meter] {
                for control in window.find_all_by_role(role) {
                    let label = control.label().unwrap_or_default();
                    assert!(!label.trim().is_empty(), "a {role:?} without a label: {:?}", control.path());
                }
            }
            assert!(!window.find_all_by_role(Role::Slider).is_empty(), "the volume knob");
            assert!(!window.find_all_by_role(Role::Meter).is_empty(), "the meters");
        });
    }
}

#[gpui::test]
fn the_power_key_and_the_knobs_run_their_commands(cx: &mut TestAppContext) {
    let (window, model) = open(cx);
    let label = model.read_with(cx, |m, _| send_vm(m.snapshot()).toggle_label);
    on_window(cx, window, |window, cx| {
        assert_eq!(window.find("power-key").label(), Some(label.as_str()));
        window.click("power-key", cx);
    });
    cx.run_until_parked();
    assert!(model.read_with(cx, |m, _| m.snapshot().ui.sender.running), "the power key started sending");

    // The volume knob: focus it and step it up from the keyboard.
    let before = model.read_with(cx, |m, _| send_vm(m.snapshot()).volume_percent);
    on_window(cx, window, |window, cx| {
        let knob = window.find("send-volume");
        assert_eq!(knob.value(), Some(format!("{before} %").as_str()));
        window.click("send-volume", cx);
        window.press("pageup", cx);
    });
    cx.run_until_parked();
    let after = model.read_with(cx, |m, _| send_vm(m.snapshot()).volume_percent);
    assert_eq!(after, (before + 10).min(100), "Page Up adds ten steps");

    // Mute is a toggle key.
    on_window(cx, window, |window, cx| {
        assert_eq!(window.find("key-mute").checked(), Some(false));
        window.click("key-mute", cx);
    });
    cx.run_until_parked();
    assert!(model.read_with(cx, |m, _| send_vm(m.snapshot()).muted));
}

#[gpui::test]
fn the_send_from_drum_picks_a_device(cx: &mut TestAppContext) {
    let (window, model) = open(cx);
    let devices = model.read_with(cx, |m, _| send_vm(m.snapshot()).devices);
    let target = devices.iter().position(|d| !d.selected).expect("a second device in the demo");
    on_window(cx, window, |window, cx| {
        let options = window.find_all_by_role(Role::ListBoxOption);
        assert_eq!(options.len(), devices.len());
        window.click(format!("send-from-{target}"), cx);
    });
    cx.run_until_parked();
    let now = model.read_with(cx, |m, _| send_vm(m.snapshot()).devices);
    assert!(now[target].selected, "{} picked", now[target].label);
}

#[gpui::test]
fn navigation_focuses_the_areas_unit(cx: &mut TestAppContext) {
    let (window, model) = open(cx);
    for (area, id) in [(Area::Settings, "unit-settings"), (Area::Activity, "unit-activity"), (Area::Network, "unit-network")] {
        run(cx, &model, Command::Navigate(area));
        on_window(cx, window, |window, _| assert_eq!(window.find(id.to_owned()).focused(), Some(true), "{area:?}"));
    }
    run(cx, &model, Command::Cancel);
    on_window(cx, window, |window, _| assert_ne!(window.find("unit-network").focused(), Some(true)));
}

#[gpui::test]
fn the_printer_marks_everything_done_and_clears_it(cx: &mut TestAppContext) {
    let (window, model) = open(cx);
    assert!(model.read_with(cx, |m, _| m.feed().needs_look()) > 0, "the demo starts with something to look at");
    on_window(cx, window, |window, cx| {
        assert!(window.try_find("key-clear-done").is_none(), "nothing is done yet");
        window.click("key-mark-all-done", cx);
    });
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.feed().needs_look()), 0);
    on_window(cx, window, |window, cx| {
        assert!(window.try_find("key-mark-all-done").is_none(), "nothing left to mark");
        window.click("key-clear-done", cx);
    });
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.feed().done_count()), 0, "done events are gone");
    on_window(cx, window, |window, _| assert!(window.try_find("key-clear-done").is_none()));
}

#[gpui::test]
fn details_keys_open_what_is_hidden_and_navigation_opens_its_unit(cx: &mut TestAppContext) {
    let (window, model) = open(cx);
    run(cx, &model, Command::StartSending);
    // One status display: the transmitter has none of its own.
    on_window(cx, window, |window, cx| {
        assert!(window.try_find("master-status").is_some());
        assert!(window.try_find("send-status").is_none(), "the status shows once");
        // Readouts and the analyzer wait behind the transmitter's Details.
        assert!(window.try_find("unit-analyzer").is_none());
        assert!(window.try_find("send-stat-0").is_none());
        // Devices is open; the rarer units show only their plate.
        assert!(window.try_find("form-devices").is_some(), "Devices starts open");
        assert!(window.try_find("form-settings").is_none(), "Settings waits behind Details");
        assert!(window.try_find("listen-form").is_none() && window.try_find("network-form").is_none());
        assert_eq!(window.find("send-details").checked(), Some(false));
        window.click("send-details", cx);
    });
    cx.run_until_parked();
    on_window(cx, window, |window, cx| {
        assert!(window.try_find("unit-analyzer").is_some(), "Details show the analyzer");
        assert!(window.try_find("send-stat-0").is_some(), "and the readouts");
        assert_eq!(window.find("send-details").checked(), Some(true));
        window.click("unit-listen-details", cx);
    });
    cx.run_until_parked();
    on_window(cx, window, |window, _| assert!(window.try_find("listen-form").is_some(), "RX-2 opens on its key"));
    run(cx, &model, Command::Navigate(Area::Settings));
    on_window(cx, window, |window, _| assert!(window.try_find("form-settings").is_some(), "navigation opens SYS-1"));
    // ⌘1…⌘7 open the unit they go to.
    run(cx, &model, Command::Navigate(Area::Network));
    on_window(cx, window, |window, _| assert!(window.try_find("network-form").is_some(), "navigation opens NW-1"));
}
