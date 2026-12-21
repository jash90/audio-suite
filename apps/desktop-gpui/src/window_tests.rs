//! Headless window tests: the real shell and looks in GPUI's test platform,
//! driven by keys and clicks, observed through accessibility labels.

use std::sync::Arc;

use gpui::{px, size, AnyWindowHandle, AppContext as _, Bounds, Entity, Point, TestAppContext, WindowBounds, WindowOptions};
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

use crate::core::command::{Area, Command, CommandKind};
use crate::core::look_id::{LookId, WindowSettingsStore};
use crate::core::status::Status;
use crate::core::view_model::send_vm;
use crate::ui::model::AppModel;
use crate::ui::shell::Shell;

pub(crate) struct Opened {
    pub(crate) window: AnyWindowHandle,
    pub(crate) shell: Entity<Shell>,
    pub(crate) model: Entity<AppModel>,
}

pub(crate) fn open(cx: &mut TestAppContext, look: LookId) -> Opened {
    open_with(cx, look, false)
}

pub(crate) fn open_with(cx: &mut TestAppContext, look: LookId, automatic: bool) -> Opened {
    open_sized(cx, look, automatic, (1200., 800.))
}

pub(crate) fn open_sized(cx: &mut TestAppContext, look: LookId, automatic: bool, (width, height): (f32, f32)) -> Opened {
    cx.update(crate::ui::app::init);
    let backend = Arc::new(crate::core::demo::backend(Some("1.0"), automatic));
    let model = cx.new(|_| AppModel::new(backend, WindowSettingsStore::memory()));
    model.update(cx, |m, cx| m.run(Command::SwitchLook(look), cx));
    let shell_model = model.clone();
    let (window, shell) = cx
        .update(|cx| {
            let bounds = Bounds { origin: Point::default(), size: size(px(width), px(height)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| Shell::new(shell_model, window, cx)))
        })
        .expect("test window");
    model.update(cx, |m, cx| m.refresh(cx));
    cx.run_until_parked();
    Opened { window, shell, model }
}

pub(crate) fn run(cx: &mut TestAppContext, model: &Entity<AppModel>, command: Command) {
    model.update(cx, |m, cx| m.run(command, cx));
    cx.run_until_parked();
}

pub(crate) fn label(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> Option<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.try_find(id.to_owned()).and_then(|e| e.label().map(str::to_owned))
    })
    .unwrap()
}

pub(crate) fn exists(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.try_find(id.to_owned()).is_some()
    })
    .unwrap()
}

#[gpui::test]
fn send_from_shows_inputs_and_outputs_as_two_groups(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    run(cx, &o.model, Command::Navigate(Area::Send));
    let (labels, output_start) = o.model.read_with(cx, |m, _| {
        let vm = send_vm(m.snapshot());
        (vm.devices.iter().map(|d| d.label.clone()).collect::<Vec<_>>(), vm.output_start)
    });
    assert_eq!(labels, ["Default input: Built-in Microphone", "Built-in Microphone", "iPhone (Mac Audio Bridge)", "Built-in Speakers"]);
    assert!(!exists(cx,o.window,"devices-inputs"));
    cx.update_window(o.window, |_,window,cx|window.click("route-input",cx)).unwrap();
    assert_eq!(label(cx, o.window, "devices-inputs").as_deref(), Some("Inputs"));
    assert_eq!(label(cx, o.window, "devices-outputs").as_deref(), Some("Outputs (what the Mac plays)"));
    assert_eq!(label(cx, o.window, &format!("device-{output_start}")).as_deref(), Some("iPhone (Mac Audio Bridge)"));
}

#[gpui::test]
fn both_looks_render_the_same_view_models(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    run(cx, &o.model, Command::StartSending);
    run(cx, &o.model, Command::Navigate(Area::Send));
    let headline = o.model.read_with(cx, |m, _| send_vm(m.snapshot()).headline);
    assert_eq!(label(cx, o.window, "send-headline").as_deref(), Some(headline.as_str()));

    run(cx, &o.model, Command::SwitchLook(LookId::Rack));
    assert_eq!(o.shell.read_with(cx, |s, _| s.look_id()), LookId::Rack);
    assert!(!exists(cx, o.window, "state-pill"), "the command centre is gone");

    run(cx, &o.model, Command::SwitchLook(LookId::CommandCentre));
    assert!(label(cx, o.window, "state-pill").unwrap().starts_with("Stream: "), "the stream's state is in the title bar");
    assert!(!exists(cx, o.window, "status-bar"), "no status bar repeats it");
}

#[gpui::test]
fn the_palette_opens_filters_and_runs_in_both_looks(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let o = open(cx, look);
        cx.update_window(o.window, |_, window, cx| window.press("cmd-k", cx)).unwrap();
        assert!(o.shell.read_with(cx, |s, _| s.palette().is_some()), "⌘K opens the palette in {look:?}");
        cx.update_window(o.window, |_, window, cx| {
            window.input("start send", cx);
            assert_eq!(window.find("palette-entry-0").label(), Some("Start sending"));
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(o.shell.read_with(cx, |s, _| s.palette().is_none()), "running closes the palette");
        assert!(o.model.read_with(cx, |m, _| m.snapshot().ui.sender.running), "the entry ran in {look:?}");

        // Escape closes without running.
        cx.update_window(o.window, |_, window, cx| window.press("cmd-k", cx)).unwrap();
        cx.update_window(o.window, |_, window, cx| window.press("escape", cx)).unwrap();
        assert!(o.shell.read_with(cx, |s, _| s.palette().is_none()));
    }
}

#[gpui::test]
fn every_palette_command_runs_in_each_look(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let o = open(cx, look);
        for running in [false, true] {
            if running {
                run(cx, &o.model, Command::StartSending);
            }
            let entries = o.model.read_with(cx, |m, _| m.palette_entries());
            for entry in entries {
                // Closing the window and switching looks are covered elsewhere.
                if matches!(entry.command.kind(), CommandKind::HideWindow | CommandKind::SwitchLook) {
                    continue;
                }
                run(cx, &o.model, entry.command.clone());
                cx.update_window(o.window, |_, window, cx| {
                    window.close_all_dialogs(cx);
                    window.render_frame(cx);
                })
                .unwrap_or_else(|_| panic!("{:?} closed the window in {look:?}", entry.command));
            }
        }
    }
}

#[gpui::test]
fn the_feed_lists_events_and_the_keys_work_on_it(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    assert!(exists(cx, o.window, "send-headline"), "the window opens on Stream");
    run(cx, &o.model, Command::StartSending);
    run(cx, &o.model, Command::Navigate(Area::Activity));
    let started = o.model.read_with(cx, |m, _| m.feed().events()[0].clone());
    assert_eq!(started.title, "Sending started");
    assert_eq!(label(cx, o.window, &format!("event-{}", started.id)).as_deref(), Some("In progress: Sending started"));

    // J selects the first line in display order (the driver update needs
    // attention, so it comes before the sender's progress line).
    let first = o.model.read_with(cx, |m, _| m.feed().get(m.feed().order()[0]).unwrap().clone());
    assert_eq!(first.status, Status::Attention);
    let id = first.id;
    let row = format!("event-{id}");
    cx.update_window(o.window, |_, window, cx| window.press("j", cx)).unwrap();
    cx.update_window(o.window, |_, window, cx| window.press("e", cx)).unwrap();
    cx.run_until_parked();
    assert!(o.model.read_with(cx, |m, _| m.feed().get(id).unwrap().done), "J selects, E marks done");
    assert_eq!(label(cx, o.window, &row), Some(format!("Needs attention: {} (done)", first.title)));

    // ⌘2 goes to Stream, ⌘1 back; Escape clears the selection.
    cx.update_window(o.window, |_, window, cx| window.press("cmd-2", cx)).unwrap();
    assert!(exists(cx, o.window, "send-headline"));
    cx.update_window(o.window, |_, window, cx| window.press("cmd-1", cx)).unwrap();
    assert!(exists(cx, o.window, &row));
    let opened = format!("peek-done-{id}");
    assert!(exists(cx, o.window, &opened), "the selected line is open in place");
    cx.update_window(o.window, |_, window, cx| window.press("space", cx)).unwrap();
    assert!(!exists(cx, o.window, &opened), "Space closes it");
    cx.update_window(o.window, |_, window, cx| window.press("space", cx)).unwrap();
    assert!(exists(cx, o.window, &opened), "and opens it again");
    cx.update_window(o.window, |_, window, cx| window.press("space", cx)).unwrap();
    cx.update_window(o.window, |_, window, cx| window.press("escape", cx)).unwrap();
    assert!(!exists(cx, o.window, &opened), "Escape after Space does not open the line again");
    cx.update_window(o.window, |_, window, cx| window.press("escape", cx)).unwrap();
    cx.update_window(o.window, |_, window, cx| window.press("escape", cx)).unwrap();
    assert!(!exists(cx, o.window, &opened), "nothing selected, nothing open");
    assert!(!exists(cx, o.window, "inspector"), "no inspector beside the list");
}

#[gpui::test]
fn the_sidebar_groups_the_areas_and_command_comma_opens_settings(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    for id in ["nav-group-audio", "nav-group-connections", "nav-group-history", "nav-stream", "nav-listen", "nav-activity", "nav-settings"] {
        assert!(exists(cx, o.window, id), "{id}");
    }
    let stream = label(cx, o.window, "nav-stream").unwrap();
    assert!(stream.starts_with("Stream, "), "Stream says its state: {stream}");
    assert_eq!(label(cx, o.window, "route-mac").as_deref(), Some("This Mac: Built-in Speakers"));
    assert_eq!(label(cx, o.window, "state-pill").as_deref(), Some("Stream: This Mac"));
    for id in ["audio-route", "route-source", "route-phone", "local-controls", "where-it-goes", "what-is-sent", "recent"] {
        assert!(exists(cx, o.window, id), "the Stream page's {id} group");
    }
    // Recent is the newest lines, not the worst: a start comes before the
    // older driver line that needs attention.
    run(cx, &o.model, Command::StartSending);
    assert_eq!(label(cx, o.window, "recent-0").as_deref(), Some("Sending started"));
    cx.update_window(o.window, |_, window, cx| window.press("cmd-,", cx)).unwrap();
    assert_eq!(label(cx, o.window, "title").as_deref(), Some("Settings"));
    assert!(exists(cx, o.window, "stream-settings"), "the stream's set-once switches are in Settings");
}

#[gpui::test]
fn slash_on_another_area_opens_activity_with_its_filter(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    run(cx, &o.model, Command::Navigate(Area::Send));
    assert!(!exists(cx, o.window, "search"), "the filter is for Activity only");
    run(cx, &o.model, Command::FocusSearch);
    assert!(exists(cx, o.window, "search"), "`/` shows the filter it focuses");
}

#[gpui::test]
fn automatic_mode_puts_the_output_buttons_on_the_primary_action(cx: &mut TestAppContext) {
    let o = open_with(cx, LookId::CommandCentre, true);
    run(cx, &o.model, Command::Navigate(Area::Send));
    assert_eq!(label(cx, o.window, "send-headline").as_deref(), Some("Waiting: select iPhone (Mac Audio Bridge) as output"));
    assert!(exists(cx, o.window, "automatic"));
    assert!(exists(cx, o.window, "follow-switch"));
    cx.update_window(o.window, |_, window, cx| window.press("cmd-enter", cx)).unwrap();
    cx.run_until_parked();
    let follow = o.model.read_with(cx, |m, _| m.snapshot().ui.sender.follow.clone()).unwrap();
    assert!(follow.output_is_ours, "⌘↩ uses the iPhone as output");
    let toggle = o.model.read_with(cx, |m, _| send_vm(m.snapshot()).toggle_label);
    assert_eq!(toggle, "Switch back to built-in output");
    assert_eq!(label(cx, o.window, "title-toggle").as_deref(), Some(toggle.as_str()));
}

#[gpui::test]
fn driver_actions_open_a_confirmation_first(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    run(cx, &o.model, Command::InstallDriver);
    let open = cx.update_window(o.window, |_, window, cx| window.has_active_dialog(cx)).unwrap();
    assert!(open, "the sheet asks before the administrator prompt");
    assert_eq!(o.model.read_with(cx, |m, _| m.snapshot().driver.state), suite_desktop_core::driver::DriverState::Outdated);
}

#[gpui::test]
fn the_header_stays_put_while_an_app_volume_change_runs(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    run(cx, &o.model, Command::Navigate(Area::Activity));
    let filter_x = |cx: &mut TestAppContext| {
        cx.update_window(o.window, |_, window, cx| {
            window.render_frame(cx);
            window.try_find_by_label("Filter the list").expect("the Filter field").bounds().origin.x
        })
        .unwrap()
    };
    let resting = filter_x(cx);
    let volume = crate::core::apps_area::AppAction::SetVolume { key: "com.example.player".into(), name: "Test Player".into(), volume: 0.4 };
    o.model.update(cx, |m, cx| m.run(Command::App(volume), cx));
    assert!(o.model.read_with(cx, |m, _| m.busy()), "the volume command is still running");
    assert_eq!(filter_x(cx), resting, "an app's volume does not move the Filter field");
    cx.run_until_parked();
    // The route action lives on its own page.
    o.model.update(cx, |m, cx| m.run(Command::ToggleSending, cx));
    assert_eq!(filter_x(cx), resting, "stream changes keep the filter fixed");
    cx.run_until_parked();
}

#[gpui::test]
fn controls_have_accessible_names(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    run(cx, &o.model, Command::Navigate(Area::Send));
    cx.update_window(o.window, |_, window, cx| {
        window.render_frame(cx);
        let tabs = window.find_all_by_role(gpui::Role::Tab);
        assert_eq!(tabs.len(), Area::ALL.len());
        assert!(tabs.iter().all(|t| t.label().is_some_and(|l| !l.is_empty())));
        assert!(window.try_find_by_label("Send volume").is_some());
    })
    .unwrap();
    // Set once, so in Settings.
    run(cx, &o.model, Command::Navigate(Area::Settings));
    cx.update_window(o.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find_by_label("The phone controls this Mac's player").is_some());
        assert!(window.try_find_by_label("Look").is_some(), "the look picker");
    })
    .unwrap();
}

#[gpui::test]
fn each_look_gets_its_own_window_size_back(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    let window_size = |cx: &mut TestAppContext| {
        cx.update_window(o.window, |_, window, _| {
            let s = window.bounds().size;
            (f32::from(s.width).round(), f32::from(s.height).round())
        })
        .unwrap()
    };
    assert_eq!(window_size(cx), (1200., 800.));

    // First time in the Rack: its own default size.
    run(cx, &o.model, Command::SwitchLook(LookId::Rack));
    assert_eq!(window_size(cx), crate::core::window_place::WindowSize::WIDE.default);

    // Resized there, then back to the command centre and back again.
    cx.update_window(o.window, |_, window, _| window.resize(size(px(950.), px(700.)))).unwrap();
    cx.run_until_parked();
    run(cx, &o.model, Command::SwitchLook(LookId::CommandCentre));
    assert_eq!(window_size(cx), (1200., 800.), "the command centre's size comes back");
    run(cx, &o.model, Command::SwitchLook(LookId::Rack));
    assert_eq!(window_size(cx), (950., 700.), "and the Rack's");
    let kept = o.model.read_with(cx, |m, _| m.window_place(LookId::Rack)).expect("kept per look");
    assert_eq!((kept.width, kept.height), (950., 700.));
}

#[gpui::test]
fn a_look_switch_keeps_the_new_looks_saved_place(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    // The Rack was last left elsewhere, away from where the window is now.
    let left = crate::core::window_place::Rect::new(900., 80., 1180., 760.);
    o.model.update(cx, |m, _| m.note_window_place(LookId::Rack, left));
    run(cx, &o.model, Command::SwitchLook(LookId::Rack));
    cx.update_window(o.window, |_, window, _| window.resize(size(px(950.), px(700.)))).unwrap();
    cx.run_until_parked();
    let here = cx.update_window(o.window, |_, window, _| f32::from(window.bounds().origin.x)).unwrap();
    assert_ne!(here, 900., "the window really is somewhere else");
    // Leaving the look notes where it is.
    run(cx, &o.model, Command::SwitchLook(LookId::CommandCentre));
    let kept = o.model.read_with(cx, |m, _| m.window_place(LookId::Rack)).unwrap();
    assert_eq!((kept.x, kept.y), (900., 80.), "the switch and the resize do not move its place");
    assert_eq!((kept.width, kept.height), (950., 700.), "but its size follows");
}

#[gpui::test]
fn a_shortcut_works_in_every_look_whatever_had_focus(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let o = open(cx, look);
        // Focus gone (the focused element left the tree, or was never in it).
        cx.update_window(o.window, |_, window, cx| window.blur(cx)).unwrap();
        cx.update_window(o.window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
        cx.update_window(o.window, |_, window, cx| window.press("cmd-k", cx)).unwrap();
        assert!(o.shell.read_with(cx, |s, _| s.palette().is_some()), "⌘K opens the palette in {look:?} after focus was lost");
        // And with the palette open, typing still reaches its field.
        cx.update_window(o.window, |_, window, cx| window.blur(cx)).unwrap();
        cx.update_window(o.window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
        cx.update_window(o.window, |_, window, cx| {
            window.input("start send", cx);
            assert_eq!(window.find("palette-entry-0").label(), Some("Start sending"));
        })
        .unwrap();
    }
}

#[gpui::test]
fn a_palette_row_runs_when_pressed_in_the_smallest_window(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let narrow = crate::looks::window_min_size();
        let o = open_sized(cx, look, false, narrow);
        cx.update_window(o.window, |_, window, cx| window.press("cmd-k", cx)).unwrap();
        cx.update_window(o.window, |_, window, cx| {
            window.input("start send", cx);
            window.render_frame(cx);
            let row = window.find("palette-entry-0");
            assert_eq!(row.label(), Some("Start sending"));
            let (left, right) = (f32::from(row.bounds().left()), f32::from(row.bounds().right()));
            assert!(left >= 0. && right <= narrow.0, "the row ({left}..{right}) fits the {} px window in {look:?}", narrow.0);
            window.click("palette-entry-0", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(o.model.read_with(cx, |m, _| m.snapshot().ui.sender.running), "pressing the row ran it in {look:?}");
        assert!(o.shell.read_with(cx, |s, _| s.palette().is_none()));
    }
}

#[gpui::test]
fn a_pick_list_shows_and_names_the_selected_option(cx: &mut TestAppContext) {
    for look in LookId::ALL {
        let o = open(cx, look);
        run(cx, &o.model, Command::Navigate(Area::Settings));
        let latencies = o.model.read_with(cx, |m, _| crate::core::settings_area::settings_vm(m.snapshot()).latencies);
        assert!(latencies.len() > 1);
        cx.update_window(o.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("latency").role(), Some(gpui::Role::RadioGroup));
            for (i, option) in latencies.iter().enumerate() {
                let radio = window.find(format!("latency-{i}"));
                assert_eq!(radio.role(), Some(gpui::Role::RadioButton), "{} is a radio button in {look:?}", option.label);
                assert_eq!(radio.checked(), Some(option.selected), "{} reports its state in {look:?}", option.label);
                let name = format!("Latency: {}{}", option.label, if option.selected { ", selected" } else { "" });
                assert_eq!(radio.label(), Some(name.as_str()));
            }
        })
        .unwrap();
        assert_eq!(latencies.iter().filter(|o| o.selected).count(), 1);
    }
}

#[gpui::test]
fn the_stream_toggle_is_in_the_route_heading_only(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    run(cx, &o.model, Command::Navigate(Area::Send));
    assert!(!exists(cx, o.window, "send-toggle"), "the status card does not repeat the toggle");
    let toggle = o.model.read_with(cx, |m, _| send_vm(m.snapshot()).toggle_label);
    assert_eq!(label(cx, o.window, "title-toggle").as_deref(), Some(toggle.as_str()));
    // Still reachable in the palette.
    let (entries, command) = o.model.read_with(cx, |m, _| (m.palette_entries(), send_vm(m.snapshot()).toggle_command));
    assert!(entries.iter().any(|e| e.command == command), "{command:?} is a palette entry");
}

#[gpui::test]
fn a_shortcut_works_right_after_a_look_switch(cx: &mut TestAppContext) {
    // Through the palette's row, and through the command alone.
    for through_palette in [true, false] {
        let o = open(cx, LookId::CommandCentre);
        if through_palette {
            cx.update_window(o.window, |_, window, cx| window.press("cmd-k", cx)).unwrap();
            cx.update_window(o.window, |_, window, cx| window.input("switch look: rack", cx)).unwrap();
            cx.update_window(o.window, |_, window, cx| window.press("enter", cx)).unwrap();
        } else {
            run(cx, &o.model, Command::SwitchLook(LookId::Rack));
        }
        cx.run_until_parked();
        assert_eq!(o.shell.read_with(cx, |s, _| s.look_id()), LookId::Rack);
        cx.update_window(o.window, |_, window, cx| window.press("cmd-k", cx)).unwrap();
        assert!(o.shell.read_with(cx, |s, _| s.palette().is_some()), "⌘K opens the palette in the new look (through the palette: {through_palette})");
    }
}

#[gpui::test]
fn long_secondary_text_wraps_inside_its_form(cx: &mut TestAppContext) {
    for (look, size) in [(LookId::CommandCentre, (1200., 800.)), (LookId::Rack, crate::core::window_place::WindowSize::WIDE.min)] {
        let o = open_sized(cx, look, false, size);
        run(cx, &o.model, Command::Navigate(Area::Devices));
        cx.update_window(o.window, |_, window, cx| {
            window.render_frame(cx);
            let detail = window.find("handoff-detail").bounds();
            let (container, name) = match look {
                LookId::CommandCentre => (window.find("main-list").bounds(), "the main panel"),
                LookId::Rack => (window.find("unit-devices").bounds(), "the unit"),
            };
            assert!(detail.right() <= container.right(), "the text ends at {:?}, {name} at {:?} in {look:?}", detail.right(), container.right());
        })
        .unwrap();
    }
}

#[gpui::test]
fn the_apps_sentence_shows_once_in_each_look(cx: &mut TestAppContext) {
    use crate::core::apps_area::NOTE;
    // Both looks give the form the short note, not the whole sentence.
    assert!(!NOTE.starts_with(Area::Apps.subtitle()));
    for look in LookId::ALL {
        let o = open(cx, look);
        run(cx, &o.model, Command::Navigate(Area::Apps));
        assert_eq!(label(cx, o.window, "apps-intro").as_deref(), Some(NOTE), "{look:?}");
    }
}

#[gpui::test]
fn the_devices_area_picks_the_macs_output_and_input_as_sound_settings_do(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    run(cx, &o.model, Command::Navigate(Area::Devices));
    assert!(exists(cx, o.window, "form-sound"));
    assert_eq!(label(cx, o.window, "sound-input-0").as_deref(), Some("Mac input: Built-in Microphone, selected"));
    let usb = Command::SetSystemDevice { input: true, uid: "demo-usb".into(), name: "USB Microphone".into() };
    run(cx, &o.model, usb);
    assert_eq!(label(cx, o.window, "sound-input-1").as_deref(), Some("Mac input: USB Microphone, selected"));
    assert_eq!(label(cx, o.window, "sound-input-0").as_deref(), Some("Mac input: Built-in Microphone"));
}

#[gpui::test]
fn the_macs_volume_follows_the_system_and_sets_it(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    run(cx, &o.model, Command::Navigate(Area::Devices));
    assert!(exists(cx, o.window, "form-sound"));
    run(cx, &o.model, Command::SetSystemVolume(0.25));
    let percent = o.model.read_with(cx, |m, _| crate::core::view_model::sound_vm(m.snapshot()).and_then(|vm| vm.volume_percent));
    assert_eq!(percent, Some(25));
}

#[gpui::test]
fn the_menu_bar_panel_shows_the_stream_and_a_way_to_each_page(cx: &mut TestAppContext) {
    use crate::ui::panel::{MenuBarPanel, PANEL_HEIGHT, PANEL_WIDTH};
    let o = open(cx, LookId::CommandCentre);
    let model = o.model.clone();
    let (panel, _) = cx
        .update(|cx| {
            let bounds = Bounds { origin: Point::default(), size: size(px(PANEL_WIDTH), px(PANEL_HEIGHT)) };
            let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
            gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| MenuBarPanel::new(model, window, cx)))
        })
        .expect("panel window");
    cx.run_until_parked();
    let headline = |cx: &mut TestAppContext| o.model.read_with(cx, |m, _| send_vm(m.snapshot()).headline);
    let shown = headline(cx);
    assert!(exists(cx, panel, "panel-local"));
    assert!(exists(cx, panel, "panel-mac-volume"));
    assert!(exists(cx, panel, "panel-mixer"));
    assert!(!exists(cx, panel, "panel-source"));
    assert!(!exists(cx, panel, "panel-toggle"));
    cx.update_window(panel, |_, window, cx| window.click("panel-stream-header", cx)).unwrap();
    assert!(!exists(cx, panel, "panel-stream-volume"));
    assert!(!exists(cx, panel, "panel-receiver-0"));
    cx.update_window(panel, |_, window, cx| window.click("panel-send-to", cx)).unwrap();
    assert!(exists(cx, panel, "panel-receiver-0"));
    cx.update_window(panel, |_, window, cx| window.click("panel-source", cx)).unwrap();
    assert!(!exists(cx, panel, "panel-receiver-0"));
    assert!(exists(cx, panel, "panel-source-0"));
    cx.update_window(panel, |_, window, cx| window.click("panel-stream-header", cx)).unwrap();
    assert!(!exists(cx, panel, "panel-source"));
    cx.update_window(panel, |_, window, cx| window.click("panel-stream-header", cx)).unwrap();
    assert!(!exists(cx, panel, "panel-source-0"));
    cx.update_window(panel, |_, window, cx| window.click("panel-source", cx)).unwrap();
    cx.update_window(panel, |_, window, cx| window.click("panel-source-0", cx)).unwrap();
    cx.run_until_parked();
    assert!(exists(cx, panel, "panel-input-note"));
    assert!(!o.model.read_with(cx, |m, _| m.snapshot().sending()));
    for id in ["panel-output", "panel-source", "panel-toggle", "panel-send-to", "panel-listen", "panel-devices", "panel-network", "panel-activity", "panel-settings"] {
        assert!(exists(cx, panel, id), "{id}");
    }
    run(cx, &o.model, Command::StartSending);
    assert!(exists(cx, panel, "panel-stream-volume"));
    assert!(!exists(cx, panel, "panel-local"));
    let now = headline(cx);
    assert_ne!(now, shown, "the demo's headline changes when sending starts");
    assert_eq!(label(cx, panel, "panel-headline").as_deref(), Some(now.as_str()), "the panel follows the model");
}

#[gpui::test]
fn escape_closes_the_menu_bar_panel_from_inside_and_the_model_polls_only_while_open(cx: &mut TestAppContext) {
    use crate::ui::panel;
    let o = open(cx, LookId::CommandCentre);
    let model = o.model.clone();
    cx.update(|cx| cx.set_global(crate::ui::model::GlobalModel(model)));
    let icon = panel::Placement { display: None, origin: gpui::point(px(1000.), px(43.)) };
    cx.update(|cx| panel::toggle(icon, cx));
    cx.run_until_parked();
    let window = cx.update(panel::panel_window).expect("the panel is open");
    assert!(o.model.read_with(cx, |m, _| m.panel_open()), "the panel asks for the full state");
    assert!(exists(cx, window, "panel-stream-header"));
    assert!(!exists(cx, window, "panel-toggle"));
    // Escape is handled inside the panel's own key handler.
    cx.update_window(window, |_, window, cx| window.press("escape", cx)).unwrap();
    cx.run_until_parked();
    assert!(cx.update_window(window, |_, _, _| ()).is_err(), "the panel window is gone");
    assert!(cx.update(panel::panel_window).is_none());
    assert!(!o.model.read_with(cx, |m, _| m.panel_open()));
    // The icon opens it again.
    cx.update(|cx| panel::toggle(icon, cx));
    cx.run_until_parked();
    assert!(cx.update(panel::panel_window).is_some(), "a click on the icon opens it again");
}

#[gpui::test]
fn the_shortcuts_shown_in_the_menu_bar_panel_work_there(cx: &mut TestAppContext) {
    use crate::ui::panel;
    let o = open(cx, LookId::CommandCentre);
    let model = o.model.clone();
    cx.update(|cx| {
        cx.set_global(crate::ui::model::GlobalModel(model));
        cx.set_global(crate::ui::app::MainWindow(Some(o.window)));
    });
    run(cx, &o.model, Command::Navigate(Area::Send));
    let placement = panel::Placement { display: None, origin: gpui::point(px(1000.), px(43.)) };
    cx.update(|cx| panel::toggle(placement, cx));
    cx.run_until_parked();
    let window = cx.update(panel::panel_window).expect("the panel is open");
    let sending = |cx: &mut TestAppContext| o.model.read_with(cx, |m, _| m.snapshot().ui.sender.running);
    assert!(!sending(cx));

    // ⌘↩ (on the panel's toggle) starts the stream; the panel stays.
    cx.update_window(window, |_, window, cx| window.press("cmd-enter", cx)).unwrap();
    cx.run_until_parked();
    assert!(sending(cx), "⌘↩ in the panel starts sending");
    assert!(cx.update(panel::panel_window).is_some(), "the panel stays open");

    // ⌘, (on the Settings link) opens Settings in the main window.
    cx.update_window(window, |_, window, cx| window.press("cmd-,", cx)).unwrap();
    cx.run_until_parked();
    assert!(cx.update(panel::panel_window).is_none(), "the panel closes");
    assert_eq!(label(cx, o.window, "title").as_deref(), Some("Settings"));
}

#[gpui::test]
fn the_tray_keeps_app_activity_when_the_window_closes(cx: &mut TestAppContext) {
    let o = open(cx, LookId::CommandCentre);
    o.model.update(cx, |m, cx| {
        m.set_window_open(true, cx);
        assert!(m.tray().status_line.contains("Built-in Speakers"));
        m.set_window_open(false, cx);
        let tray = m.tray();
        assert_eq!(tray.status_line, "2 active apps · Stream off");
        assert!(!tray.stop_enabled);
        assert!(tray.tooltip.contains("2 active apps"));
    });
}

#[gpui::test]
fn route_pickers_and_mixer_expand_without_starting_a_stream(cx: &mut TestAppContext) {
    let o = open_sized(cx, LookId::CommandCentre, false, (1440., 1050.));
    let click = |cx: &mut TestAppContext, id: &'static str| {
        cx.update_window(o.window, |_, window, cx| window.click(id, cx)).unwrap();
        cx.run_until_parked();
    };
    click(cx, "route-receiver");
    assert!(exists(cx, o.window, "receiver-0"));
    click(cx, "route-input");
    assert!(!exists(cx, o.window, "receiver-0"));
    assert!(exists(cx, o.window, "devices-inputs"));
    click(cx, "route-input");
    assert!(!exists(cx, o.window, "devices-inputs"));
    click(cx, "open-mixer");
    assert!(!exists(cx, o.window, "app-0-eq-0"));
    click(cx, "app-0-preset");
    assert!(exists(cx, o.window, "app-0-eq-0"));
    click(cx, "app-0-preset");
    assert!(!exists(cx, o.window, "app-0-eq-0"));
    assert!(!o.model.read_with(cx, |m, _| send_vm(m.snapshot()).running));
}

#[gpui::test]
fn panel_moves_bluetooth_both_ways_without_streaming(cx: &mut TestAppContext) {
    use crate::ui::panel::{MenuBarPanel, PANEL_HEIGHT, PANEL_WIDTH};
    let o = open(cx, LookId::CommandCentre);
    let model = o.model.clone();
    let (panel, _) = cx.update(|cx| {
        let bounds = Bounds { origin: Point::default(), size: size(px(PANEL_WIDTH), px(PANEL_HEIGHT)) };
        let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
        gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| MenuBarPanel::new(model, window, cx)))
    }).unwrap();
    cx.run_until_parked();
    let click = |cx: &mut TestAppContext, id: &'static str| {
        cx.update_window(panel, |_, window, cx| window.click(id, cx)).unwrap();
        cx.run_until_parked();
    };
    assert!(!exists(cx, panel, "panel-bt-0-0"));
    click(cx, "panel-bt-enable");
    assert!(exists(cx, panel, "panel-stream-header"));
    assert!(!exists(cx, panel, "panel-toggle"));
    assert!(exists(cx, panel, "panel-bt-device-0"));
    click(cx, "panel-bt-refresh");
    assert_eq!(label(cx, panel, "panel-bt-0-0").as_deref(), Some("Przenieś na Test Mac (2)"));
    click(cx, "panel-bt-0-0");
    assert!(!o.model.read_with(cx, |m, _| m.snapshot().peers.devices[0].here));
    assert_eq!(label(cx, panel, "panel-bt-0-0").as_deref(), Some("Przejmij z Test Mac (2)"));
    click(cx, "panel-bt-0-0");
    assert!(o.model.read_with(cx, |m, _| m.snapshot().peers.devices[0].here));
    assert!(!exists(cx, panel, "panel-bt-others"));
    // Removing the simulated peer leaves the headphones with no move actions.
    o.model.update(cx, |m, cx| {
        let forget = crate::core::devices_area::devices_vm(m.snapshot()).computers[0].forget.clone();
        m.run_confirmed(forget, cx);
    });
    cx.run_until_parked();
    assert_eq!(label(cx, panel, "panel-bt-others").as_deref(), Some("Pozostałe urządzenia (1)"));
    assert!(!exists(cx, panel, "panel-bt-device-0"));
    click(cx, "panel-bt-others");
    assert_eq!(label(cx, panel, "panel-bt-device-0").as_deref(), Some("Test Headphones"));
    assert!(!exists(cx, panel, "panel-bt-0-0"));
    assert!(exists(cx, panel, "panel-stream-header"));
    assert!(!exists(cx, panel, "panel-toggle"));
    click(cx, "panel-bt-others");
    assert!(!exists(cx, panel, "panel-bt-device-0"));
    assert!(exists(cx, panel, "panel-stream-header"));
    assert!(!exists(cx, panel, "panel-toggle"));
    assert!(!o.model.read_with(cx, |m, _| send_vm(m.snapshot()).running));
}
