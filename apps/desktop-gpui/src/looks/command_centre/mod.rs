//! The Standard look, the main one, laid out like a Mac app: a sidebar of
//! areas in groups (Audio, Connections, History) with an icon and the
//! area's state or problem count, Settings at its foot; a title bar with
//! the area's name, the stream's state and the primary action; the area's
//! page in grouped rows. It opens on Stream.
//!
//! Each thing is said once: the stream's state in the title bar (and as
//! Stream's state in the sidebar), the driver in Activity and Settings, the
//! live numbers behind the Stream page's Details (⌘I). An Activity line
//! opens in place to show its detail and actions. Controls set once
//! (quality, media control, the stats log) live in Settings; everything is
//! also in ⌘K.
//!
//! Keyboard first: J/K move (the selected line opens), Space closes and
//! opens it, ↩ runs the primary action,
//! ⌥↩ the secondary, E marks done, ⌘1…⌘6 switch areas and ⌘, opens
//! Settings. Listen and Network show the shared forms (`ui::forms`); J/K
//! and ↩ go to their lists.

mod areas;
mod panels;

use gpui::{div, prelude::*, px, AnyElement, App, Context, ElementId, Entity, FocusHandle, Role, SharedString, Subscription, Window};
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::TestSupportExt as _;

use crate::core::activity::ActivityFeed;
use crate::core::command::{Area, Command};
use crate::core::keymap::{display, shortcut_for};
use crate::core::look_id::LookId;
use crate::core::permission::{permission_vm, PermissionVm};
use crate::core::status::Status;
use crate::core::view_model::{driver_vm_for, route_vm, RouteVm, send_vm, status_bar_vm, DriverVm, SendVm, StatusBarVm};
use crate::looks::{Look, LookView};
use crate::ui::forms::listen::ListenForm;
use crate::ui::forms::mic_meter::MicMeter;
use crate::ui::forms::network::NetworkForm;
use crate::ui::forms::apps::AppsForm;
use crate::ui::model::{AppModel, ModelEvent};
use crate::ui::theme::{hsla, tokens, Tokens};
use crate::ui::widgets::{run_command, status_glyph};

pub const SIDEBAR_WIDTH: f32 = 220.;
pub const TITLE_BAR_HEIGHT: f32 = 50.;
/// The page's column: grouped rows read best at about this width.
pub const PAGE_WIDTH: f32 = 920.;

/// The sidebar's groups, in order. `Area::ALL` keeps its own order (the
/// palette, ⌘1…⌘6 and the other looks use it); Settings is at the foot.
const GROUPS: [(&str, &[Area]); 3] = [
    ("Audio", &[Area::Send, Area::Receive, Area::Apps]),
    ("Connections", &[Area::Devices, Area::Network]),
    ("History", &[Area::Activity]),
];

/// The area's icon (Lucide, ISC licence: `assets/icons/LICENSE-LUCIDE`).
fn area_icon(area: Area) -> &'static [u8] {
    match area {
        Area::Send => include_bytes!("../../../assets/icons/audio-lines.svg"),
        Area::Receive => include_bytes!("../../../assets/icons/headphones.svg"),
        Area::Apps => include_bytes!("../../../assets/icons/layout-grid.svg"),
        Area::Devices => include_bytes!("../../../assets/icons/bluetooth.svg"),
        Area::Network => include_bytes!("../../../assets/icons/globe.svg"),
        Area::Activity => include_bytes!("../../../assets/icons/list.svg"),
        Area::Settings => include_bytes!("../../../assets/icons/settings.svg"),
    }
}

pub struct CommandCentreLook;

impl Look for CommandCentreLook {
    fn id(&self) -> LookId {
        LookId::CommandCentre
    }

    fn build(&self, model: Entity<AppModel>, window: &mut Window, cx: &mut App) -> LookView {
        let view = cx.new(|cx| CommandCentre::new(model, window, cx));
        let focus = view.read(cx).list_focus.clone();
        LookView { view: view.into(), focus }
    }
}

/// Everything one frame draws, computed once per render.
pub(crate) struct Frame {
    pub t: Tokens,
    pub send: SendVm,
    pub route: RouteVm,
    pub driver: DriverVm,
    pub bar: StatusBarVm,
    pub feed: ActivityFeed,
    pub permission: Option<PermissionVm>,
    pub loaded: bool,
    /// The send toggle's own command is running. Only that: the spinner
    /// widens the button and shifts the header (see `AppModel::toggle_busy`).
    pub toggle_busy: bool,
}

pub struct CommandCentre {
    pub(crate) model: Entity<AppModel>,
    pub(crate) area: Area,
    pub(crate) selected_event: Option<u64>,
    /// The keyboard row in the Send area's device list.
    pub(crate) selected_device: Option<usize>,
    /// The selected Activity line is closed (Space); a newly selected
    /// line opens.
    pub(crate) collapsed: bool,
    /// The Stream page's Details: the link's numbers (⌘I).
    pub(crate) stream_details: bool,
    pub(crate) list_focus: FocusHandle,
    pub(crate) search: Entity<InputState>,
    pub(crate) query: String,
    pub(crate) volume: Entity<SliderState>,
    volume_dragging: bool,
    pub(crate) listen_form: Entity<ListenForm>,
    pub(crate) network_form: Entity<NetworkForm>,
    pub(crate) mic_meter: Entity<MicMeter>,
    /// The Apps area's shared form (it keeps a slider per app).
    pub(crate) apps_form: Entity<AppsForm>,
    /// The Devices area's output, volume and input (it keeps a slider).
    pub(crate) sound_form: Entity<crate::ui::forms::sound::SoundForm>,
    _subscriptions: Vec<Subscription>,
}

impl CommandCentre {
    fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        let start = f32::from(send_vm(model.read(cx).snapshot()).volume_percent);
        let volume = cx.new(|_| SliderState::new().min(0.).max(100.).step(1.).default_value(start));
        let listen_form = cx.new(|cx| ListenForm::new(model.clone(), window, cx));
        let sound_form = cx.new(|cx| crate::ui::forms::sound::SoundForm::new(model.clone(), window, cx));
        let network_form = cx.new(|cx| NetworkForm::new(model.clone(), window, cx));
        let mic_meter = cx.new(|cx| MicMeter::new(model.clone(), cx));
        let subscriptions = vec![
            cx.observe_in(&model, window, Self::on_model_changed),
            cx.subscribe_in(&model, window, Self::on_intent),
            cx.subscribe_in(&search, window, |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    this.query = input.read(cx).value().to_string();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&volume, window, |this, _, event: &SliderEvent, _, cx| match event {
                SliderEvent::Change(_) => this.volume_dragging = true,
                SliderEvent::Release(value) => {
                    this.volume_dragging = false;
                    let value = value.start() / 100.0;
                    run_command(&this.model, Command::SetSendVolume(value), cx);
                }
            }),
        ];
        let apps_form = cx.new(|cx| AppsForm::new(model.clone(), window, cx));
        Self {
            model,
            area: Area::Send,
            selected_event: None,
            selected_device: None,
            collapsed: false,
            stream_details: false,
            list_focus: cx.focus_handle(),
            search,
            query: String::new(),
            volume,
            volume_dragging: false,
            listen_form,
            network_form,
            mic_meter,
            apps_form,
            sound_form,
            _subscriptions: subscriptions,
        }
    }

    pub fn area(&self) -> Area {
        self.area
    }

    pub fn selected_event(&self) -> Option<u64> {
        self.selected_event
    }

    fn on_model_changed(&mut self, model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.volume_dragging {
            let value = f32::from(send_vm(model.read(cx).snapshot()).volume_percent);
            if (self.volume.read(cx).value().start() - value).abs() > 0.5 {
                self.volume.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        }
        // A selected line that left the feed is no longer selected.
        if let Some(id) = self.selected_event {
            if model.read(cx).feed().get(id).is_none() {
                self.selected_event = None;
            }
        }
        cx.notify();
    }

    /// The Activity lines the list shows, in display order.
    pub(crate) fn visible_events(&self, feed: &ActivityFeed) -> Vec<u64> {
        let query = self.query.to_lowercase();
        feed.order()
            .into_iter()
            .filter(|id| {
                query.is_empty()
                    || feed.get(*id).is_some_and(|e| format!("{} {}", e.title, e.detail).to_lowercase().contains(&query))
            })
            .collect()
    }

    fn on_intent(&mut self, model: &Entity<AppModel>, event: &ModelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ModelEvent::Intent(command) = event else { return };
        let (feed, send) = {
            let m = model.read(cx);
            (m.feed().clone(), send_vm(m.snapshot()))
        };
        if self.forward_to_form(command, window, cx) {
            cx.notify();
            return;
        }
        match command {
            Command::Navigate(area) => {
                self.clear_form_rows(cx);
                self.area = *area;
                self.collapsed = false;
                window.focus(&self.list_focus, cx);
            }
            Command::ToggleDetails => self.stream_details = !self.stream_details,
            Command::FocusSearch => {
                // The filter lives on Activity only, so `/` goes there first.
                if self.area != Area::Activity {
                    self.clear_form_rows(cx);
                    self.area = Area::Activity;
                    self.collapsed = false;
                }
                self.search.update(cx, |s, cx| s.focus(window, cx));
            }
            Command::ListNext | Command::ListPrevious => {
                let step: isize = if *command == Command::ListNext { 1 } else { -1 };
                let step_in = |len: usize, at: Option<usize>| -> Option<usize> {
                    (len > 0).then(|| at.map_or(if step > 0 { 0 } else { len - 1 }, |p| (p as isize + step).rem_euclid(len as isize) as usize))
                };
                match self.area {
                    Area::Send => self.selected_device = step_in(send.devices.len(), self.selected_device),
                    _ => {
                        let order = self.visible_events(&feed);
                        let at = self.selected_event.and_then(|id| order.iter().position(|o| *o == id));
                        self.selected_event = step_in(order.len(), at).map(|p| order[p]);
                        self.collapsed = false;
                        self.area = Area::Activity;
                    }
                }
            }
            Command::Peek => self.collapsed = !self.collapsed && self.selected_event.is_some(),
            Command::MarkDone => {
                if let Some(id) = self.selected_event {
                    model.update(cx, |m, cx| m.toggle_done(id, cx));
                }
            }
            Command::RunPrimary | Command::RunSecondary => {
                let secondary = *command == Command::RunSecondary;
                let action = match self.area {
                    // The Send area's list is the device pick: ↩ picks, and
                    // there is no secondary action (an Activity line
                    // selected earlier is not on screen here).
                    Area::Send if secondary => None,
                    Area::Send => self.selected_device.and_then(|i| send.devices.get(i)).map(|d| d.command.clone()),
                    _ => self.selected_event.and_then(|id| feed.get(id)).and_then(|e| {
                        if secondary { e.secondary.clone() } else { e.primary.clone() }.map(|(_, c)| c)
                    }),
                };
                if let Some(action) = action {
                    model.update(cx, |m, cx| m.run(action, cx));
                }
            }
            Command::Cancel => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.search.update(cx, |s, cx| s.set_value("", window, cx));
                } else {
                    self.selected_event = None;
                    self.selected_device = None;
                    self.collapsed = false;
                    self.clear_form_rows(cx);
                }
                window.focus(&self.list_focus, cx);
            }
            _ => return,
        }
        cx.notify();
    }

    fn frame(&self, cx: &App) -> Frame {
        let m = self.model.read(cx);
        let send = send_vm(m.snapshot());
        Frame {
            t: tokens(cx),
            route: route_vm(m.snapshot(), &send),
            send,
            driver: driver_vm_for(m.snapshot()),
            bar: status_bar_vm(m.snapshot()),
            feed: m.feed().clone(),
            permission: permission_vm(m.snapshot()),
            loaded: m.loaded(),
            toggle_busy: m.toggle_busy(),
        }
    }

    pub(crate) fn command_button(&self, id: &str, label: impl Into<SharedString>, command: Command) -> Button {
        let model = self.model.clone();
        Button::new(ElementId::Name(id.to_owned().into()))
            .label(label.into())
            .small()
            .on_click(move |_, _, cx| run_command(&model, command.clone(), cx))
    }

    /// The stream's state in a few words: the title bar's pill and Stream's
    /// line in the sidebar.
    fn send_state(f: &Frame) -> (String, Option<Status>) {
        if f.route.local {
            return ("This Mac".to_owned(), Some(Status::Info));
        }
        if f.route.connected && f.route.input {
            return ("Sending input".to_owned(), Some(Status::Ok));
        }
        f.bar.items.iter().find(|i| i.label == "Send").map_or_else(
            || ("Off".to_owned(), Some(Status::Off)),
            |i| (if i.value == "Off" { "Not sending".to_owned() } else { i.value.clone() }, i.status),
        )
    }

    fn title_bar(&self, f: &Frame) -> AnyElement {
        let t = &f.t;
        let toggle_keys = shortcut_for(&Command::ToggleSending).map(display).unwrap_or_default();
        let palette_keys = shortcut_for(&Command::OpenPalette).map(display).unwrap_or_default();
        let (state, status) = Self::send_state(f);
        div()
            .id("title-bar")
            .role(Role::Toolbar)
            .aria_label("Audio Suite")
            .h(px(TITLE_BAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(18.))
            .bg(hsla(t.window))
            .border_b_1()
            .border_color(hsla(t.line))
            .child(
                div()
                    .id("title")
                    .role(Role::Heading)
                    .aria_label(SharedString::from(if self.area == Area::Send { "Audio route" } else { self.area.label() }))
                    .test_support()
                    .text_size(px(15.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(if self.area == Area::Send { "Audio route" } else { self.area.label() }),
            )
            .child(
                div()
                    .id("state-pill")
                    .role(Role::Status)
                    .aria_label(SharedString::from(format!("Stream: {state}")))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(22.))
                    .px(px(9.))
                    .rounded(px(11.))
                    .bg(hsla(t.surface))
                    .text_size(px(11.))
                    .when_some(status, |d, s| d.child(status_glyph(s, t, 9.)))
                    .child(state),
            )
            .child(div().flex_1())
            // The filter filters Activity: it shows there only.
            .when(self.area == Area::Activity, |d| d.child(div().w(px(200.)).child(Input::new(&self.search).id("search").aria_label("Filter the list").small())))
            .child(self.command_button("title-commands", palette_keys, Command::OpenPalette).ghost().accessibility_label("Commands"))
            .child(
                self.command_button("title-toggle", format!("{}  {toggle_keys}", f.send.toggle_label), f.send.toggle_command.clone())
                    .primary()
                    .loading(f.toggle_busy)
                    .disabled(!f.send.toggle_enabled)
                    .accessibility_label(f.send.toggle_label.clone()),
            )
            .into_any_element()
    }

    /// What a sidebar item says on its right: a problem count first, else
    /// the area's state where it has one.
    fn nav_state(&self, area: Area, f: &Frame) -> (Option<Status>, String) {
        let (count, worst) = f.feed.needs_look_in(area);
        let (count, worst) = if area == Area::Activity {
            (f.feed.needs_look(), [Status::Problem, Status::Attention].into_iter().find(|s| f.feed.open_count(*s) > 0))
        } else {
            (count, worst)
        };
        if let Some(status) = worst.filter(|_| count > 0) {
            return (Some(status), count.to_string());
        }
        let item = |label: &str| f.bar.items.iter().find(|i| i.label == label);
        match area {
            Area::Send if f.route.local => (None, "Local".to_owned()),
            Area::Send => (None, item("Send").map(|i| i.value.clone()).unwrap_or_default()),
            Area::Receive => (None, item("Listen").map(|i| i.value.clone()).unwrap_or_default()),
            Area::Network => match item("Network").and_then(|i| i.status) {
                Some(s @ (Status::Problem | Status::Attention)) => (Some(s), String::new()),
                _ => (None, String::new()),
            },
            Area::Settings => (None, shortcut_for(&Command::Navigate(Area::Settings)).map(display).unwrap_or_default()),
            _ => (None, String::new()),
        }
    }

    fn nav_item(&self, area: Area, f: &Frame, cx: &mut Context<Self>) -> AnyElement {
        let t = &Self::sidebar_tokens();
        let selected = area == self.area;
        let (status, right) = self.nav_state(area, f);
        let label = match (status, right.is_empty()) {
            (Some(_), false) => format!("{}, {}", area.label(), crate::core::activity::needs_look_label(right.parse().unwrap_or(0))),
            (None, false) if area != Area::Settings => format!("{}, {right}", area.label()),
            _ => area.label().to_owned(),
        };
        div()
            .id(ElementId::Name(format!("nav-{}", area.label().to_lowercase()).into()))
            .role(Role::Tab)
            .aria_label(SharedString::from(label))
            .aria_selected(selected)
            .test_support()
            .flex()
            .items_center()
            .gap(px(9.))
            .h(px(36.))
            .px(px(10.))
            .mx(px(8.))
            .rounded(px(7.))
            .when(selected, |d| d.bg(hsla(t.selection)))
            .when(!selected, |d| d.hover(|d| d.bg(hsla(t.hover))))
            .on_click(cx.listener(move |this, _, _, cx| run_command(&this.model, Command::Navigate(area), cx)))
            .child(Icon::default().data(area_icon(area)).size(px(15.)).text_color(hsla(if selected { t.text } else { t.muted_text })))
            .child(div().flex_1().child(area.label()))
            .when_some(status, |d, s| d.child(status_glyph(s, t, 10.)))
            .when(!right.is_empty(), |d| d.child(div().text_size(px(11.)).text_color(hsla(t.muted_text)).child(right)))
            .into_any_element()
    }

    fn sidebar_tokens() -> Tokens {
        Tokens {
            side: 0x121c36ff,
            text: 0xf3f6ffff,
            muted_text: 0xb6c4e0ff,
            selection: 0x30446eff,
            hover: 0x263453ff,
            ..Tokens::standard(true)
        }
    }

    fn sidebar(&self, f: &Frame, cx: &mut Context<Self>) -> AnyElement {
        let t = &Self::sidebar_tokens();
        let mut items: Vec<AnyElement> = Vec::new();
        for (name, areas) in GROUPS {
            items.push(
                div()
                    .id(ElementId::Name(format!("nav-group-{}", name.to_lowercase()).into()))
                    .role(Role::Heading)
                    .aria_label(name)
                    .test_support()
                    .px(px(18.))
                    .pt(px(12.))
                    .pb(px(4.))
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hsla(t.muted_text))
                    .child(name)
                    .into_any_element(),
            );
            items.extend(areas.iter().map(|a| self.nav_item(*a, f, cx)));
        }
        div()
            .id("sidebar")
            .role(Role::Navigation)
            .aria_label("Areas")
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .flex()
            .flex_col()
            .pb(px(10.))
            .bg(hsla(t.side))
            .text_color(hsla(t.text))
            .child(
                div().flex().gap(px(10.)).items_center().p(px(16.))
                    .child(Icon::default().data(area_icon(Area::Send)).size(px(24.)).text_color(hsla(0x95acffff)))
                    .child(div().text_size(px(18.)).font_weight(gpui::FontWeight::BOLD).child("Audio Suite")),
            )
            .border_r_1()
            .border_color(hsla(t.line))
            .child(
                div()
                    .id("areas")
                    .role(Role::TabList)
                    .aria_label("Areas")
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .children(items)
                    .child(div().flex_1())
                    .when(f.loaded && f.route.has_output, |d| {
                        let output = &f.route.output;
                        let activity = &f.route.activity;
                        d.child(
                            div()
                                .id("local-audio")
                                .role(Role::Status)
                                .aria_label(SharedString::from(format!("Default output: {output}. {activity}")))
                                .test_support()
                                .px(px(18.))
                                .py(px(8.))
                                .text_size(px(12.))
                                .child(div().text_color(hsla(t.muted_text)).child("Default output"))
                                .child(div().truncate().child(output.to_owned()))
                                .child(div().truncate().text_color(hsla(t.muted_text)).child(activity.clone())),
                        )
                    })
                    .child(self.nav_item(Area::Settings, f, cx)),
            )
            .into_any_element()
    }
}

impl Render for CommandCentre {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let f = self.frame(cx);
        let t = f.t;
        let list_focused = self.list_focus.is_focused(window);
        let main = self.main_panel(&f, list_focused, cx);
        div()
            .id("command-centre")
            .size_full()
            .flex()
            .bg(hsla(t.window))
            .child(self.sidebar(&f, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(self.title_bar(&f))
                    .child(
                        div()
                            .id("main-list")
                            .role(Role::Main)
                            .aria_label(SharedString::from(self.area.label()))
                            .test_support()
                            .key_context("AudioSuiteList")
                            .track_focus(&self.list_focus)
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .when(list_focused, |d| d.border_1().border_color(hsla(t.focus)))
                            .child(div().w_full().max_w(px(PAGE_WIDTH)).mx_auto().child(main)),
                    ),
            )
    }
}
