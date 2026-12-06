//! The command centre's list and inspector, per area.

use gpui::{div, prelude::*, px, AnyElement, Context, ElementId, Role, SharedString};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::Disableable as _;
use gpui_kit::TestSupportExt as _;

use super::{CommandCentre, Frame, INSPECTOR_WIDTH};
use crate::core::activity::ActivityEvent;
use crate::core::command::{Area, Command};
use crate::core::fallback::fallback_sections;
use crate::core::keymap::{display, shortcut_for};
use crate::core::status::Status;
use crate::ui::forms::segmented;
use crate::ui::theme::{hsla, Tokens};
use crate::ui::widgets::{banner, fallback_row, kbd, run_command, status_glyph};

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

    pub(crate) fn inspector_panel(&self, f: &Frame, cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let body = match self.area {
            Area::Send => self.send_inspector(f, cx),
            _ => match self.selected_event.and_then(|id| f.feed.get(id)) {
                Some(event) => self.event_inspector(event, f),
                None => self.summary(f),
            },
        };
        div()
            .id("inspector")
            .role(Role::Complementary)
            .aria_label("Inspector")
            .test_support()
            .w(px(INSPECTOR_WIDTH))
            .flex_none()
            .flex()
            .flex_col()
            .bg(hsla(t.inspector))
            .border_l_1()
            .border_color(hsla(t.line))
            .child(div().id("inspector-scroll").flex_1().overflow_y_scroll().px(px(16.)).pb(px(12.)).child(body))
            .child(
                div()
                    .px(px(16.))
                    .py(px(6.))
                    .border_t_1()
                    .border_color(hsla(t.line))
                    .text_size(px(11.))
                    .text_color(hsla(t.muted_text))
                    .child("↩ primary · ⌥↩ secondary · All actions ⌘K"),
            )
            .into_any_element()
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
        let peek = selected && self.peek;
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

    fn event_inspector(&self, event: &ActivityEvent, f: &Frame) -> AnyElement {
        let t = &f.t;
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(heading(event.area.label(), t))
            .child(div().flex().items_center().gap(px(8.)).child(status_glyph(event.status, t, 14.)).child(muted(event.status.label(), t)))
            .child(
                div()
                    .id("inspector-title")
                    .role(Role::Heading)
                    .aria_label(SharedString::from(event.label()))
                    .test_support()
                    .text_size(px(15.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(event.label()),
            )
            .child(div().child(event.detail.clone()))
            .child(self.event_actions(event, "inspector"))
            .into_any_element()
    }

    fn summary(&self, f: &Frame) -> AnyElement {
        let t = &f.t;
        let counts = Status::ALL.into_iter().filter(|s| f.feed.open_count(*s) > 0).map(|status| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(status_glyph(status, t, 12.))
                .child(div().flex_1().child(status.group_label()))
                .child(div().child(f.feed.open_count(status).to_string()))
        });
        div()
            .id("summary")
            .role(Role::Group)
            .aria_label("Summary")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(heading("Summary", t))
            .children(counts)
            .when(f.feed.events().iter().all(|e| e.done), |d| d.child(muted("Nothing open.", t)))
            .child(heading("Live stats", t))
            .children(f.send.stats.iter().map(|s| div().flex().child(div().w(px(90.)).child(muted(s.label, t))).child(s.value.clone())))
            .when(f.send.stats.is_empty(), |d| d.child(muted("Shows while sending.", t)))
            .child(heading("Now", t))
            .child(div().flex().items_center().gap(px(8.)).child(status_glyph(f.send.status, t, 12.)).child(f.send.headline.clone()))
            .into_any_element()
    }

    fn send_panel(&self, f: &Frame, list_focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let send = &f.send;
        let mut col = div().flex().flex_col().gap(px(10.)).p(px(16.));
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
                )
                // The toggle is not repeated here: the title bar always has
                // it (with its key), and a long label ("Switch back to ...")
                // does not fit beside the headline.
        );
        if let Some(auto) = &send.automatic {
            let mut card = div()
                .id("automatic")
                .role(Role::Group)
                .aria_label(SharedString::from(format!("Automatic streaming. {}", auto.output_line)))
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
                        .child(muted(auto.note.clone().unwrap_or_else(|| "Streams while the Mac's output is iPhone (Mac Audio Bridge).".into()), t)),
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
            col = col.child(banner("follow-note", Status::Attention, "Automatic streaming is not running", note.clone(), t));
        }
        if let Some(problem) = &send.problem {
            col = col.child(banner("send-problem", Status::Problem, problem.clone(), "Audio Suite keeps the stream ready and resumes when the phone answers. Check that the phone is on the same Wi-Fi or on Tailscale.", t));
        }
        if let Some(error) = &send.save_error {
            col = col.child(banner("save-error", Status::Attention, "Settings were not saved", error.clone(), t));
        }
        if f.driver.status != Status::Ok && f.driver.status != Status::Off {
            col = col.child(self.driver_card(f));
        }
        col = col.child(heading("Send from", t));
        col = col.child(muted("What the phone hears. It does not change the Mac's output or input: pick those in Devices.", t));
        if send.automatic.is_some() {
            col = col.child(muted("Automatic streaming captures iPhone (Mac Audio Bridge). Picking another source turns it off and streams that source.", t));
        }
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
                .px(px(10.))
                .py(px(7.))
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
                div().id(id).role(Role::Heading).aria_label(text).test_support().pt(px(6.)).child(muted(text, t)).into_any_element()
            });
            group.into_iter().chain([row.into_any_element()])
        });
        col.child(div().id("devices").role(Role::RadioGroup).aria_label("Send from").flex().flex_col().children(devices))
            .child(muted(send.device_note, t))
            .into_any_element()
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

    fn send_inspector(&self, f: &Frame, _cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let send = &f.send;
        let mute_keys = shortcut_for(&Command::ToggleMute).map(display).unwrap_or_default();
        let model = self.model.clone();
        let media = send.media_control;
        let stats_log = send.stats_log;
        let model_stats = self.model.clone();
        div()
            .flex()
            .flex_col()
            .child(heading("Stream to", t))
            .child(segmented(&self.model, "receiver", "Stream to", &send.receivers))
            .child(heading("Quality", t))
            .child(segmented(&self.model, "quality", "Quality", &send.qualities))
            .child(heading("Volume", t))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().flex_1().child(Slider::new(&self.volume).accessibility_label("Send volume")))
                    .child(div().w(px(40.)).child(format!("{} %", send.volume_percent))),
            )
            .child(
                div().flex().items_center().gap(px(8.)).pt(px(6.)).child(
                    self.command_button("mute", if send.muted { "Unmute" } else { "Mute" }, Command::ToggleMute)
                        .ghost()
                        .toggled(send.muted)
                        .disabled(!send.can_mute),
                )
                .child(kbd(mute_keys, t))
                .when(!send.can_mute, |d| d.child(muted("While sending", t))),
            )
            .when(send.follow_supported, |d| {
                let model = self.model.clone();
                d.child(heading("Automatic streaming", t)).child(
                    Switch::new("follow-switch")
                        .checked(send.follow_on)
                        .label("Stream when the output is iPhone")
                        .accessibility_label("Stream automatically when the Mac's output is iPhone (Mac Audio Bridge)")
                        .on_click(move |checked, _, cx| run_command(&model, Command::SetFollowOutput(*checked), cx)),
                )
            })
            .child(heading("Media control", t))
            .child(
                Switch::new("media-switch")
                    .checked(media)
                    .label("The phone controls this Mac's player")
                    .accessibility_label("The phone controls this Mac's player")
                    .on_click(move |checked, _, cx| run_command(&model, Command::SetMediaControl(*checked), cx)),
            )
            .children(send.media_note.clone().map(|n| muted(n, t)))
            .child(heading("Stats log", t))
            .child(
                Switch::new("stats-log-switch")
                    .checked(stats_log)
                    .label("Write the stream's stats log")
                    .accessibility_label("Write the stream's stats log (from the next start)")
                    .on_click(move |checked, _, cx| run_command(&model_stats, Command::SetStatsLog(*checked), cx)),
            )
            .child(muted(crate::core::view_model::STATS_LOG_HINT, t))
            .child(heading("Link", t))
            .children(send.stats.iter().map(|s| div().flex().py(px(2.)).child(div().w(px(90.)).child(muted(s.label, t))).child(s.value.clone())))
            .when(send.stats.is_empty(), |d| d.child(muted("Shows while sending.", t)))
            .child(heading("Talk through iPhone", t))
            .child(match &send.mic {
                Some(mic) => {
                    let label = match &mic.note {
                        Some(note) => format!("{}. {note}", mic.text),
                        None => mic.text.clone(),
                    };
                    div()
                        .id("mic")
                        .role(Role::Status)
                        .aria_label(SharedString::from(label))
                        .test_support()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().flex().items_center().gap(px(8.)).child(status_glyph(mic.status, t, 11.)).child(mic.text.clone()))
                        .children(mic.note.clone().map(|n| muted(n, t)))
                        .child(self.mic_meter.clone())
                        .into_any_element()
                }
                None => muted("Shows while sending: the phone's mic reaches calls on this Mac as \"iPhone Mic\".", t),
            })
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
