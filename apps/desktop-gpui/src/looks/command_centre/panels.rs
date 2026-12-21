//! The Standard look's pages: Activity with lines that open in place, the
//! Stream page in grouped rows, and the areas without a form of their own.

use gpui::{div, prelude::*, px, AnyElement, Context, ElementId, Role, SharedString};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::TestSupportExt as _;

use super::{CommandCentre, Frame};
use crate::core::activity::ActivityEvent;
use crate::core::command::{Area, Command};
use crate::core::fallback::fallback_sections;
use crate::core::keymap::{display, shortcut_for};
use crate::core::status::Status;
use crate::ui::forms::segmented;
use crate::ui::theme::{hsla, Tokens};
use crate::ui::widgets::{banner, fallback_row, run_command, status_glyph};

fn heading(text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    let text: SharedString = text.into();
    div()
        .id(ElementId::Name(format!("heading-{text}").into()))
        .role(Role::Heading)
        .pt(px(14.))
        .pb(px(6.))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(hsla(t.muted_text))
        .child(text.to_uppercase())
        .into_any_element()
}

fn muted(text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    div().text_size(px(12.)).text_color(hsla(t.muted_text)).child(text.into()).into_any_element()
}

/// A titled group of rows on one rounded surface, a line between rows: the
/// Standard look's form layout (System Settings' grouped rows).
pub(crate) fn group(id: &str, title: Option<&str>, rows: Vec<AnyElement>, t: &Tokens) -> AnyElement {
    let n = rows.len();
    div()
        .id(ElementId::Name(id.to_owned().into()))
        .role(Role::Group)
        .aria_label(SharedString::from(title.unwrap_or(id).to_owned()))
        .test_support()
        .flex()
        .flex_col()
        .gap(px(6.))
        .when_some(title, |d, title| {
            d.child(div().pl(px(12.)).text_size(px(12.)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(hsla(t.muted_text)).child(title.to_owned()))
        })
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(px(10.))
                .border_1()
                .border_color(hsla(t.line))
                .bg(hsla(t.surface))
                .children(rows.into_iter().enumerate().map(|(i, row)| {
                    div().px(px(14.)).py(px(10.)).when(i + 1 < n, |d| d.border_b_1().border_color(hsla(t.line))).child(row)
                })),
        )
        .into_any_element()
}

/// A row: its name on the left, its control on the right.
pub(crate) fn labelled(label: impl IntoElement, control: impl IntoElement) -> AnyElement {
    div().flex().items_center().gap(px(12.)).child(div().flex_1().min_w_0().child(label)).child(control).into_any_element()
}

fn event_label(event: &ActivityEvent) -> SharedString {
    let done = if event.done { " (done)" } else { "" };
    format!("{}: {}{done}", event.status.label(), event.label()).into()
}

impl CommandCentre {
    pub(crate) fn main_panel(&self, f: &Frame, list_focused: bool, cx: &mut Context<Self>) -> AnyElement {
        if !f.loaded {
            return div().p(px(16.)).child(muted("Reading the state…", &f.t)).into_any_element();
        }
        match self.area {
            Area::Activity => self.activity_list(f, list_focused, cx),
            Area::Send => self.send_panel(f, list_focused, cx),
            Area::Receive | Area::Network => self.form_panel(self.area),
            other => match self.area_panel(other, f, cx) {
                Some(panel) => panel,
                None => self.later_panel(other, f, cx),
            },
        }
    }

    fn activity_list(&self, f: &Frame, list_focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let visible = self.visible_events(&f.feed);
        let mut children: Vec<AnyElement> = Vec::new();
        children.push(
            div()
                .flex()
                .items_center()
                .px(px(14.))
                .pt(px(10.))
                .child(div().flex_1().min_w_0().child(muted(f.feed.summary(), t)))
                .child(self.command_button("mark-all-done", "Mark all done", Command::MarkAllDone).ghost())
                .when(f.feed.done_count() > 0, |row| row.child(self.command_button("clear-done", "Clear done", Command::ClearDone).ghost()))
                .into_any_element(),
        );
        if visible.is_empty() {
            let keys = shortcut_for(&Command::ToggleSending).map(display).unwrap_or_default();
            let text = if f.feed.events().is_empty() {
                crate::core::activity::empty_hint(f.send.sending, &keys)
            } else {
                "No line matches the filter.".to_owned()
            };
            children.push(div().p(px(16.)).child(muted(text, t)).into_any_element());
        }
        for (status, events) in f.feed.grouped() {
            let events: Vec<_> = events.into_iter().filter(|e| visible.contains(&e.id)).collect();
            if events.is_empty() {
                continue;
            }
            children.push(div().px(px(14.)).child(heading(format!("{} · {}", status.group_label(), events.len()), t)).into_any_element());
            for event in events {
                children.push(self.event_row(event, f, list_focused, cx));
            }
        }
        div().id("activity").role(Role::List).aria_label("Activity").test_support().flex().flex_col().children(children).into_any_element()
    }

    fn event_row(&self, event: &ActivityEvent, f: &Frame, list_focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let id = event.id;
        let selected = self.selected_event == Some(id);
        // The selected line is open (Space closes and opens it again).
        let peek = selected && !self.collapsed;
        div()
            .id(ElementId::Name(format!("event-{id}").into()))
            .role(Role::ListItem)
            .aria_label(event_label(event))
            .aria_selected(selected)
            .test_support()
            .flex()
            .flex_col()
            .mx(px(8.))
            .px(px(8.))
            .py(px(7.))
            .rounded(px(6.))
            .when(selected, |d| d.bg(hsla(t.selection)))
            .when(selected && list_focused, |d| d.border_1().border_color(hsla(t.focus)))
            .hover(|d| d.bg(hsla(t.hover)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.selected_event = Some(id);
                this.collapsed = false;
                this.area = Area::Activity;
                window.focus(&this.list_focus, cx);
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(status_glyph(event.status, t, 13.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(event.done, |d| d.text_color(hsla(t.muted_text)).line_through())
                            .child(event.label()),
                    )
                    .child(muted(event.area.label(), t)),
            )
            .when(peek, |d| {
                d.child(
                    div()
                        .pl(px(23.))
                        .pt(px(4.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(muted(event.detail.clone(), t))
                        .child(self.event_actions(event, "peek")),
                )
            })
            .into_any_element()
    }

    fn event_actions(&self, event: &ActivityEvent, prefix: &str) -> AnyElement {
        let mut row = div().flex().gap(px(6.));
        if let Some((label, command)) = &event.primary {
            row = row.child(self.command_button(&format!("{prefix}-primary-{}", event.id), format!("{label}  ↩"), command.clone()).primary());
        }
        if let Some((label, command)) = &event.secondary {
            row = row.child(self.command_button(&format!("{prefix}-secondary-{}", event.id), format!("{label}  ⌥↩"), command.clone()).ghost());
        }
        let model = self.model.clone();
        let id = event.id;
        row.child(
            gpui_kit::component::button::Button::new(ElementId::Name(format!("{prefix}-done-{id}").into()))
                .label(if event.done { "Not done  E" } else { "Mark done  E" })
                .ghost()
                .on_click(move |_, _, cx| model.update(cx, |m, cx| m.toggle_done(id, cx))),
        )
        .into_any_element()
    }

    fn route_card(&self, f: &Frame) -> AnyElement {
        let t = &f.t;
        let route = &f.route;
        let tile = |id: &'static str, icon: &'static [u8], name: &str, detail: &str, active: bool, area| {
            let model = self.model.clone();
            let ink = if active { t.on_accent } else { t.text };
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(SharedString::from(format!("{name}: {detail}")))
                .test_support()
                .flex_1().min_w_0().flex().flex_col().items_center()
                .gap(px(6.)).py(px(18.)).px(px(6.)).rounded(px(12.))
                .bg(hsla(if active { t.accent } else { t.surface }))
                .border_1().border_color(hsla(t.line))
                .hover(|d| d.border_color(hsla(t.focus)))
                .on_click(move |_, _, cx| run_command(&model, Command::Navigate(area), cx))
                .child(gpui_kit::component::Icon::default().data(icon).size(px(30.)).text_color(hsla(if active { ink } else { t.accent_text })))
                .child(div().text_size(px(15.)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(hsla(ink)).child(name.to_owned()))
                .child(div().text_size(px(12.)).text_color(hsla(if active { ink } else { t.muted_text })).child(detail.to_owned()))
        };
        let (source, detail, area) = if f.send.sending {
            ("Stream source", &route.source, Area::Send)
        } else {
            ("Apps", &route.activity, Area::Apps)
        };
        div()
            .id("audio-route").role(Role::Group).aria_label("Audio route").test_support()
            .flex().items_center().gap(px(8.)).p(px(16.)).rounded(px(16.)).bg(hsla(t.selection))
            .child(tile("route-source", super::area_icon(area), source, detail, false, area))
            .child(muted(if f.send.sending { "·" } else { "→" }, t))
            .child(tile("route-mac", include_bytes!("../../../assets/icons/computer.svg"), "This Mac", &route.output, route.local, Area::Devices))
            .child(muted(if route.connected { "→" } else { "···" }, t))
            .child(tile("route-phone", include_bytes!("../../../assets/icons/phone.svg"), "Receiver", &route.receiver, route.connected, Area::Network))
            .into_any_element()
    }

    fn send_panel(&self, f: &Frame, list_focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let send = &f.send;
        let mut col = div().flex().flex_col().gap(px(18.)).px(px(20.)).py(px(22.));
        col = col.child(self.route_card(f));
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .p(px(14.))
                .rounded(px(10.))
                .border_1()
                .border_color(hsla(t.line))
                .bg(hsla(t.surface))
                .child(status_glyph(send.status, t, 18.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .id("send-headline")
                                .role(Role::Status)
                                .aria_label(SharedString::from(send.headline.clone()))
                                .test_support()
                                .text_size(px(15.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(send.headline.clone()),
                        )
                        .child(muted(send.detail.clone(), t)),
                ),
            // The toggle is not repeated here: the title bar always has it.
        );
        if let Some(auto) = &send.automatic {
            let mut card = div()
                .id("automatic")
                .role(Role::Group)
                .aria_label(SharedString::from(format!("Start by itself. {}", auto.output_line)))
                .test_support()
                .flex()
                .items_center()
                .gap(px(10.))
                .p(px(12.))
                .rounded(px(8.))
                .border_1()
                .border_color(hsla(t.line))
                .child(status_glyph(if auto.output_is_ours { Status::Ok } else { Status::Off }, t, 13.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(auto.output_line.clone())
                        .children(auto.note.clone().map(|n| muted(n, t))),
                );
            if auto.can_resume {
                card = card.child(self.command_button("resume", "Resume streaming to iPhone", Command::ResumeStreaming).primary());
            }
            col = col.child(card);
        }
        if let Some(permission) = &f.permission {
            col = col.child(crate::ui::forms::permission::permission_banner(permission, &self.model, t));
        }
        col = col.children(crate::ui::forms::now_playing::render(&self.model, t, cx));
        if let Some(note) = &send.follow_note {
            col = col.child(banner("follow-note", Status::Attention, "Start by itself cannot run", note.clone(), t));
        }
        if let Some(problem) = &send.problem {
            col = col.child(banner("send-problem", Status::Problem, problem.clone(), "It resumes when the phone answers: same Wi-Fi or Tailscale.", t));
        }
        if let Some(error) = &send.save_error {
            col = col.child(banner("save-error", Status::Attention, "Settings were not saved", error.clone(), t));
        }
        // Without the driver nothing reaches the phone: that one stays here.
        // An update waits in Activity and Settings.
        if f.driver.status == Status::Problem {
            col = col.child(self.driver_card(f));
        }
        if f.route.has_output {
            let volume = self.sound_form.read(cx).volume_control(f.route.volume_percent, t);
            col = col.child(group("local-controls", Some("This Mac"), vec![
                labelled(f.route.output.clone(), self.command_button("change-output", "Devices", Command::Navigate(Area::Devices)).ghost()),
                labelled("Mac volume", div().w(px(250.)).child(volume)),
            ], t));
        }
        col = col.child(self.where_it_goes(f));
        col = col.child(self.what_is_sent(f, list_focused, cx));
        col = col.children(self.stream_details_group(f, cx));
        col = col.child(self.recent(f));
        col.into_any_element()
    }

    /// Where to and how loud.
    fn where_it_goes(&self, f: &Frame) -> AnyElement {
        let t = &f.t;
        let send = &f.send;
        let mute_keys = shortcut_for(&Command::ToggleMute).map(display).unwrap_or_default();
        let mut rows = Vec::new();
        if !send.receivers.is_empty() {
            rows.push(labelled("Stream to", segmented(&self.model, "receiver", "Stream to", &send.receivers)));
        }
        rows.push(labelled(
            "Stream volume",
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(div().w(px(200.)).child(Slider::new(&self.volume).accessibility_label("Send volume")))
                .child(div().w(px(40.)).text_color(hsla(t.muted_text)).child(format!("{} %", send.volume_percent)))
                .child(
                    self.command_button("mute", if send.muted { "Unmute" } else { "Mute" }, Command::ToggleMute)
                        .ghost()
                        .toggled(send.muted)
                        .disabled(!send.can_mute)
                        .accessibility_label(SharedString::from(format!("{} ({mute_keys})", if send.muted { "Unmute" } else { "Mute" }))),
                ),
        ));
        group("where-it-goes", Some("Streaming"), rows, t)
    }

    /// What is sent: the input, Start by itself, the phone's mic.
    fn what_is_sent(&self, f: &Frame, list_focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let send = &f.send;
        let output_start = send.output_start;
        let has_outputs = output_start < send.devices.len();
        let devices = send.devices.iter().enumerate().flat_map(|(i, option)| {
            let command = option.command.clone();
            let keyboard = self.selected_device == Some(i);
            let row = div()
                .id(ElementId::Name(format!("device-{i}").into()))
                .role(Role::RadioButton)
                .aria_label(SharedString::from(option.label.clone()))
                .aria_selected(option.selected)
                .test_support()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(8.))
                .py(px(6.))
                .rounded(px(6.))
                .when(option.selected, |d| d.bg(hsla(t.selection)))
                .when(keyboard && list_focused, |d| d.border_1().border_color(hsla(t.focus)))
                .hover(|d| d.bg(hsla(t.hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected_device = Some(i);
                    run_command(&this.model, command.clone(), cx);
                }))
                .child(div().w(px(14.)).text_color(hsla(t.accent_text)).child(if option.selected { "●" } else { "○" }))
                .child(div().flex_1().min_w_0().child(option.label.clone()))
                .children(option.note.map(|n| muted(n, t)));
            let group = match i {
                0 => Some(("devices-inputs", "Inputs")),
                i if i == output_start && has_outputs => Some(("devices-outputs", "Outputs (what the Mac plays)")),
                _ => None,
            };
            let group = group.map(|(id, text)| {
                div().id(id).role(Role::Heading).aria_label(text).test_support().pt(px(4.)).child(muted(text, t)).into_any_element()
            });
            group.into_iter().chain([row.into_any_element()])
        });
        let mut rows = vec![div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child("Send from")
            .when(f.route.input, |d| d.child(muted("An input is selected. Only that input will be sent, even when music plays on this Mac.", t)))
            .child(div().id("devices").role(Role::RadioGroup).aria_label("Send from").flex().flex_col().children(devices))
            .into_any_element()];
        if send.follow_supported {
            let model = self.model.clone();
            rows.push(labelled(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child("Start by itself")
                    .child(muted("Sends while the Mac's output is iPhone (Mac Audio Bridge).", t)),
                Switch::new("follow-switch")
                    .checked(send.follow_on)
                    .accessibility_label("Start by itself: send while the Mac's output is iPhone (Mac Audio Bridge)")
                    .on_click(move |checked, _, cx| run_command(&model, Command::SetFollowOutput(*checked), cx)),
            ));
        }
        if let Some(mic) = &send.mic {
            let label = match &mic.note {
                Some(note) => format!("{}. {note}", mic.text),
                None => mic.text.clone(),
            };
            rows.push(
                div()
                    .id("mic")
                    .role(Role::Status)
                    .aria_label(SharedString::from(label))
                    .test_support()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child("Talk through iPhone")
                    .child(div().flex().items_center().gap(px(8.)).child(status_glyph(mic.status, t, 11.)).child(mic.text.clone()))
                    .children(mic.note.clone().map(|n| muted(n, t)))
                    .child(self.mic_meter.clone())
                    .into_any_element(),
            );
        }
        group("what-is-sent", Some("What is sent"), rows, t)
    }

    /// The link's numbers, behind Details (⌘I): for a closer look while
    /// sending. Nothing to show while stopped.
    fn stream_details_group(&self, f: &Frame, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = &f.t;
        let send = &f.send;
        if send.stats.is_empty() {
            return None;
        }
        let open = self.stream_details;
        let keys = shortcut_for(&Command::ToggleDetails).map(display).unwrap_or_default();
        let mut rows = vec![div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(div().flex_1().child("Details"))
            .child(muted(keys, t))
            .child(
                gpui_kit::component::button::Button::new("stream-details")
                    .label(if open { "Hide details" } else { "Show details" })
                    .ghost()
                    .small()
                    .toggled(open)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.stream_details = !this.stream_details;
                        cx.notify();
                    })),
            )
            .into_any_element()];
        if open {
            let mut stats: Vec<AnyElement> = send
                .stats
                .iter()
                .map(|s| div().flex().py(px(2.)).child(div().w(px(110.)).child(muted(s.label, t))).child(s.value.clone()).into_any_element())
                .collect();
            stats.extend(f.bar.items.iter().filter(|i| i.label == "Path").map(|i| {
                div().flex().py(px(2.)).child(div().w(px(110.)).child(muted("Path", t))).child(i.value.clone()).into_any_element()
            }));
            rows.push(div().id("stream-stats").role(Role::Group).aria_label("Link").test_support().flex().flex_col().children(stats).into_any_element());
        }
        Some(group("stream-details-group", None, rows, t))
    }

    /// The two newest Activity lines, and the way to the rest.
    fn recent(&self, f: &Frame) -> AnyElement {
        let t = &f.t;
        // `events()` is newest first; `order()` would put the worst first.
        let mut rows: Vec<AnyElement> = f
            .feed
            .events()
            .iter()
            .take(2)
            .enumerate()
            .map(|(i, e)| {
                div()
                    .id(ElementId::Name(format!("recent-{i}").into()))
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(e.label()))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(status_glyph(e.status, t, 11.))
                    .child(div().flex_1().min_w_0().truncate().child(e.label()))
                    .child(muted(e.area.label(), t))
                    .into_any_element()
            })
            .collect();
        if rows.is_empty() {
            rows.push(muted("Nothing yet.", t));
        }
        rows.push(
            div()
                .flex()
                .child(div().flex_1())
                .child(self.command_button("recent-all", "All activity", Command::Navigate(Area::Activity)).ghost())
                .into_any_element(),
        );
        group("recent", Some("Recent"), rows, t)
    }

    pub(crate) fn driver_card(&self, f: &Frame) -> AnyElement {
        let t = &f.t;
        let d = &f.driver;
        let mut actions = div().flex().gap(px(6.));
        if let Some((label, command)) = &d.primary {
            actions = actions.child(self.command_button("driver-primary", label.clone(), command.clone()).primary());
        }
        if let Some((label, command)) = &d.secondary {
            actions = actions.child(self.command_button("driver-secondary", label.clone(), command.clone()).ghost());
        }
        div()
            .id("driver-card")
            .role(Role::Group)
            .aria_label(SharedString::from(format!("{}: {}", d.status.label(), d.headline)))
            .test_support()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(12.))
            .rounded(px(8.))
            .border_1()
            .border_color(hsla(t.line))
            .bg(hsla(t.surface))
            .child(div().flex().items_center().gap(px(8.)).child(status_glyph(d.status, t, 13.)).child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(d.headline.clone())))
            .when(!d.detail.is_empty(), |c| c.child(muted(d.detail.clone(), t)))
            .child(actions)
            .into_any_element()
    }

    fn later_panel(&self, area: Area, f: &Frame, cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let m = self.model.read(cx);
        let rows: Vec<_> = fallback_sections(m.snapshot(), m.feed())
            .into_iter()
            .flat_map(|s| s.rows)
            .filter(|r| r.area == area && !r.id.starts_with("later-") && !r.id.starts_with("event-"))
            .collect();
        let keys = shortcut_for(&Command::OpenPalette).map(display).unwrap_or_default();
        div()
            .id(ElementId::Name(format!("area-{}", area.label().to_lowercase()).into()))
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(16.))
            .child(div().text_size(px(15.)).font_weight(gpui::FontWeight::SEMIBOLD).child(area.label()))
            .child(muted(area.subtitle(), t))
            .when(!area.available(), |d| {
                d.child(banner(
                    "later-banner",
                    Status::Info,
                    "Coming to this window in a later update",
                    format!("The Audio Suite tray app has it meanwhile. Everything this window can do is in the palette ({keys})."),
                    t,
                ))
            })
            .children(rows.iter().map(|row| fallback_row(row, &self.model, t, false)))
            .into_any_element()
    }
}
