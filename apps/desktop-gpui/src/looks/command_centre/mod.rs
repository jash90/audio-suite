//! The P3 command-centre look: a title bar with search, the primary action
//! and ⌘K; a sidebar of areas with problem counts; the area's list; an
//! inspector for the selection; a status bar with the live numbers.
//! Keyboard first: J/K move, Space peeks, ↩ runs the primary action, ⌥↩
//! the secondary, E marks done, ⌘1…⌘7 switch areas. Listen and Network
//! show the shared forms (`ui::forms`); J/K and ↩ go to their lists.

mod areas;
mod panels;

use gpui::{div, prelude::*, px, AnyElement, App, Context, ElementId, Entity, FocusHandle, Role, SharedString, Subscription, Window};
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
use crate::core::view_model::{driver_vm_for, send_vm, status_bar_vm, DriverVm, SendVm, StatusBarVm};
use crate::looks::{Look, LookView};
use crate::ui::forms::listen::ListenForm;
use crate::ui::forms::mic_meter::MicMeter;
use crate::ui::forms::network::NetworkForm;
use crate::ui::forms::apps::AppsForm;
use crate::ui::model::{AppModel, ModelEvent};
use crate::ui::theme::{hsla, tokens, Tokens};
use crate::ui::widgets::{run_command, status_glyph};

pub const SIDEBAR_WIDTH: f32 = 212.;
pub const INSPECTOR_WIDTH: f32 = 344.;
pub const TITLE_BAR_HEIGHT: f32 = 46.;
pub const STATUS_BAR_HEIGHT: f32 = 30.;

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
    pub(crate) peek: bool,
    pub(crate) inspector: bool,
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
        let apps_form = cx.new(|cx| AppsForm::new(model.clone(), crate::core::apps_area::NOTE, window, cx));
        Self {
            model,
            area: Area::Activity,
            selected_event: None,
            selected_device: None,
            peek: false,
            inspector: true,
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
                self.peek = false;
                window.focus(&self.list_focus, cx);
            }
            Command::ToggleDetails => self.inspector = !self.inspector,
            Command::FocusSearch => self.search.update(cx, |s, cx| s.focus(window, cx)),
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
                        self.area = Area::Activity;
                    }
                }
            }
            Command::Peek => self.peek = !self.peek && self.selected_event.is_some(),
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
                if self.peek {
                    self.peek = false;
                } else if !self.query.is_empty() {
                    self.query.clear();
                    self.search.update(cx, |s, cx| s.set_value("", window, cx));
                } else {
                    self.selected_event = None;
                    self.selected_device = None;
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
        Frame {
            t: tokens(cx),
            send: send_vm(m.snapshot()),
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

    fn title_bar(&self, f: &Frame) -> AnyElement {
        let t = &f.t;
        let toggle_keys = shortcut_for(&Command::ToggleSending).map(display).unwrap_or_default();
        let palette_keys = shortcut_for(&Command::OpenPalette).map(display).unwrap_or_default();
        div()
            .id("title-bar")
            .role(Role::Toolbar)
            .aria_label("Audio Suite")
            .h(px(TITLE_BAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(14.))
            .bg(hsla(t.side))
            .border_b_1()
            .border_color(hsla(t.line))
            .child(
                div()
                    .id("title")
                    .role(Role::Heading)
                    .flex()
                    .gap(px(6.))
                    .child(div().text_color(hsla(t.muted_text)).child("Audio Suite /"))
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(self.area.label())),
            )
            .child(div().flex_1())
            .child(div().w(px(200.)).child(Input::new(&self.search).id("search").aria_label("Filter the list").small()))
            .child(self.command_button("title-commands", format!("Commands {palette_keys}"), Command::OpenPalette).ghost())
            .child(
                self.command_button("title-toggle", format!("{}  {toggle_keys}", f.send.toggle_label), f.send.toggle_command.clone())
                    .primary()
                    .loading(f.toggle_busy)
                    .disabled(!f.send.toggle_enabled)
                    .accessibility_label(f.send.toggle_label.clone()),
            )
            .into_any_element()
    }

    fn sidebar(&self, f: &Frame, cx: &mut Context<Self>) -> AnyElement {
        let t = &f.t;
        let items = Area::ALL.into_iter().enumerate().map(|(i, area)| {
            let selected = area == self.area;
            let (count, worst) = f.feed.needs_look_in(area);
            let count = if area == Area::Activity { f.feed.needs_look() } else { count };
            let worst = if area == Area::Activity {
                [Status::Problem, Status::Attention].into_iter().find(|s| f.feed.open_count(*s) > 0)
            } else {
                worst
            };
            let keys = shortcut_for(&Command::Navigate(area)).map(display).unwrap_or_default();
            let label = if count > 0 { format!("{}, {}", area.label(), crate::core::activity::needs_look_label(count)) } else { area.label().to_owned() };
            div()
                .id(ElementId::Name(format!("nav-{}", area.label().to_lowercase()).into()))
                .role(Role::Tab)
                .aria_label(SharedString::from(label))
                .aria_selected(selected)
                .test_support()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(10.))
                .py(px(6.))
                .mx(px(8.))
                .rounded(px(6.))
                .when(selected, |d| d.bg(hsla(t.selection)))
                .hover(|d| d.bg(hsla(t.hover)))
                .on_click(cx.listener(move |this, _, _, cx| run_command(&this.model, Command::Navigate(area), cx)))
                .child(div().flex_1().when(!area.available(), |d| d.text_color(hsla(t.muted_text))).child(area.label()))
                .when_some(worst.filter(|_| count > 0), |d, status| {
                    d.child(status_glyph(status, t, 11.)).child(div().text_size(px(12.)).child(count.to_string()))
                })
                .child(div().text_size(px(11.)).text_color(hsla(t.muted_text)).child(if i < 9 { keys } else { String::new() }))
        });
        let running: Vec<AnyElement> = {
            let mut rows = Vec::new();
            if f.send.running {
                rows.push(self.running_row("running-send", f.send.status, &f.send.headline, t));
            }
            if f.bar.items[1].status != Some(Status::Off) {
                rows.push(self.running_row("running-listen", Status::Progress, &format!("Listen: {}", f.bar.items[1].value), t));
            }
            if rows.is_empty() {
                rows.push(div().px(px(18.)).text_color(hsla(t.muted_text)).text_size(px(12.)).child("Nothing running").into_any_element());
            }
            rows
        };
        div()
            .id("sidebar")
            .role(Role::Navigation)
            .aria_label("Areas")
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .flex()
            .flex_col()
            .py(px(8.))
            .bg(hsla(t.side))
            .border_r_1()
            .border_color(hsla(t.line))
            .child(div().id("areas").role(Role::TabList).aria_label("Areas").flex().flex_col().gap(px(1.)).children(items))
            .child(div().mx(px(14.)).my(px(10.)).h(px(1.)).bg(hsla(t.line)))
            .child(div().px(px(18.)).pb(px(4.)).text_size(px(11.)).text_color(hsla(t.muted_text)).child("RUNNING NOW"))
            .children(running)
            .child(div().flex_1())
            .child(
                div()
                    .px(px(14.))
                    .text_size(px(11.))
                    .text_color(hsla(t.muted_text))
                    .child("↑↓ or J K to move · Space to peek · ↩ to act"),
            )
            .into_any_element()
    }

    fn running_row(&self, id: &str, status: Status, text: &str, t: &Tokens) -> AnyElement {
        div()
            .id(ElementId::Name(id.to_owned().into()))
            .role(Role::Status)
            .aria_label(SharedString::from(text.to_owned()))
            .test_support()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(18.))
            .py(px(3.))
            .text_size(px(12.))
            .child(status_glyph(status, t, 11.))
            .child(div().truncate().child(text.to_owned()))
            .into_any_element()
    }

    fn status_bar(&self, f: &Frame) -> AnyElement {
        let t = &f.t;
        let item = |label: &str, value: &str, status: Option<Status>| {
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .when_some(status, |d, s| d.child(status_glyph(s, t, 10.)))
                .child(div().text_color(hsla(t.muted_text)).child(label.to_owned()))
                .child(div().child(value.to_owned()))
        };
        let details_keys = shortcut_for(&Command::ToggleDetails).map(display).unwrap_or_default();
        div()
            .id("status-bar")
            .role(Role::Group)
            .aria_label(SharedString::from(
                f.bar.items.iter().map(|i| format!("{} {}", i.label, i.value)).collect::<Vec<_>>().join(", "),
            ))
            .test_support()
            .h(px(STATUS_BAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(14.))
            .px(px(14.))
            .text_size(px(11.))
            .bg(hsla(t.side))
            .border_t_1()
            .border_color(hsla(t.line))
            .children(f.bar.items.iter().map(|i| item(i.label, &i.value, i.status)))
            .when(!f.bar.live.is_empty(), |d| d.child(div().w(px(1.)).h(px(14.)).bg(hsla(t.line))))
            .children(f.bar.live.iter().map(|i| item(i.label, &i.value, None)))
            .child(div().flex_1())
            .child(
                self.command_button("status-activity", "Activity", Command::Navigate(Area::Activity))
                    .ghost()
                    .toggled(self.area == Area::Activity),
            )
            .child(
                self.command_button("status-inspector", format!("Inspector {details_keys}"), Command::ToggleDetails)
                    .ghost()
                    .toggled(self.inspector),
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
        let inspector = self.inspector.then(|| self.inspector_panel(&f, cx));
        div()
            .id("command-centre")
            .size_full()
            .flex()
            .flex_col()
            .bg(hsla(t.window))
            .child(self.title_bar(&f))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.sidebar(&f, cx))
                    .child(
                        div()
                            .id("main-list")
                            .role(Role::Main)
                            .aria_label(SharedString::from(self.area.label()))
                            .test_support()
                            .key_context("AudioSuiteList")
                            .track_focus(&self.list_focus)
                            .flex_1()
                            .min_w_0()
                            .overflow_y_scroll()
                            .when(list_focused, |d| d.border_1().border_color(hsla(t.focus)))
                            .child(main),
                    )
                    .children(inspector),
            )
            .child(self.status_bar(&f))
    }
}
