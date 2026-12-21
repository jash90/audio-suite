//! The menu-bar panel: a left click on the icon opens a small borderless
//! window right under it (a right click keeps the native menu). It holds
//! what is wanted most often: the stream's state with Start/Stop, where it
//! goes and how loud, the apps playing now, and a way to each page of the
//! main window. It closes when it loses focus, on Escape, or after a link
//! opened the main window.

use gpui::{
    div, point, prelude::*, px, size, AnyElement, AnyWindowHandle, App, Bounds, Context, ElementId, Entity, FocusHandle, Global, Pixels, Point, Role,
    SharedString, Subscription, Window, WindowBounds, WindowKind, WindowOptions,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::TestSupportExt as _;

use crate::core::apps_area::apps_vm;
use crate::core::command::{Area, Command, Target};

use crate::core::view_model::{route_vm, send_vm, OptionVm, RouteVm, SendVm};
use crate::ui::keys::RunKey;
use crate::ui::model::{AppModel, ModelEvent};

mod bluetooth;
use crate::ui::theme::{hsla, Tokens};
use crate::ui::widgets::{run_command, status_glyph};

pub const PANEL_WIDTH: f32 = 368.;
pub const PANEL_HEIGHT: f32 = 625.;
/// Between the menu bar and the panel, and from the screen's edge.
const GAP: f32 = 6.;
const MARGIN: f32 = 8.;

/// The open panel, if any.
#[derive(Default)]
struct PanelWindow(Option<AnyWindowHandle>);

impl Global for PanelWindow {}

/// Where the panel goes: centred under the icon, kept on the screen.
/// `icon` is the icon's frame in points, from the top left of the screen.
pub fn panel_origin(icon: Bounds<Pixels>, screen_width: Pixels) -> Point<Pixels> {
    let width = px(PANEL_WIDTH);
    let centred = icon.origin.x + icon.size.width / 2. - width / 2.;
    let x = centred.min(screen_width - width - px(MARGIN)).max(px(MARGIN));
    point(x, icon.origin.y + icon.size.height + px(GAP))
}

/// The icon's frame from the tray (physical pixels) in points.
pub fn icon_bounds(x: f64, y: f64, width: f64, height: f64, scale: f64) -> Bounds<Pixels> {
    let s = if scale > 0. { scale } else { 1. };
    Bounds { origin: point(px((x / s) as f32), px((y / s) as f32)), size: size(px((width / s) as f32), px((height / s) as f32)) }
}

/// A display as the tray measures it: its frame in points from the top
/// left of the primary display, and its scale (pixels per point).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub id: u32,
    pub frame: Bounds<Pixels>,
    pub scale: f64,
}

/// Where the panel opens: on which display, and its origin on it (GPUI
/// places a window relative to its display).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub display: Option<u32>,
    pub origin: Point<Pixels>,
}

/// Places the panel under the clicked icon. Every display has its own menu
/// bar, and the tray reports the icon in the pixels of the display it is on,
/// so the display is the one under the pointer (it just clicked the icon),
/// not the primary one. `screens` starts with the primary display.
pub fn place(icon: (f64, f64, f64, f64), pointer: Option<Point<Pixels>>, screens: &[Screen]) -> Placement {
    let (x, y, width, height) = icon;
    let screen = pointer.and_then(|p| screens.iter().find(|s| s.frame.contains(&p))).or(screens.first());
    let Some(screen) = screen else {
        return Placement { display: None, origin: panel_origin(icon_bounds(x, y, width, height, 2.), px(1440.)) };
    };
    let global = icon_bounds(x, y, width, height, screen.scale);
    let local = Bounds { origin: global.origin - screen.frame.origin, size: global.size };
    Placement { display: Some(screen.id), origin: panel_origin(local, screen.frame.size.width) }
}

/// The displays, the primary one first.
#[cfg(target_os = "macos")]
pub fn screens() -> Vec<Screen> {
    use objc2_core_graphics::{CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGError, CGGetActiveDisplayList, CGMainDisplayID};
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: both pointers are valid, and `ids` holds the 16 asked for.
    if unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut count) } != CGError::Success {
        return Vec::new();
    }
    let main = CGMainDisplayID();
    let mut screens: Vec<Screen> = ids[..count.min(16) as usize]
        .iter()
        .map(|&id| {
            let b = CGDisplayBounds(id);
            let mode = CGDisplayCopyDisplayMode(id);
            let points = CGDisplayMode::width(mode.as_deref());
            let pixels = CGDisplayMode::pixel_width(mode.as_deref());
            let scale = if points > 0 { pixels as f64 / points as f64 } else { 1. };
            let frame =
                Bounds { origin: point(px(b.origin.x as f32), px(b.origin.y as f32)), size: size(px(b.size.width as f32), px(b.size.height as f32)) };
            Screen { id, frame, scale }
        })
        .collect();
    screens.sort_by_key(|s| s.id != main);
    screens
}

#[cfg(not(target_os = "macos"))]
pub fn screens() -> Vec<Screen> {
    Vec::new()
}

/// The pointer, in the tray's coordinates (points from the top left of the
/// primary display).
#[cfg(target_os = "macos")]
pub fn pointer() -> Option<Point<Pixels>> {
    use objc2_core_graphics::{CGDisplayBounds, CGMainDisplayID};
    // AppKit measures from the bottom left of the primary display.
    let at = objc2_app_kit::NSEvent::mouseLocation();
    let primary_height = CGDisplayBounds(CGMainDisplayID()).size.height;
    Some(point(px(at.x as f32), px((primary_height - at.y) as f32)))
}

#[cfg(not(target_os = "macos"))]
pub fn pointer() -> Option<Point<Pixels>> {
    None
}

pub fn toggle_at_pointer(cx: &mut App) {
    let screens = screens();
    let pointer = pointer().unwrap_or_default();
    let screen = screens.iter().find(|s| s.frame.contains(&pointer));
    let local = screen.map_or(pointer, |s| pointer - s.frame.origin);
    let width = screen.map_or(px(1440.), |s| s.frame.size.width);
    let height = screen.map_or(px(900.), |s| s.frame.size.height);
    let mut origin = panel_origin(Bounds { origin: local, size: size(px(0.), px(10.)) }, width);
    origin.y = origin.y.min(height - px(PANEL_HEIGHT + MARGIN)).max(px(0.));
    toggle(Placement { display: screen.map(|s| s.id), origin }, cx);
}

/// Opens the panel at `placement`, or closes it when it is open.
pub fn toggle(placement: Placement, cx: &mut App) {
    if close(cx) {
        return;
    }
    let Some(model) = cx.try_global::<crate::ui::model::GlobalModel>().map(|g| g.0.clone()) else { return };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin: placement.origin, size: size(px(PANEL_WIDTH), px(PANEL_HEIGHT)) })),
        display_id: placement.display.map(|id| gpui::DisplayId::new(u64::from(id))),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: true,
        show: true,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    let panel_model = model.clone();
    if let Ok((handle, _)) = gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| MenuBarPanel::new(panel_model, window, cx))) {
        cx.default_global::<PanelWindow>().0 = Some(handle);
        model.update(cx, |m, cx| m.set_panel_open(true, cx));
        cx.activate(true);
    }
}

/// The open panel's window.
pub fn panel_window(cx: &mut App) -> Option<AnyWindowHandle> {
    cx.default_global::<PanelWindow>().0
}

/// Closes the panel; true when one was open.
pub fn close(cx: &mut App) -> bool {
    let Some(handle) = cx.default_global::<PanelWindow>().0.take() else { return false };
    if let Some(model) = cx.try_global::<crate::ui::model::GlobalModel>().map(|g| g.0.clone()) {
        model.update(cx, |m, cx| m.set_panel_open(false, cx));
    }
    // From the panel's own handlers (Escape, a link) GPUI has lent the
    // window out while it dispatches, so the update fails: remove it right
    // after. A window already gone fails again, harmlessly.
    if handle.update(cx, |_, window, _| window.remove_window()).is_err() {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }
    true
}

/// The main window, on `area`; the panel closes.
fn open_main_on(area: Area, model: &Entity<AppModel>, cx: &mut App) {
    run_from_panel(Command::Navigate(area), model, cx);
}

/// A shortcut or link pressed in the panel. What changes the stream runs
/// here and the panel stays; ⌘W closes the panel; a page, the palette or
/// the look opens the main window and runs there. The list keys act on the
/// main window's selection, so the panel ignores them.
pub fn run_from_panel(command: Command, model: &Entity<AppModel>, cx: &mut App) {
    match command.target() {
        _ if command == Command::HideWindow => {
            close(cx);
        }
        Target::Backend => model.update(cx, |m, cx| m.run(command, cx)),
        Target::Shell if matches!(command, Command::Quit | Command::OpenSystemSettings(_)) => model.update(cx, |m, cx| m.run(command, cx)),
        Target::Look if !matches!(command, Command::Navigate(_)) => {}
        _ => {
            close(cx);
            crate::ui::app::open_main_window(cx);
            model.update(cx, |m, cx| m.run(command, cx));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    Source,
    Receiver,
}

pub struct MenuBarPanel {
    stream_expanded: bool,
    show_other_devices: bool,
    bluetooth_error: Option<String>,
    picker: Option<Picker>,
    model: Entity<AppModel>,
    volume: Entity<SliderState>,
    sound: Entity<crate::ui::forms::sound::SoundForm>,
    volume_dragging: bool,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl MenuBarPanel {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let start = f32::from(send_vm(model.read(cx).snapshot()).volume_percent);
        let volume = cx.new(|_| SliderState::new().min(0.).max(100.).step(1.).default_value(start));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let subscriptions = vec![
            cx.observe_in(&model, window, |this: &mut Self, model, window, cx| {
                if !this.volume_dragging {
                    let value = f32::from(send_vm(model.read(cx).snapshot()).volume_percent);
                    if (this.volume.read(cx).value().start() - value).abs() > 0.5 {
                        this.volume.update(cx, |s, cx| s.set_value(value, window, cx));
                    }
                }
                cx.notify();
            }),
            cx.subscribe_in(&volume, window, |this: &mut Self, _, event: &SliderEvent, _, cx| match event {
                SliderEvent::Change(_) => this.volume_dragging = true,
                SliderEvent::Release(value) => {
                    this.volume_dragging = false;
                    run_command(&this.model, Command::SetSendVolume(value.start() / 100.0), cx);
                }
            }),
            cx.subscribe(&model, |this, _, event, cx| {
                if let ModelEvent::Failed { command: Command::Handoff(_), error } = event {
                    this.bluetooth_error = Some(error.clone());
                    cx.notify();
                }
            }),
            // A click anywhere else closes it, as a menu-bar extra does.
            cx.observe_window_activation(window, |_, window, cx| {
                if !window.is_window_active() {
                    cx.defer(|cx| {
                        close(cx);
                    });
                }
            }),
        ];
        let sound = cx.new(|cx| crate::ui::forms::sound::SoundForm::new(model.clone(), window, cx));
        Self {
            stream_expanded: false,
            show_other_devices: false,
            bluetooth_error: None,
            picker: None,
            model,
            volume,
            sound,
            volume_dragging: false,
            focus,
            _subscriptions: subscriptions,
        }
    }

    fn button(&self, id: &str, label: impl Into<SharedString>, command: Command) -> Button {
        let model = self.model.clone();
        Button::new(ElementId::Name(id.to_owned().into()))
            .label(label.into())
            .small()
            .on_click(move |_, _, cx| run_command(&model, command.clone(), cx))
    }

    fn link(&self, id: &str, area: Area, label: impl Into<SharedString>, value: impl Into<SharedString>, t: &Tokens) -> AnyElement {
        let model = self.model.clone();
        let label: SharedString = label.into();
        let value: SharedString = value.into();
        div()
            .id(ElementId::Name(id.to_owned().into()))
            .role(Role::Link)
            .aria_label(SharedString::from(format!("{label}: {value}")))
            .test_support()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(30.))
            .flex_none()
            .px(px(14.))
            .hover(|d| d.bg(hsla(t.hover)))
            .on_click(move |_, _, cx| open_main_on(area, &model, cx))
            .child(gpui_kit::component::Icon::default().data(crate::ui::route::area_icon(area)).size(px(16.)).text_color(hsla(t.muted_text)))
            .child(div().flex_1().min_w_0().truncate().when(area == Area::Apps, |d| d.text_color(hsla(t.accent))).child(label))
            .child(div().max_w(px(195.)).truncate().text_color(hsla(t.muted_text)).child(value))
            .when(area != Area::Apps, |d| d.child(div().text_color(hsla(t.muted_text)).child("›")))
            .into_any_element()
    }

    fn section(title: &str, t: &Tokens) -> AnyElement {
        div()
            .px(px(14.))
            .pt(px(10.))
            .pb(px(4.))
            .text_size(px(11.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(hsla(t.muted_text))
            .child(title.to_owned())
            .into_any_element()
    }

    /// One expanded list at a time. Opening it never changes the route.
    fn picker(&self, kind: Picker, value: &str, send: &SendVm, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let (id, label, options): (_, _, &[OptionVm]) = match kind {
            Picker::Source => ("panel-source", "Źródło", &send.devices),
            Picker::Receiver => ("panel-send-to", "Odbiornik", &send.receivers),
        };
        let open = self.picker == Some(kind);
        let mut col = div().flex().flex_col().flex_none().child(
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(SharedString::from(format!("{label}: {value}")))
                .test_support()
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(42.))
                .px(px(16.))
                .hover(|d| d.bg(hsla(t.hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.picker = (!open).then_some(kind);
                    cx.notify();
                }))
                .child(div().flex_1().child(label))
                .child(
                    div()
                        .w(px(174.))
                        .flex()
                        .items_center()
                        .p(px(7.))
                        .bg(hsla(t.window))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(hsla(t.line))
                        .child(div().flex_1().min_w_0().truncate().child(value.to_owned()))
                        .child(if open { "⌃" } else { "⌄" }),
                ),
        );
        if open {
            for (i, option) in options.iter().enumerate() {
                if kind == Picker::Source && (i == 0 || i == send.output_start) {
                    col = col.child(Self::section(if i == 0 { "Wejścia" } else { "Wyjścia · Dźwięk Maca" }, t));
                }
                let command = option.command.clone();
                let prefix = if kind == Picker::Source { "source" } else { "receiver" };
                col = col.child(
                    div()
                        .id(ElementId::Name(format!("panel-{prefix}-{i}").into()))
                        .role(Role::RadioButton)
                        .aria_label(SharedString::from(option.label.clone()))
                        .aria_selected(option.selected)
                        .test_support()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .h(px(42.))
                        .px(px(16.))
                        .when(option.selected, |d| d.bg(hsla(t.selection)))
                        .hover(|d| d.bg(hsla(t.hover)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.picker = None;
                            cx.notify();
                            run_command(&this.model, command.clone(), cx);
                        }))
                        .child(div().text_color(hsla(t.accent_text)).child(if option.selected { "●" } else { "○" }))
                        .child(div().flex_1().min_w_0().truncate().child(option.label.clone()))
                        .when_some(option.note, |d, note| d.child(div().text_size(px(11.)).text_color(hsla(t.muted_text)).child(note))),
                );
            }
        }
        col.into_any_element()
    }

    fn stream_header(&self, send: &SendVm, route: &RouteVm, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let summary = if route.connected {
            route.receiver.as_str()
        } else if send.running {
            "Łączenie…"
        } else {
            "Wyłączone"
        };
        div()
            .id("panel-stream-header")
            .role(Role::Button)
            .aria_label(SharedString::from(format!("Przesyłanie, {summary}")))
            .test_support()
            .flex()
            .flex_none()
            .items_center()
            .h(px(40.))
            .px(px(15.))
            .gap(px(8.))
            .border_t_1()
            .border_b_1()
            .border_color(hsla(t.line))
            .bg(hsla(t.surface))
            .cursor_pointer()
            .hover(|d| d.bg(hsla(t.hover)))
            .child(
                gpui_kit::component::Icon::default()
                    .data(include_bytes!("../../assets/icons/route-cast.svg"))
                    .size(px(18.))
                    .text_color(hsla(t.accent)),
            )
            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("Przesyłanie"))
            .child(div().flex_1().min_w_0().truncate().text_right().text_size(px(12.)).text_color(hsla(t.muted_text)).child(summary.to_owned()))
            .child(if self.stream_expanded { "⌃" } else { "⌄" })
            .on_click(cx.listener(|this, _, _, cx| {
                this.stream_expanded = !this.stream_expanded;
                this.picker = None;
                cx.notify();
            }))
            .into_any_element()
    }

    fn stream(&self, send: &SendVm, route: &RouteVm, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let receiver = crate::ui::route::receiver(send);
        let starting_input = !send.running && route.input;
        let action = crate::ui::route::action(send, route);
        let mut col = div().flex().flex_col().flex_none().py(px(8.)).border_t_1().border_b_1().border_color(hsla(t.line)).bg(hsla(t.surface));
        if send.running {
            col = col
                .child(
                    div().flex().items_center().gap(px(8.)).px(px(14.)).child(status_glyph(send.status, t, 12.)).child(
                        div()
                            .id("panel-headline")
                            .role(Role::Status)
                            .aria_label(SharedString::from(send.headline.clone()))
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(send.headline.clone()),
                    ),
                )
                .child(div().px(px(14.)).text_size(px(12.)).text_color(hsla(t.muted_text)).child(send.detail.clone()));
        }
        // In automatic mode a source change can immediately start a manual
        // stream. Keep that action in the full window with its explanation.
        if send.automatic.is_some() {
            col = col.child(self.link("panel-source", Area::Send, "Źródło", crate::ui::route::source(route).to_owned(), t));
        } else {
            col = col.child(self.picker(Picker::Source, crate::ui::route::source(route), send, t, cx));
        }
        col = col.child(self.picker(Picker::Receiver, receiver, send, t, cx));
        if starting_input {
            col = col.child(
                div().id("panel-input-note").role(Role::Status).test_support().px(px(14.)).text_size(px(12.)).text_color(hsla(t.muted_text)).child(
                    format!("{} · Tylko wejście. Aby przesłać muzykę, wybierz dźwięk systemowy.", route.source.trim_start_matches("Default input: ")),
                ),
            );
        }
        if send.sending {
            col = col.child(
                div()
                    .id("panel-stream-volume")
                    .role(Role::Group)
                    .aria_label("Głośność transmisji")
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(14.))
                    .py(px(6.))
                    .child(div().text_size(px(12.)).child("Transmisja"))
                    .child(div().flex_1().child(Slider::new(&self.volume).accessibility_label("Send volume")))
                    .child(div().w(px(40.)).text_size(px(12.)).child(format!("{} %", send.volume_percent)))
                    .child(
                        self.button("panel-mute", if send.muted { "Włącz" } else { "Wycisz" }, Command::ToggleMute)
                            .ghost()
                            .toggled(send.muted)
                            .disabled(!send.can_mute),
                    ),
            );
        }
        col.child(
            div().px(px(14.)).pt(px(6.)).child(
                self.button("panel-toggle", action.clone(), send.toggle_command.clone())
                    .primary()
                    .icon(gpui_kit::component::Icon::default().data(include_bytes!("../../assets/icons/route-cast.svg")))
                    .w_full()
                    .h(px(38.))
                    .disabled(!send.toggle_enabled || self.model.read(cx).toggle_busy())
                    .accessibility_label(action),
            ),
        )
        .into_any_element()
    }

    fn apps(&self, cx: &App, t: &Tokens) -> Option<AnyElement> {
        let vm = apps_vm(self.model.read(cx).snapshot());
        let playing: Vec<_> = vm.apps.iter().filter(|a| a.playing).take(3).collect();
        if !vm.supported {
            return None;
        }
        let mut col = div().id("panel-apps").role(Role::Group).aria_label("Active apps").test_support().flex().flex_col();
        let count = vm.apps.iter().filter(|a| a.playing).count();
        let summary = match count {
            0 if vm.notice.is_some() => "Brak danych".to_owned(),
            0 => "Brak aktywnych aplikacji".to_owned(),
            _ => format!("Aktywne: {count}"),
        };
        col = col.flex_none().child(self.link("panel-mixer", Area::Apps, "Mikser aplikacji", summary, t));
        for (i, app) in playing.into_iter().enumerate() {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(42.))
                    .flex_none()
                    .px(px(14.))
                    .child(div().flex_1().min_w_0().truncate().child(app.name.clone()))
                    .child(div().text_size(px(12.)).text_color(hsla(t.muted_text)).child(if app.error.is_some() {
                        "Pominięto".to_owned()
                    } else if app.muted {
                        "Wyciszono".to_owned()
                    } else {
                        format!("{} %", app.volume_percent)
                    }))
                    .child(
                        self.button(&format!("panel-app-mute-{i}"), if app.muted { "Włącz" } else { "Wycisz" }, app.mute.clone())
                            .ghost()
                            .border_1()
                            .border_color(hsla(t.line))
                            .rounded(px(8.))
                            .text_color(hsla(t.text))
                            .toggled(app.muted),
                    ),
            );
        }
        Some(col.into_any_element())
    }
}

impl Render for MenuBarPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Tokens { window: 0x202a40ff, surface: 0x121a2cff, line: 0x35415bff, text: 0xf2f5ffff, ..Tokens::standard(true) };
        let (send, needs_look) = {
            let m = self.model.read(cx);
            (send_vm(m.snapshot()), m.feed().needs_look())
        };
        let route = route_vm(self.model.read(cx).snapshot(), &send);
        let model = self.model.clone();
        div()
            .id("menu-bar-panel")
            .role(Role::Dialog)
            .aria_label("Audio Suite")
            .test_support()
            // The window's shortcuts (the ⌘↩ and ⌘, shown here) bind in
            // the `AudioSuite` context.
            .key_context("AudioSuite AudioSuitePanel")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, action: &RunKey, _, cx| run_from_panel(action.0.clone(), &this.model, cx)))
            .on_key_down(|event, _, cx| {
                if event.keystroke.key == "escape" {
                    close(cx);
                }
            })
            .size_full()
            .font_family("Avenir Next")
            .rounded(px(17.))
            .border_1()
            .border_color(hsla(t.line))
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(hsla(t.window))
            .text_size(px(13.))
            .text_color(hsla(t.text))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(52.))
                    .flex_none()
                    .px(px(14.))
                    .border_b_1()
                    .border_color(hsla(t.line))
                    .child(div().flex_1().font_weight(gpui::FontWeight::SEMIBOLD).text_size(px(16.)).child("Audio Suite"))
                    .when(route.local, |d| {
                        d.child(
                            div()
                                .id("panel-local")
                                .role(Role::Status)
                                .aria_label("This Mac")
                                .test_support()
                                .text_size(px(11.))
                                .px(px(10.))
                                .py(px(5.))
                                .rounded_full()
                                .bg(hsla(0xdcf8eeff))
                                .text_color(hsla(0x08765aff))
                                .child("●  Ten Mac"),
                        )
                    })
                    .child(Button::new("panel-close").label("×").accessibility_label("Zamknij").ghost().text_color(hsla(t.accent_text)).on_click(
                        |_, _, cx| {
                            close(cx);
                        },
                    )),
            )
            .child(
                div()
                    .id("panel-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .child(self.bluetooth_section(&t, cx))
                    .when(route.has_output, |d| {
                        d.child(
                            div()
                                .id("panel-output")
                                .role(Role::Link)
                                .aria_label(SharedString::from(route.output.clone()))
                                .test_support()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .h(px(48.))
                                .px(px(16.))
                                .flex_none()
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| open_main_on(Area::Devices, &this.model, cx)))
                                .child(
                                    div().bg(hsla(t.selection)).p(px(6.)).rounded(px(9.)).child(
                                        gpui_kit::component::Icon::default()
                                            .data(include_bytes!("../../assets/icons/route-speaker.svg"))
                                            .size(px(18.))
                                            .text_color(hsla(t.accent)),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(div().truncate().font_weight(gpui::FontWeight::BOLD).child(route.output.clone()))
                                        .child(div().text_size(px(12.)).text_color(hsla(t.muted_text)).child("Wyjście Maca")),
                                )
                                .child(div().text_color(hsla(t.accent)).child("Zmień")),
                        )
                        .child(
                            div()
                                .id("panel-mac-volume")
                                .role(Role::Group)
                                .aria_label("Głośność Maca")
                                .test_support()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .px(px(14.))
                                .py(px(6.))
                                .child(div().w(px(130.)).font_weight(gpui::FontWeight::SEMIBOLD).child("Głośność Maca"))
                                .child(div().flex_1().child(self.sound.read(cx).volume_control(route.volume_percent, &t))),
                        )
                    })
                    .children(self.apps(cx, &t))
                    .child(self.stream_header(&send, &route, &t, cx))
                    .when(self.stream_expanded, |d| d.child(self.stream(&send, &route, &t, cx)))
                    .child(div().h(px(8.)).flex_none())
                    .child(self.link("panel-listen", Area::Receive, "Odbieranie", "", &t))
                    .child(self.link("panel-devices", Area::Devices, "Urządzenia", "", &t))
                    .child(self.link("panel-network", Area::Network, "Sieć", "", &t))
                    .child(self.link(
                        "panel-activity",
                        Area::Activity,
                        "Aktywność",
                        if needs_look > 0 { needs_look.to_string() } else { String::new() },
                        &t,
                    ))
                    .child(self.link("panel-settings", Area::Settings, "Ustawienia", "", &t))
                    .child(
                        div().px(px(16.)).h(px(42.)).flex_none().flex().items_center().justify_end().child(
                            Button::new("panel-open")
                                .label("Pełne okno")
                                .small()
                                .ghost()
                                .text_color(hsla(t.accent_text))
                                .on_click(move |_, _, cx| open_main_on(Area::Send, &model, cx)),
                        ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_sits_under_the_icon_and_stays_on_the_screen() {
        let icon = icon_bounds(2400., 0., 60., 74., 2.);
        assert_eq!(icon.origin.x, px(1200.));
        assert_eq!(icon.size.height, px(37.));
        let origin = panel_origin(icon, px(1728.));
        assert_eq!(origin.x, px(1200. + 15. - PANEL_WIDTH / 2.), "centred under the icon");
        assert_eq!(origin.y, px(37. + GAP), "just below the menu bar");
        let right = panel_origin(icon_bounds(3400., 0., 60., 74., 2.), px(1728.));
        assert_eq!(right.x, px(1728. - PANEL_WIDTH - MARGIN), "kept off the right edge");
        let left = panel_origin(icon_bounds(10., 0., 40., 48., 2.), px(1728.));
        assert_eq!(left.x, px(MARGIN), "kept off the left edge");
    }

    fn screen(id: u32, x: f32, width: f32, height: f32, scale: f64) -> Screen {
        Screen { id, frame: Bounds { origin: point(px(x), px(0.)), size: size(px(width), px(height)) }, scale }
    }

    #[test]
    fn the_panel_opens_on_the_display_whose_menu_bar_was_clicked() {
        // A Retina laptop (primary), a 1× monitor to its right and one to
        // its left: each has its own menu bar and icon.
        let screens = [screen(1, 0., 1512., 982., 2.), screen(2, 1512., 1920., 1080., 1.), screen(3, -1920., 1920., 1080., 1.)];

        // The laptop's icon: 2× pixels, the primary display.
        let laptop = place((2400., 0., 60., 74.), Some(point(px(1210.), px(10.))), &screens);
        assert_eq!(laptop, Placement { display: Some(1), origin: point(px(1200. + 15. - PANEL_WIDTH / 2.), px(37. + GAP)) });

        // The right monitor's icon, 1700 pt into it, reported in its 1×
        // pixels: on that display, from its own left edge, at its scale.
        let right = place((3212., 0., 30., 24.), Some(point(px(3220.), px(12.))), &screens);
        assert_eq!(right, Placement { display: Some(2), origin: point(px(1700. + 15. - PANEL_WIDTH / 2.), px(24. + GAP)) });

        // The left monitor (negative coordinates), near its right edge: kept
        // on it.
        let left = place((-40., 0., 30., 24.), Some(point(px(-30.), px(12.))), &screens);
        assert_eq!(left, Placement { display: Some(3), origin: point(px(1920. - PANEL_WIDTH - MARGIN), px(24. + GAP)) });

        // No pointer: the primary display.
        assert_eq!(place((2400., 0., 60., 74.), None, &screens).display, Some(1));
    }
}
