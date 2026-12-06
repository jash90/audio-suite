//! The rack's units. Each takes the frame's view models and returns a
//! plate; every action runs a [`Command`] through the model.

use std::rc::Rc;

use gpui::{div, prelude::*, px, AnyElement, App, Context, Entity, FontWeight, Role, SharedString, Subscription, Window};
use gpui_kit::TestSupportExt as _;

use crate::core::activity::ActivityFeed;
use crate::core::command::{Area, Command};
use crate::core::fallback::{fallback_sections, FallbackRow, FallbackSection};
use crate::core::keymap::{display, shortcut_for};
use crate::core::status::Status;
use crate::core::telemetry::Cell;
use crate::core::view_model::{driver_vm_for, send_vm, status_bar_vm, DriverVm, OptionVm, SendVm, StatusBarVm};
use crate::looks::rack::palette::RackPalette;
use crate::looks::rack::parts::{self, control_colors, key, led, legend, note, MONO};
use crate::looks::rack::Rack;
use crate::ui::draw::controls::{keyed_focus, option_cap, Dial, DetentKnob, LeverSwitch};
use crate::ui::draw::geometry::ValueRange;
use crate::ui::forms;
use crate::ui::levels::LevelMeter;
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, tokens};
use crate::ui::widgets::run_command;

/// Packet-strip cells: one per second of the history.
const STRIP_CELLS: usize = 24;
/// Lines the activity printer shows.
const RECEIPT_LINES: usize = 12;

/// Everything one frame draws, read once per render.
pub(crate) struct Frame {
    send: SendVm,
    driver: DriverVm,
    bar: StatusBarVm,
    feed: ActivityFeed,
    sections: Vec<FallbackSection>,
    cells: Vec<Cell>,
    busy: bool,
}

impl Frame {
    pub(crate) fn read(rack: &Rack, cx: &App) -> Self {
        let m = rack.model.read(cx);
        let history = m.history();
        // The strip ends at the newest snapshot (they come every second).
        let cells = history.latest().map(|p| history.cells(p.at + 0.5, STRIP_CELLS)).unwrap_or_else(|| vec![Cell::Idle; STRIP_CELLS]);
        Self {
            send: send_vm(m.snapshot()),
            driver: driver_vm_for(m.snapshot()),
            bar: status_bar_vm(m.snapshot()),
            feed: m.feed().clone(),
            sections: fallback_sections(m.snapshot(), m.feed()),
            cells,
            busy: m.busy(),
        }
    }

    /// The fallback rows of `area`, each once.
    fn rows_in(&self, area: Area) -> Vec<&FallbackRow> {
        let mut seen = Vec::<&str>::new();
        self.sections
            .iter()
            .flat_map(|s| s.rows.iter())
            // Needs-a-look lines are on the printer.
            .filter(|r| r.area == area && !r.id.starts_with("event-"))
            .filter(|r| {
                let fresh = !seen.contains(&r.id.as_str());
                seen.push(r.id.as_str());
                fresh
            })
            .collect()
    }
}

fn hint(command: &Command) -> Option<String> {
    shortcut_for(command).map(display)
}

fn runner(model: &Entity<AppModel>, command: Command) -> impl Fn(&mut Window, &mut App) + 'static {
    let model = model.clone();
    move |_, cx| run_command(&model, command.clone(), cx)
}

fn unit_focused(rack: &Rack, area: Area, window: &Window) -> bool {
    rack.spot == Some(area) || rack.focus_for(area).is_focused(window)
}

// ---------------------------------------------------------------- master

pub(crate) fn master(rack: &Rack, f: &Frame, p: &RackPalette, window: &mut Window, cx: &mut App) -> AnyElement {
    let send = &f.send;
    let path = f.bar.items.iter().find(|i| i.label == "Path").map(|i| i.value.clone()).unwrap_or_default();
    let status_line = div()
        .id("master-status")
        .role(Role::Status)
        .aria_label(SharedString::from(format!("{}: {}", send.status.label(), send.headline)))
        .test_support()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(led(p, send.status, 10.))
        .child(div().truncate().child(send.headline.clone()));
    let indicators = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(12.))
        .text_size(px(12.))
        .child(div().flex().items_center().gap(px(4.)).child(legend(p, "Path", false)).child(path))
        .child(div().flex().items_center().gap(px(4.)).child(led(p, f.driver.status, 8.)).child(legend(p, "Driver", false)).child(f.driver.short.clone()))
        .children(f.bar.items.iter().filter(|i| i.label == "Listen").map(|i| {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(led(p, i.status.unwrap_or(Status::Off), 8.))
                .child(legend(p, "RX", false))
                .child(i.value.clone())
                .into_any_element()
        }));
    let palette_key = key(
        p,
        "key-command",
        "Command",
        hint(&Command::OpenPalette).as_deref(),
        None,
        false,
        window,
        cx,
        runner(&rack.model, Command::OpenPalette),
    );
    let power = parts::power_key(
        p,
        send.status,
        send.toggle_label.clone(),
        &hint(&Command::ToggleSending).unwrap_or_default(),
        !send.toggle_enabled || f.busy,
        window,
        cx,
        runner(&rack.model, send.toggle_command.clone()),
    );
    let mut children = vec![div()
        .flex()
        .items_center()
        .gap(px(16.))
        .child(div().flex().flex_col().flex_1().min_w_0().gap(px(8.)).child(parts::vfd(p).child(status_line)).child(indicators))
        .child(palette_key)
        .child(power)
        .into_any_element()];
    if let Some(problem) = &send.problem {
        children.push(problem_line(p, "master-problem", problem));
    }
    parts::unit(p, "unit-master", "AS-1", "Master", p.led_green, None, false, children)
}

fn problem_line(p: &RackPalette, id: &str, text: &str) -> AnyElement {
    div()
        .mt(px(8.))
        .child(
            parts::lcd(p)
                .id(SharedString::from(id.to_owned()))
                .role(Role::Alert)
                .aria_label(SharedString::from(text.to_owned()))
                .test_support()
                .bg(hsla(0x2a0806ff))
                .text_color(hsla(0xffb4a8ff))
                .flex()
                .gap(px(8.))
                .child(led(p, Status::Problem, 8.))
                .child(text.to_owned()),
        )
        .into_any_element()
}

// ---------------------------------------------------------------- left column

pub(crate) fn left_units(rack: &Rack, f: &Frame, p: &RackPalette, window: &mut Window, cx: &mut App) -> Vec<AnyElement> {
    vec![transmitter(rack, f, p, window, cx), analyzer(rack, f, p), system(rack, f, p, window, cx)]
}

fn selected_index(options: &[OptionVm]) -> usize {
    options.iter().position(|o| o.selected).unwrap_or(0)
}

fn option_label(o: &OptionVm) -> SharedString {
    match o.note {
        Some(note) => format!("{} ({note})", o.label).into(),
        None => o.label.clone().into(),
    }
}

/// A detent knob over `options`, each position running its command.
fn selector(rack: &Rack, p: &RackPalette, id: &str, label: &str, options: &[OptionVm], disabled: bool) -> AnyElement {
    let commands: Vec<Command> = options.iter().map(|o| o.command.clone()).collect();
    let model = rack.model.clone();
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.))
        .child(
            DetentKnob::new(id.to_owned(), label.to_owned(), options.iter().map(|o| o.label.clone().into()).collect(), selected_index(options))
                .colors(control_colors(p))
                .disabled(disabled)
                .on_change(move |index, _, cx| {
                    if let Some(command) = commands.get(index) {
                        run_command(&model, command.clone(), cx);
                    }
                }),
        )
        .child(legend(p, label.to_owned(), true))
        .into_any_element()
}

/// The capture device list: an LCD drum of options.
fn drum(rack: &Rack, p: &RackPalette, options: &[OptionVm], window: &mut Window, cx: &mut App) -> AnyElement {
    let rows: Vec<AnyElement> = options
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let id = SharedString::from(format!("send-from-{i}"));
            let focus = keyed_focus(SharedString::from(format!("send-from-{i}-focus")), window, cx);
            let focused = focus.is_focused(window);
            let (fg, bg) = if o.selected { (p.lcd_bg, p.lcd_fg) } else { (p.lcd_fg, p.lcd_bg) };
            let row = div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(4.))
                .min_h(px(24.))
                .px(px(8.))
                .rounded(px(2.))
                .bg(hsla(bg))
                .text_color(hsla(fg))
                .when(o.selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                .when(focused, |d| d.border_1().border_color(hsla(p.focus)))
                .child(div().w(px(12.)).child(if o.selected { "▸" } else { "" }))
                .child(div().truncate().child(o.label.clone()))
                .when_some(o.note, |d, n| d.child(div().text_color(hsla(if o.selected { fg } else { p.lcd_dim })).child(n)));
            option_cap(row, &focus, option_label(o), o.selected, Rc::new(runner(&rack.model, o.command.clone())))
        })
        .collect();
    parts::lcd(p)
        .id("send-from")
        .role(Role::ListBox)
        .aria_label("Send from")
        .test_support()
        .p(px(4.))
        .text_size(px(12.))
        .flex()
        .flex_col()
        .children(rows)
        .into_any_element()
}

fn transmitter(rack: &Rack, f: &Frame, p: &RackPalette, window: &mut Window, cx: &mut App) -> AnyElement {
    let send = &f.send;
    let colors = control_colors(p);
    let model = rack.model.clone();
    let mut children = vec![
        parts::lcd(p)
            .id("send-status")
            .role(Role::Status)
            .aria_label(SharedString::from(format!("{}. {}", send.headline, send.detail)))
            .test_support()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().flex().items_center().gap(px(8.)).child(led(p, send.status, 8.)).child(send.headline.clone()))
            .when(!send.detail.is_empty(), |d| d.child(div().text_color(hsla(p.lcd_dim)).text_size(px(12.)).child(send.detail.clone())))
            .into_any_element(),
    ];
    // A permission in the way (Local Network, System Audio Recording) with
    // its fix, and the track Now Playing: the shared forms.
    let t = tokens(cx);
    if let Some(permission) = crate::core::permission::permission_vm(rack.model.read(cx).snapshot()) {
        children.push(div().mt(px(8.)).child(crate::ui::forms::permission::permission_banner(&permission, &rack.model, &t)).into_any_element());
    }
    if let Some(track) = forms::now_playing::render(&rack.model, &t, cx) {
        children.push(div().mt(px(8.)).child(track).into_any_element());
    }
    children.extend([
        div()
            .mt(px(12.))
            .flex()
            .items_start()
            .gap(px(16.))
            .child(div().flex().flex_col().items_center().gap(px(4.)).child(rack_meter(rack, MeterKind::Vu)).child(legend(p, "Output · VU", false)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(legend(p, "Send from", false))
                    .child(drum(rack, p, &send.devices, window, cx))
                    .child(note(p, send.device_note)),
            )
            .into_any_element(),
    ]);

    // Knobs: where to, how loud, mute.
    let volume_model = model.clone();
    let volume = Dial::knob("send-volume", "Volume", f32::from(send.volume_percent), ValueRange::new(0.0, 100.0, 1.0))
        .size(56.)
        .value_text(format!("{} %", send.volume_percent))
        .colors(colors)
        .on_change(move |value, _, cx| run_command(&volume_model, Command::SetSendVolume(value / 100.0), cx));
    let mute = key(p, "key-mute", "Mute", hint(&Command::ToggleMute).as_deref(), Some(send.muted), !send.can_mute, window, cx, runner(&model, Command::ToggleMute));
    let receivers = if send.receivers.is_empty() {
        div().flex().flex_col().gap(px(4.)).child(legend(p, "Stream to", true)).child(note(p, "No phone has been seen yet.")).into_any_element()
    } else {
        selector(rack, p, "stream-to", "Stream to", &send.receivers, false)
    };
    children.push(
        div()
            .mt(px(12.))
            .flex()
            .flex_wrap()
            .items_end()
            .gap(px(24.))
            .child(receivers)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .child(div().flex().items_center().gap(px(12.)).child(volume).child(div().font_family(MONO).text_size(px(12.)).child(format!("{} %", send.volume_percent))))
                    .child(div().flex().items_center().gap(px(8.)).child(legend(p, "Volume", true)).child(mute)),
            )
            .when(!send.qualities.is_empty(), |d| d.child(selector(rack, p, "quality", "Quality", &send.qualities, false)))
            .into_any_element(),
    );

    // Levers: automatic mode, media control.
    let mut levers = div().mt(px(12.)).flex().flex_col().gap(px(8.));
    if send.follow_supported {
        let m = model.clone();
        levers = levers.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(LeverSwitch::new("automatic", "Automatic mode", send.follow_on).colors(colors).on_toggle(move |on, _, cx| {
                    run_command(&m, Command::SetFollowOutput(on), cx)
                }))
                .child(legend(p, "Automatic mode", send.follow_on))
                .when_some(send.follow_note.clone(), |d, n| d.child(note(p, n))),
        );
    }
    if let Some(auto) = &send.automatic {
        levers = levers.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(led(p, if auto.output_is_ours { Status::Ok } else { Status::Off }, 8.))
                .child(auto.output_line.clone())
                .when_some(auto.note.clone(), |d, n| d.child(note(p, n)))
                .when(auto.can_resume, |d| {
                    d.child(key(p, "key-resume", "Resume streaming", None, None, false, window, cx, runner(&model, Command::ResumeStreaming)))
                }),
        );
    }
    let m = model.clone();
    levers = levers.child(
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(LeverSwitch::new("media-control", "Phone controls this Mac's player", send.media_control).colors(colors).on_toggle(
                move |on, _, cx| run_command(&m, Command::SetMediaControl(on), cx),
            ))
            .child(legend(p, "Phone controls this Mac's player", send.media_control))
            .when_some(send.media_note.clone(), |d, n| d.child(note(p, n))),
    );
    if let Some(mic) = &send.mic {
        levers = levers.child(
            div()
                .id("mic-line")
                .role(Role::Status)
                .aria_label(SharedString::from(mic.text.clone()))
                .test_support()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(led(p, mic.status, 8.))
                .child(mic.text.clone())
                .when_some(mic.note.clone(), |d, n| d.child(note(p, n))),
        );
        levers = levers.child(rack.mic_meter.clone());
    }
    children.push(levers.into_any_element());

    if !send.stats.is_empty() {
        children.push(
            div()
                .mt(px(12.))
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .children(send.stats.iter().enumerate().map(|(i, s)| parts::segment(p, &format!("send-stat-{i}"), s.label, s.value.clone(), true)))
                .into_any_element(),
        );
    }
    if let Some(problem) = &send.problem {
        children.push(problem_line(p, "send-problem", problem));
    }
    if let Some(error) = &send.save_error {
        children.push(problem_line(p, "send-save-error", error));
    }
    let focus = rack.focus_for(Area::Send).clone();
    parts::unit(p, "unit-send", "TX-192", "Transmitter", p.led_amber, Some(&focus), unit_focused(rack, Area::Send, window), children)
}

fn analyzer(rack: &Rack, f: &Frame, p: &RackPalette) -> AnyElement {
    let mut stats: Vec<AnyElement> =
        f.bar.live.iter().enumerate().map(|(i, s)| parts::segment(p, &format!("live-stat-{i}"), s.label, s.value.clone(), false)).collect();
    if stats.is_empty() {
        stats.push(parts::segment(p, "live-stat-off", "Bitrate", "—", false));
    }
    // The sender does not count lost packets: the readout says so.
    stats.push(parts::segment(p, "live-stat-loss", "Loss", "—", false));
    let children = vec![
        parts::packet_strip(p, f.cells.clone()),
        div().mt(px(4.)).child(note(p, "Packets, last seconds: ▮ audio · ▄ silence · ▁ nothing sent")).into_any_element(),
        div().mt(px(8.)).child(rack_meter(rack, MeterKind::Bars)).into_any_element(),
        div().mt(px(8.)).flex().flex_wrap().gap(px(8.)).children(stats).into_any_element(),
    ];
    parts::unit(p, "unit-analyzer", "SA-64", "Packets · levels", p.led_blue, None, false, children)
}

fn row_unit_body(rack: &Rack, p: &RackPalette, rows: &[&FallbackRow], window: &mut Window, cx: &mut App) -> Vec<AnyElement> {
    rows.iter()
        .map(|r| {
            let keys: Vec<AnyElement> = r
                .actions
                .iter()
                .enumerate()
                .map(|(i, (label, command))| {
                    key(p, &format!("row-{}-{i}", r.id), label.clone(), None, None, false, window, cx, runner(&rack.model, command.clone()))
                })
                .collect();
            div()
                .id(SharedString::from(format!("rack-row-{}", r.id)))
                .role(Role::Group)
                .aria_label(SharedString::from(format!("{}: {}. {}", r.status.label(), r.title, r.detail)))
                .test_support()
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(4.))
                .child(led(p, r.status, 8.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(r.title.clone()))
                        .when(!r.detail.is_empty(), |d| d.child(note(p, r.detail.clone()))),
                )
                .children(keys)
                .into_any_element()
        })
        .collect()
}

fn system(rack: &Rack, f: &Frame, p: &RackPalette, window: &mut Window, cx: &mut App) -> AnyElement {
    let d = &f.driver;
    let mut keys = Vec::new();
    for (i, (label, command)) in d.primary.iter().chain(d.secondary.iter()).enumerate() {
        keys.push(key(p, &format!("driver-{i}"), label.clone(), None, None, f.busy, window, cx, runner(&rack.model, command.clone())));
    }
    let mut children = vec![div()
        .flex()
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    parts::lcd(p)
                        .id("driver-status")
                        .role(Role::Status)
                        .aria_label(SharedString::from(format!("Driver: {}. {}", d.headline, d.detail)))
                        .test_support()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().flex().items_center().gap(px(8.)).child(led(p, d.status, 8.)).child(d.headline.clone()))
                        .when(!d.detail.is_empty(), |x| x.child(div().text_size(px(12.)).text_color(hsla(p.lcd_dim)).child(d.detail.clone()))),
                ),
        )
        .children(keys)
        .into_any_element()];
    let t = tokens(cx);
    children.push(div().mt(px(12.)).child(forms::settings::render(&rack.model, &t, cx)).into_any_element());
    if let Some(bt) = forms::bt_idle::render(&rack.model, &t, cx) {
        children.push(div().mt(px(12.)).child(bt).into_any_element());
    }
    let focus = rack.focus_for(Area::Settings).clone();
    parts::unit(p, "unit-settings", "SYS-1", "System", p.led_off, Some(&focus), unit_focused(rack, Area::Settings, window), children)
}

// ---------------------------------------------------------------- right column

pub(crate) fn right_units(rack: &Rack, f: &Frame, p: &RackPalette, window: &mut Window, cx: &mut App) -> Vec<AnyElement> {
    let mut units = vec![printer(rack, f, p, window, cx)];
    for (area, model, name, tint) in [
        (Area::Receive, "RX-2", "Receiver", p.led_blue),
        (Area::Apps, "MX-5", "App mixer", 0xff5ac8ff),
        (Area::Devices, "BT-4", "Devices", 0x7c9cffff),
        (Area::Network, "NW-1", "Network", p.led_green),
    ] {
        units.push(expansion(rack, f, p, area, model, name, tint, window, cx));
    }
    units
}

fn printer(rack: &Rack, f: &Frame, p: &RackPalette, window: &mut Window, cx: &mut App) -> AnyElement {
    let order = f.feed.order();
    let mut lines: Vec<AnyElement> = Vec::new();
    for id in order.iter().take(RECEIPT_LINES) {
        let Some(e) = f.feed.get(*id) else { continue };
        let mut keys: Vec<AnyElement> = Vec::new();
        if let Some((label, command)) = &e.primary {
            keys.push(key(p, &format!("event-{id}-run"), label.clone(), None, None, false, window, cx, runner(&rack.model, command.clone())));
        }
        if e.status.needs_look() {
            let model = rack.model.clone();
            let event = *id;
            keys.push(key(p, &format!("event-{id}-done"), "Done", None, Some(e.done), false, window, cx, move |_, cx| {
                model.update(cx, |m, cx| m.toggle_done(event, cx))
            }));
        }
        lines.push(
            div()
                .id(SharedString::from(format!("event-{id}")))
                .role(Role::ListItem)
                .aria_label(SharedString::from(format!("{}: {}. {}", e.status.label(), e.label(), e.detail)))
                .test_support()
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(2.))
                .border_b_1()
                .border_color(hsla(0x00000022))
                .when(e.done, |d| d.opacity(0.6))
                .child(div().w(px(88.)).flex_none().font_weight(FontWeight::SEMIBOLD).child(e.status.label().to_uppercase()))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(e.label())
                        .when(!e.detail.is_empty(), |d| d.child(div().text_size(px(11.)).child(e.detail.clone()))),
                )
                .children(keys)
                .into_any_element(),
        );
    }
    if lines.is_empty() {
        lines.push(div().py(px(4.)).child("Nothing yet.").into_any_element());
    }
    let needs = f.feed.needs_look();
    let title = if needs == 0 { "ACTIVITY".to_owned() } else { format!("ACTIVITY · {needs} NEED A LOOK") };
    let mut children = vec![div()
        .id("activity-log")
        .role(Role::List)
        .aria_label(SharedString::from(format!("Activity, {needs} need a look")))
        .test_support()
        .child(parts::receipt(p, &title, lines))
        .into_any_element()];
    let mut feed_keys: Vec<AnyElement> = Vec::new();
    if needs > 0 {
        feed_keys.push(key(p, "key-mark-all-done", "Mark all done", None, None, false, window, cx, runner(&rack.model, Command::MarkAllDone)));
    }
    if f.feed.done_count() > 0 {
        feed_keys.push(key(p, "key-clear-done", "Clear done", None, None, false, window, cx, runner(&rack.model, Command::ClearDone)));
    }
    if !feed_keys.is_empty() {
        children.push(div().mt(px(8.)).flex().justify_end().gap(px(8.)).children(feed_keys).into_any_element());
    }
    let focus = rack.focus_for(Area::Activity).clone();
    parts::unit(p, "unit-activity", "LG-1", "Printer", p.led_amber, Some(&focus), unit_focused(rack, Area::Activity, window), children)
}

#[allow(clippy::too_many_arguments)]
fn expansion(
    rack: &Rack,
    f: &Frame,
    p: &RackPalette,
    area: Area,
    model: &str,
    name: &str,
    tint: u32,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let t = tokens(cx);
    let body: Vec<AnyElement> = match area {
        Area::Receive => vec![rack.listen_form.clone().into_any_element()],
        Area::Network => vec![rack.network_form.clone().into_any_element()],
        Area::Apps => vec![rack.apps_form.clone().into_any_element()],
        Area::Devices => vec![rack.sound_form.clone().into_any_element(), forms::devices::render(&rack.model, &t, cx)],
        _ => {
            let rows = f.rows_in(area);
            vec![div().flex().flex_col().children(row_unit_body(rack, p, &rows, window, cx)).into_any_element()]
        }
    };
    let mut children = vec![note(p, area.subtitle())];
    children.push(div().mt(px(8.)).flex().flex_col().gap(px(12.)).children(body).into_any_element());
    let focus = rack.focus_for(area).clone();
    let id = format!("unit-{}", area.label().to_lowercase());
    parts::unit(p, &id, model, name, tint, Some(&focus), unit_focused(rack, area, window), children)
}

// ---------------------------------------------------------------- meters

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MeterKind {
    Vu,
    Bars,
}

/// A meter in its own view, so the level poll repaints the meter and not
/// the whole rack.
pub(crate) struct MeterView {
    meter: Entity<LevelMeter>,
    kind: MeterKind,
    _observe: Subscription,
}

impl MeterView {
    pub(crate) fn new(meter: Entity<LevelMeter>, kind: MeterKind, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&meter, |_, _, cx| cx.notify());
        Self { meter, kind, _observe: observe }
    }
}

impl Render for MeterView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = RackPalette::new(tokens(cx).dark);
        let level = self.meter.read(cx).vm();
        match self.kind {
            MeterKind::Vu => parts::vu_meter(&p, &level),
            MeterKind::Bars => div()
                .id("level-bars")
                .role(Role::Meter)
                .aria_label(SharedString::from(format!("Level: left {}, right {}", level.left.text, level.right.text)))
                .test_support()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().flex().items_center().gap(px(8.)).child(legend(&p, "L", false)).child(parts::led_bar(&p, &level.left, 24)))
                .child(div().flex().items_center().gap(px(8.)).child(legend(&p, "R", false)).child(parts::led_bar(&p, &level.right, 24)))
                .into_any_element(),
        }
    }
}

fn rack_meter(rack: &Rack, kind: MeterKind) -> AnyElement {
    match kind {
        MeterKind::Vu => rack.vu.clone().into_any_element(),
        MeterKind::Bars => rack.bars.clone().into_any_element(),
    }
}
