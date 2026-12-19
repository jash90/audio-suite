//! The menu-bar panel: a left click on the icon opens a small borderless
//! window right under it (a right click keeps the native menu). It holds
//! what is wanted most often: the stream's state with Start/Stop, where it
//! goes and how loud, the apps playing now, and a way to each page of the
//! main window. It closes when it loses focus, on Escape, or after a link
//! opened the main window.

use gpui::{
    div, point, prelude::*, px, size, AnyElement, AnyWindowHandle, App, Bounds, Context, ElementId, Entity, FocusHandle, Global, Pixels,
    Point, Role, SharedString, Subscription, Window, WindowBounds, WindowKind, WindowOptions,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::TestSupportExt as _;

use crate::core::apps_area::apps_vm;
use crate::core::command::{Area, Command};
use crate::core::keymap::{display, shortcut_for};
use crate::core::status::Status;
use crate::core::view_model::{send_vm, status_bar_vm, SendVm};
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, tokens, Tokens};
use crate::ui::widgets::{run_command, status_glyph};

pub const PANEL_WIDTH: f32 = 360.;
pub const PANEL_HEIGHT: f32 = 560.;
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

/// The menu bar's screen scale (the tray reports physical pixels).
#[cfg(target_os = "macos")]
pub fn main_screen_scale() -> f64 {
    let Some(mtm) = objc2::MainThreadMarker::new() else { return 2. };
    let screens = objc2_app_kit::NSScreen::screens(mtm);
    // The first screen has the menu bar (the tray's frame is measured from it).
    screens.firstObject().map_or(2., |s| s.backingScaleFactor())
}

#[cfg(not(target_os = "macos"))]
pub fn main_screen_scale() -> f64 {
    1.
}

/// Opens the panel under the icon, or closes it when it is open.
pub fn toggle(icon: Bounds<Pixels>, cx: &mut App) {
    if close(cx) {
        return;
    }
    let Some(model) = cx.try_global::<crate::ui::model::GlobalModel>().map(|g| g.0.clone()) else { return };
    let screen_width = cx.primary_display().map_or(px(1440.), |d| d.bounds().size.width);
    let origin = panel_origin(icon, screen_width);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin, size: size(px(PANEL_WIDTH), px(PANEL_HEIGHT)) })),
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
    close(cx);
    crate::ui::app::open_main_window(cx);
    model.update(cx, |m, cx| m.run(Command::Navigate(area), cx));
}

pub struct MenuBarPanel {
    model: Entity<AppModel>,
    volume: Entity<SliderState>,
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
            // A click anywhere else closes it, as a menu-bar extra does.
            cx.observe_window_activation(window, |_, window, cx| {
                if !window.is_window_active() {
                    cx.defer(|cx| {
                        close(cx);
                    });
                }
            }),
        ];
        Self { model, volume, volume_dragging: false, focus, _subscriptions: subscriptions }
    }

    fn button(&self, id: &str, label: impl Into<SharedString>, command: Command) -> Button {
        let model = self.model.clone();
        Button::new(ElementId::Name(id.to_owned().into())).label(label.into()).small().on_click(move |_, _, cx| run_command(&model, command.clone(), cx))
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
            .px(px(14.))
            .hover(|d| d.bg(hsla(t.hover)))
            .on_click(move |_, _, cx| open_main_on(area, &model, cx))
            .child(div().flex_1().child(label))
            .child(div().text_color(hsla(t.muted_text)).child(value))
            .child(div().text_color(hsla(t.muted_text)).child("›"))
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

    fn stream(&self, send: &SendVm, t: &Tokens) -> AnyElement {
        let keys = shortcut_for(&Command::ToggleSending).map(display).unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .px(px(14.))
            .py(px(12.))
            .border_b_1()
            .border_color(hsla(t.line))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(status_glyph(send.status, t, 12.))
                    .child(
                        div()
                            .id("panel-headline")
                            .role(Role::Status)
                            .aria_label(SharedString::from(send.headline.clone()))
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(send.headline.clone()),
                    ),
            )
            .child(div().text_size(px(12.)).text_color(hsla(t.muted_text)).child(send.detail.clone()))
            .child(
                self.button("panel-toggle", format!("{}  {keys}", send.toggle_label), send.toggle_command.clone())
                    .primary()
                    .w_full()
                    .disabled(!send.toggle_enabled)
                    .accessibility_label(send.toggle_label.clone()),
            )
            .into_any_element()
    }

    fn send_to(&self, send: &SendVm, t: &Tokens) -> AnyElement {
        let mut col = div().id("panel-send-to").role(Role::Group).aria_label("Send to").test_support().flex().flex_col();
        col = col.child(Self::section("Send to", t));
        for (i, receiver) in send.receivers.iter().enumerate() {
            let model = self.model.clone();
            let command = receiver.command.clone();
            col = col.child(
                div()
                    .id(ElementId::Name(format!("panel-receiver-{i}").into()))
                    .role(Role::RadioButton)
                    .aria_label(SharedString::from(receiver.label.clone()))
                    .aria_selected(receiver.selected)
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(28.))
                    .px(px(14.))
                    .when(receiver.selected, |d| d.bg(hsla(t.selection)))
                    .hover(|d| d.bg(hsla(t.hover)))
                    .on_click(move |_, _, cx| run_command(&model, command.clone(), cx))
                    .child(div().w(px(12.)).text_color(hsla(t.accent_text)).child(if receiver.selected { "●" } else { "○" }))
                    .child(div().flex_1().min_w_0().truncate().child(receiver.label.clone())),
            );
        }
        col.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(14.))
                .py(px(6.))
                .child(div().text_size(px(12.)).text_color(hsla(t.muted_text)).child("Volume"))
                .child(div().flex_1().child(Slider::new(&self.volume).accessibility_label("Send volume")))
                .child(div().w(px(40.)).pl(px(6.)).text_size(px(12.)).child(format!("{} %", send.volume_percent)))
                .child(self.button("panel-mute", if send.muted { "Unmute" } else { "Mute" }, Command::ToggleMute).ghost().toggled(send.muted).disabled(!send.can_mute)),
        )
        .into_any_element()
    }

    fn apps(&self, cx: &App, t: &Tokens) -> Option<AnyElement> {
        let vm = apps_vm(self.model.read(cx).snapshot());
        let playing: Vec<_> = vm.apps.iter().filter(|a| matches!(a.state, "Playing" | "Processed")).take(3).collect();
        if !vm.supported || playing.is_empty() {
            return None;
        }
        let mut col = div().id("panel-apps").role(Role::Group).aria_label("Apps playing now").test_support().flex().flex_col();
        col = col.child(Self::section("Apps playing now", t));
        for (i, app) in playing.into_iter().enumerate() {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(28.))
                    .px(px(14.))
                    .child(div().flex_1().min_w_0().truncate().child(app.name.clone()))
                    .child(div().text_size(px(12.)).text_color(hsla(t.muted_text)).child(if app.muted { "Muted".to_owned() } else { format!("{} %", app.volume_percent) }))
                    .child(self.button(&format!("panel-app-mute-{i}"), if app.muted { "Unmute" } else { "Mute" }, app.mute.clone()).ghost().toggled(app.muted)),
            );
        }
        Some(col.into_any_element())
    }
}

impl Render for MenuBarPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (send, bar, needs_look) = {
            let m = self.model.read(cx);
            (send_vm(m.snapshot()), status_bar_vm(m.snapshot()), m.feed().needs_look())
        };
        let value = |label: &str| bar.items.iter().find(|i| i.label == label).map(|i| i.value.clone()).unwrap_or_default();
        let model = self.model.clone();
        let activity = if needs_look > 0 { crate::core::activity::needs_look_label(needs_look) } else { "Nothing needs a look".to_owned() };
        let worst = (needs_look > 0).then_some(Status::Attention);
        div()
            .id("menu-bar-panel")
            .role(Role::Dialog)
            .aria_label("Audio Suite")
            .test_support()
            .key_context("AudioSuitePanel")
            .track_focus(&self.focus)
            .on_key_down(|event, _, cx| {
                if event.keystroke.key == "escape" {
                    close(cx);
                }
            })
            .size_full()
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
                    .h(px(40.))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(hsla(t.line))
                    .child(div().flex_1().font_weight(gpui::FontWeight::SEMIBOLD).child("Audio Suite"))
                    .child(
                        Button::new("panel-open")
                            .label("Open window")
                            .small()
                            .ghost()
                            .on_click(move |_, _, cx| open_main_on(Area::Send, &model, cx)),
                    ),
            )
            .child(
                div()
                    .id("panel-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .child(self.stream(&send, &t))
                    .child(self.send_to(&send, &t))
                    .children(self.apps(cx, &t))
                    .child(Self::section("More", &t))
                    .child(self.link("panel-listen", Area::Receive, "Listen", value("Listen"), &t))
                    .child(self.link("panel-devices", Area::Devices, "Bluetooth between Macs", "", &t))
                    .child(self.link("panel-network", Area::Network, "Network", value("Network"), &t))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(div().w(px(14.)))
                            .children(worst.map(|s| status_glyph(s, &t, 10.)))
                            .child(div().flex_1().child(self.link("panel-activity", Area::Activity, "Activity", activity, &t))),
                    )
                    .child(self.link("panel-settings", Area::Settings, "Settings", shortcut_for(&Command::Navigate(Area::Settings)).map(display).unwrap_or_default(), &t)),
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
}
