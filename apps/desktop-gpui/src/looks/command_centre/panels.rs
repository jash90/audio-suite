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
            d.child(
                div().pl(px(12.)).text_size(px(12.)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(hsla(t.muted_text)).child(title.to_owned()),
            )
        })
        .child(
            div().flex().flex_col().rounded(px(10.)).border_1().border_color(hsla(t.line)).bg(hsla(t.surface)).children(
                rows.into_iter()
                    .enumerate()
                    .map(|(i, row)| div().px(px(14.)).py(px(10.)).when(i + 1 < n, |d| d.border_b_1().border_color(hsla(t.line))).child(row)),
            ),
        )
        .into_any_element()
}

/// A row: its name on the left, its control on the right.
pub(crate) fn labelled(label: impl IntoElement, control: impl IntoElement) -> AnyElement {
    div().flex().items_center().gap(px(12.)).child(div().flex_1().min_w_0().child(label)).child(control).into_any_element()
}

fn route_group(id: &'static str, title: &'static str, rows: Vec<AnyElement>, t: &Tokens, wide: bool) -> AnyElement {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(title)
        .test_support()
        .flex()
        .flex_col()
        .min_w_0()
        .when(wide, |d| d.flex_1())
        .rounded(px(16.))
        .border_1()
        .border_color(hsla(t.line))
        .bg(hsla(t.surface))
        .px(px(23.))
        .child(div().pt(px(18.)).pb(px(14.)).text_size(px(18.)).font_weight(gpui::FontWeight::BOLD).child(title))
        .children(rows.into_iter().map(|row| {
            div()
                .border_t_1()
                .border_color(hsla(t.line))
                .min_h(px(64.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .py(px(16.))
                .flex()
                .flex_col()
                .justify_center()
                .child(row)
        }))
        .into_any_element()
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
        let body = match self.area {
            Area::Activity => self.activity_list(f, list_focused, cx),
            Area::Send => self.send_panel(f, list_focused, cx),
            Area::Receive | Area::Network => self.form_panel(self.area),
            other => match self.area_panel(other, f, cx) {
                Some(panel) => panel,
                None => self.later_panel(other, f, cx),
            },
        };
        let subtitle = match self.area {
            Area::Send => return body,
            Area::Receive => "Odtwarzaj na tym komputerze dźwięk z innego Maca.",
            Area::Apps => "Dostosuj głośność i korekcję dla każdej aplikacji.",
            Area::Devices => "Zarządzaj dźwiękiem macOS i połączeniami Bluetooth.",
            Area::Network => "Wybierz sposób połączenia z odbiornikiem.",
            Area::Activity => "Zmiany urządzeń, połączeń i odtwarzania.",
            Area::Settings => "Dostosuj zachowanie Audio Suite na tym Macu.",
        };
        div()
            .px(px(if f.wide { 54. } else { 20. }))
            .py(px(30.))
            .child(
                div()
                    .id("title")
                    .role(Role::Heading)
                    .aria_label(self.area.label())
                    .test_support()
                    .text_size(px(38.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(super::page_name(self.area)),
            )
            .child(div().text_size(px(15.)).text_color(hsla(f.t.muted_text)).pb(px(28.)).child(subtitle))
            .child(
                div()
                    .rounded(px(16.))
                    .overflow_hidden()
                    .bg(hsla(f.t.surface))
                    .border_1()
                    .border_color(hsla(f.t.line))
                    .when(self.area == Area::Receive, |d| d.child(self.route_card(f, cx)))
                    .child(body),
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

    fn route_card(&self, f: &Frame, cx: &Context<Self>) -> AnyElement {
        let t = f.t;
        let r = &f.route;
        let tile = |id: &'static str, icon: &'static [u8], name: &str, detail: &str, active: bool, area| {
            let model = self.model.clone();
            let ink = if active { 0xffffffff } else { t.text };
            let accessible = if area == Area::Devices { "This Mac" } else { name };
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(SharedString::from(format!("{accessible}: {detail}")))
                .test_support()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .h(px(166.))
                .px(px(8.))
                .rounded(px(16.))
                .bg(hsla(if active { 0x354fe1ff } else { t.surface }))
                .border_1()
                .border_color(hsla(t.line))
                .cursor_pointer()
                .hover(|d| d.border_color(hsla(t.focus)))
                .on_click(move |_, _, cx| run_command(&model, Command::Navigate(area), cx))
                .child(super::Icon::default().data(icon).size(px(38.)).text_color(hsla(if active { ink } else { t.accent })))
                .child(
                    div().max_w_full().truncate().text_size(px(16.)).font_weight(gpui::FontWeight::BOLD).text_color(hsla(ink)).child(name.to_owned()),
                )
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(px(13.))
                        .text_color(hsla(if active { ink } else { t.muted_text }))
                        .child(detail.to_owned()),
                )
        };
        let apps = crate::core::apps_area::apps_vm(self.model.read(cx).snapshot());
        let playing = apps.apps.iter().find(|a| a.playing);
        let input = f.send.sending && r.input;
        let (source, detail, area) = if input {
            ("Wejście", r.source.as_str(), Area::Send)
        } else if let Some(app) = playing {
            (app.name.as_str(), if app.muted { "Wyciszono" } else { "Odtwarzanie" }, Area::Apps)
        } else {
            ("Aplikacje", if apps.notice.is_some() || !apps.supported { "Brak danych" } else { "Brak odtwarzania" }, Area::Apps)
        };
        let wire = |connected: bool, signal: bool| {
            let color = if connected { t.accent } else { 0x9badcfff };
            gpui::canvas(
                |_, _, _| (),
                move |b, _, window, _| {
                    use crate::ui::draw::paint::stroke;
                    let x = f32::from(b.origin.x);
                    let y = f32::from(b.center().y);
                    let end = x + f32::from(b.size.width);
                    let mid = (x + end) / 2.;
                    let mut line = |a, b| stroke(window, &[a, b], 1.8, false, hsla(color));
                    if signal {
                        line((x, y), (mid - 23., y));
                        for (i, h) in [3., 4., 6., 2., 4., 2., 5.].into_iter().enumerate() {
                            let at = mid - 18. + 6. * i as f32;
                            line((at, y - h), (at, y + h));
                        }
                        line((mid + 23., y), (end, y));
                    } else if connected {
                        line((x, y), (end, y));
                    } else {
                        for i in (0..(end - x) as usize).step_by(10) {
                            let at = x + i as f32;
                            line((at, y), ((at + 5.).min(end), y));
                        }
                    }
                    line((end - 7., y - 7.), (end, y));
                    line((end - 7., y + 7.), (end, y));
                },
            )
            .w(gpui::relative(if f.wide { 0.13 } else { 0.09 }))
            .h(px(24.))
        };
        let active = input || playing.is_some_and(|a| !a.muted && a.volume_percent > 0);
        let map = div()
            .relative()
            .flex()
            .items_center()
            .px(gpui::relative(if f.wide { 0.04 } else { 0.02 }))
            .h(px(230.))
            .bg(hsla(if t.dark { t.selection } else { 0xedf1ffff }))
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    move |b, _, window, _| {
                        for x in (6..f32::from(b.size.width) as usize).step_by(14) {
                            for y in (6..f32::from(b.size.height) as usize).step_by(14) {
                                let at = b.origin + gpui::point(px(x as f32), px(y as f32));
                                window.paint_quad(gpui::fill(gpui::Bounds { origin: at, size: gpui::size(px(2.), px(2.)) }, hsla(0x829aff55)));
                            }
                        }
                    },
                )
                .absolute()
                .size_full(),
            );
        if self.area == Area::Receive {
            let vm = crate::core::listen::listen_vm(self.model.read(cx).snapshot());
            let current = vm.macs.iter().find(|m| m.current);
            let name = current.map_or("Inny Mac", |m| m.name.as_str());
            let connected = vm.status == Status::Ok;
            let state = if connected {
                "Nadaje"
            } else if vm.running {
                "Łączenie"
            } else {
                "Wybierz komputer z listy"
            };
            return map
                .child(tile("receive-source", super::area_icon(Area::Devices), name, state, connected, Area::Network))
                .child(wire(connected, connected && vm.volume_percent > 0))
                .child(tile("receive-output", super::area_icon(Area::Receive), "Ten Mac", &r.output, true, Area::Devices))
                .into_any_element();
        }
        let map = map
            .child(tile(
                "route-source",
                if input { super::area_icon(area) } else { include_bytes!("../../../assets/icons/route-music.svg") },
                source,
                detail,
                false,
                area,
            ))
            .child(wire(true, active))
            .child(tile("route-mac", super::area_icon(Area::Devices), "Ten Mac", &r.output, r.local || input, Area::Devices))
            .child(wire(r.connected, r.connected && active && !f.send.muted && f.send.volume_percent > 0))
            .child(tile(
                "route-phone",
                include_bytes!("../../../assets/icons/route-phone.svg"),
                if r.receiver == "Automatic" { "Odbiornik" } else { &r.receiver },
                if r.connected { "Odbiera" } else { "Brak połączenia" },
                r.connected,
                Area::Network,
            ));
        div()
            .id("audio-route")
            .role(Role::Group)
            .aria_label("Audio route")
            .test_support()
            .rounded(px(16.))
            .overflow_hidden()
            .border_1()
            .border_color(hsla(t.line))
            .bg(hsla(t.surface))
            .child(map)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .px(px(23.))
                    .h(px(77.))
                    .child(div().flex_1().min_w_0().child(crate::ui::forms::now_playing::route_row(&self.model, &t, cx).unwrap_or_else(|| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div().p(px(12.)).rounded(px(9.)).bg(hsla(t.selection)).child(
                                    super::Icon::default()
                                        .data(include_bytes!("../../../assets/icons/route-music.svg"))
                                        .size(px(21.))
                                        .text_color(hsla(t.accent)),
                                ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(div().truncate().text_size(px(16.)).font_weight(gpui::FontWeight::BOLD).child(source.to_owned()))
                                    .child(muted(detail.to_owned(), &t)),
                            )
                            .into_any_element()
                    })))
                    .child(
                        self.command_button("open-mixer", "Mikser", Command::Navigate(Area::Apps))
                            .icon(super::Icon::default().data(super::area_icon(Area::Apps)))
                            .h(px(40.)),
                    ),
            )
            .into_any_element()
    }

    fn send_panel(&self, f: &Frame, list_focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let send = &f.send;
        let action = crate::ui::route::action(send, &f.route);
        let mut col = div().flex().flex_col().gap(px(18.)).px(px(if f.wide { 54. } else { 20. })).py(px(30.));
        col = col
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .min_h(px(88.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .id("title")
                                    .role(Role::Heading)
                                    .aria_label("Audio route")
                                    .test_support()
                                    .text_size(px(38.))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child("Trasa dźwięku"),
                            )
                            .child(
                                div()
                                    .id("send-headline")
                                    .role(Role::Status)
                                    .aria_label(SharedString::from(send.headline.clone()))
                                    .test_support()
                                    .text_size(px(15.))
                                    .text_color(hsla(t.muted_text))
                                    .child(if f.route.local && f.route.input {
                                        "Dźwięk aplikacji pozostaje na tym Macu. Prześlesz tylko wybrane wejście.".to_owned()
                                    } else if f.route.local {
                                        "Dźwięk aplikacji pozostaje na tym Macu.".to_owned()
                                    } else {
                                        format!("{} · {}", send.headline, send.detail)
                                    }),
                            ),
                    )
                    .child(
                        self.command_button("title-toggle", action, send.toggle_command.clone())
                            .primary()
                            .h(px(44.))
                            .px(px(18.))
                            .icon(super::Icon::default().data(include_bytes!("../../../assets/icons/route-cast.svg")))
                            .loading(f.toggle_busy)
                            .disabled(!send.toggle_enabled)
                            .accessibility_label(send.toggle_label.clone()),
                    ),
            )
            .child(self.route_card(f, cx));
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

        if let Some(note) = &send.follow_note {
            col = col.child(banner("follow-note", Status::Attention, "Start by itself cannot run", note.clone(), t));
        }
        if let Some(problem) = &send.problem {
            col =
                col.child(banner("send-problem", Status::Problem, problem.clone(), "It resumes when the phone answers: same Wi-Fi or Tailscale.", t));
        }
        if let Some(error) = &send.save_error {
            col = col.child(banner("save-error", Status::Attention, "Settings were not saved", error.clone(), t));
        }
        // Without the driver nothing reaches the phone: that one stays here.
        // An update waits in Activity and Settings.
        if f.driver.status == Status::Problem {
            col = col.child(self.driver_card(f));
        }
        let mut grid = div().flex().gap(px(18.)).when(!f.wide, |d| d.flex_col());
        if f.route.has_output {
            let volume = self.sound_form.read(cx).volume_control(f.route.volume_percent, t);
            let jump = |icon: &'static [u8], name: &'static str, detail: String, id: &str, label: &'static str, area| {
                labelled(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .rounded(px(11.))
                                .p(px(9.))
                                .bg(hsla(t.selection))
                                .child(super::Icon::default().data(icon).size(px(20.)).text_color(hsla(t.accent))),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(div().font_weight(gpui::FontWeight::BOLD).child(name))
                                .child(div().truncate().text_size(px(13.)).text_color(hsla(t.muted_text)).child(detail)),
                        ),
                    self.command_button(id, label, Command::Navigate(area)).ghost().text_color(hsla(t.accent_text)),
                )
            };
            let apps = crate::core::apps_area::apps_vm(self.model.read(cx).snapshot());
            let summary = apps.apps.iter().find(|a| a.playing).map_or_else(
                || if apps.notice.is_some() || !apps.supported { "Brak danych".into() } else { "Brak odtwarzania".into() },
                |app| format!("{} · {}%", app.name, if app.muted { 0 } else { app.volume_percent }),
            );
            grid = grid.child(route_group(
                "local-controls",
                "Na tym Macu",
                vec![
                    jump(
                        include_bytes!("../../../assets/icons/route-speaker.svg"),
                        "Wyjście lokalne",
                        f.route.output.clone(),
                        "change-output",
                        "Zmień",
                        Area::Devices,
                    ),
                    labelled("Głośność Maca", div().w(px(if f.wide { 240. } else { 256. })).child(volume)),
                    jump(super::area_icon(Area::Send), "Aplikacje", summary, "route-apps", "Otwórz", Area::Apps),
                ],
                t,
                f.wide,
            ));
        }
        col = col.child(grid.child(self.where_it_goes(f, list_focused, cx)));
        col = col.children(self.stream_details_group(f, cx));
        col.child(self.recent(f)).into_any_element()
    }

    fn where_it_goes(&self, f: &Frame, list_focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let send = &f.send;
        let show_options = self.options_open.unwrap_or(send.automatic.is_some() || send.mic.is_some());
        let picker = |id: &'static str, name: &'static str, value: &str, source: bool| {
            labelled(
                name,
                div()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("{name}: {value}")))
                    .test_support()
                    .flex()
                    .items_center()
                    .w(px(190.))
                    .p(px(10.))
                    .rounded(px(9.))
                    .border_1()
                    .border_color(hsla(t.line))
                    .cursor_pointer()
                    .hover(|d| d.bg(hsla(t.hover)))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(value.to_owned()))
                    .child("⌄")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.source_open = source && !this.source_open;
                        this.receiver_open = !source && !this.receiver_open;
                        cx.notify();
                    })),
            )
        };
        let mut rows = vec![picker("route-input", "Źródło", crate::ui::route::source(&f.route), true)];
        if self.source_open {
            rows.push(self.sources(f, list_focused, cx));
        }
        let receiver = crate::ui::route::receiver(send);
        rows.push(picker("route-receiver", "Odbiornik", receiver, false));
        if self.receiver_open {
            if send.receivers.is_empty() {
                rows.push(self.command_button("route-network", "Sieć", Command::Navigate(Area::Network)).into_any_element());
            } else {
                for (i, option) in send.receivers.iter().enumerate() {
                    let command = option.command.clone();
                    let name = if i == 0 { "Automatycznie".to_owned() } else { option.label.clone() };
                    rows.push(
                        div()
                            .id(ElementId::Name(format!("receiver-{i}").into()))
                            .role(Role::RadioButton)
                            .aria_label(SharedString::from(option.label.clone()))
                            .aria_selected(option.selected)
                            .test_support()
                            .cursor_pointer()
                            .rounded(px(8.))
                            .p(px(8.))
                            .when(option.selected, |d| d.bg(hsla(t.selection)))
                            .hover(|d| d.bg(hsla(t.hover)))
                            .child(name)
                            .when_some(option.note.filter(|_| i > 0), |d, n| d.child(muted(n, t)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.receiver_open = false;
                                run_command(&this.model, command.clone(), cx);
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
            }
        }
        rows.push(labelled(
            "Głośność transmisji",
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(if f.wide { 166. } else { 200. })).child(Slider::new(&self.volume).accessibility_label("Send volume")))
                .child(div().w(px(42.)).text_right().text_size(px(13.)).child(format!("{}%", send.volume_percent))),
        ));
        rows.push(
            div()
                .id("what-is-sent")
                .role(Role::Group)
                .aria_label("Opcje transmisji")
                .test_support()
                .flex()
                .items_center()
                .child(
                    gpui_kit::component::button::Button::new("route-options")
                        .small()
                        .ghost()
                        .label("Opcje transmisji")
                        .text_color(hsla(t.accent_text))
                        .icon(super::Icon::default().data(super::area_icon(Area::Settings)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.options_open = Some(!show_options);
                            cx.notify();
                        })),
                )
                .child(div().flex_1())
                .when(send.can_mute, |d| {
                    d.child(self.command_button("mute", if send.muted { "Włącz" } else { "Wycisz" }, Command::ToggleMute).ghost().toggled(send.muted))
                })
                .when(!send.can_mute, |d| {
                    d.child(div().text_size(px(11.)).px(px(10.)).py(px(6.)).rounded_full().bg(hsla(t.selection)).child(if send.running {
                        "Łączenie"
                    } else {
                        "Wyłączona"
                    }))
                })
                .into_any_element(),
        );
        if show_options {
            rows.extend(self.options(f));
        }
        route_group("where-it-goes", "Transmisja", rows, t, f.wide)
    }

    fn sources(&self, f: &Frame, list_focused: bool, cx: &Context<Self>) -> AnyElement {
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
                    this.source_open = false;
                    cx.notify();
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
        div().id("devices").role(Role::RadioGroup).aria_label("Send from").flex().flex_col().children(devices).into_any_element()
    }

    fn options(&self, f: &Frame) -> Vec<AnyElement> {
        let t = &f.t;
        let send = &f.send;
        let mut rows = Vec::new();
        if send.follow_supported {
            let model = self.model.clone();
            rows.push(labelled(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child("Automatyczna transmisja")
                    .child(muted("Gdy jako wyjście wybierzesz iPhone (Mac Audio Bridge).", t)),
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
                    .child("Mikrofon iPhone’a")
                    .child(div().flex().items_center().gap(px(8.)).child(status_glyph(mic.status, t, 11.)).child(mic.text.clone()))
                    .children(mic.note.clone().map(|n| muted(n, t)))
                    .child(self.mic_meter.clone())
                    .into_any_element(),
            );
        }
        rows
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
            stats.extend(
                f.bar
                    .items
                    .iter()
                    .filter(|i| i.label == "Path")
                    .map(|i| div().flex().py(px(2.)).child(div().w(px(110.)).child(muted("Path", t))).child(i.value.clone()).into_any_element()),
            );
            rows.push(
                div().id("stream-stats").role(Role::Group).aria_label("Link").test_support().flex().flex_col().children(stats).into_any_element(),
            );
        }
        Some(group("stream-details-group", None, rows, t))
    }

    /// The two newest Activity lines, and the way to the rest.
    fn recent(&self, f: &Frame) -> AnyElement {
        let t = &f.t;
        let event = f.feed.events().first();
        let label = event.map_or_else(|| "Brak zdarzeń".to_string(), |e| e.label());
        let row = labelled(
            div()
                .id("recent-0")
                .role(Role::ListItem)
                .aria_label(SharedString::from(label.clone()))
                .test_support()
                .child(div().truncate().child(label))
                .when_some(event, |d, e| d.child(muted(super::page_name(e.area), t))),
            self.command_button("recent-all", "Wszystkie zdarzenia", Command::Navigate(Area::Activity)).ghost().text_color(hsla(t.accent_text)),
        );
        route_group("recent", "Ostatnia aktywność", vec![row], t, false)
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
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(status_glyph(d.status, t, 13.))
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(d.headline.clone())),
            )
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
