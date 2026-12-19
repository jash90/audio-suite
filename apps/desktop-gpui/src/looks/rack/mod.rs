//! The W2 "Rack" look, the default: the app as a 19-inch rack of hardware
//! units. A master unit stays on top (the one status display, ⌘K key, the
//! power key); below it two columns of units scroll, one unit per job:
//! TX-192 sends, SYS-1 holds the driver and the settings, LG-1 prints the
//! activity, and expansion units host the other areas' shared forms
//! (`ui::forms`). Every knob, fader, lever and key is a drawn control from
//! `ui::draw` with its own accessibility role, label and value.
//!
//! Progressive disclosure: what is used every day is on the plates; the
//! rest waits behind a unit's Details key. The transmitter's Details add
//! its readouts and the SA-64 analyzer; SYS-1, RX-2, MX-5 and NW-1 open on
//! their key. Problems, permissions and the driver's action are never
//! behind one.
//!
//! Logic-free: everything comes from the view models and every action is a
//! [`Command`]. ⌘1…⌘7 scroll to the area's unit, open it and focus it.

mod parts;
mod units;
pub mod palette;

use gpui::{div, prelude::*, px, App, Context, Entity, FocusHandle, Role, ScrollHandle, Subscription, WeakEntity, Window};
use gpui_kit::TestSupportExt as _;

use crate::core::command::{Area, Command};
use crate::core::look_id::LookId;
use crate::looks::{Look, LookView};
use crate::ui::draw::motion;
use crate::ui::levels::LevelMeter;
use crate::ui::model::{AppModel, ModelEvent};
use crate::ui::theme::{hsla, tokens, Tokens};

use palette::RackPalette;

pub struct RackLook;

impl Look for RackLook {
    fn id(&self) -> LookId {
        LookId::Rack
    }

    fn tokens(&self, dark: bool) -> Tokens {
        RackPalette::new(dark).tokens()
    }

    fn build(&self, model: Entity<AppModel>, window: &mut Window, cx: &mut App) -> LookView {
        let view = cx.new(|cx| Rack::new(model, window, cx));
        let focus = view.read(cx).focus.clone();
        LookView { view: view.into(), focus }
    }
}

/// Which column a unit sits in, and its place there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Column {
    Left,
    Right,
}

/// Where an area's unit is: (column, index in the column).
pub(crate) fn unit_place(area: Area) -> (Column, usize) {
    match area {
        Area::Send => (Column::Left, 0),
        // The analyzer, when its Details are on, comes after it.
        Area::Settings => (Column::Left, 1),
        Area::Activity => (Column::Right, 0),
        Area::Receive => (Column::Right, 1),
        Area::Apps => (Column::Right, 2),
        Area::Devices => (Column::Right, 3),
        Area::Network => (Column::Right, 4),
    }
}

/// Units that are closed until their Details key (or ⌘1…⌘7) opens them;
/// Devices starts open (moving headphones is an everyday job).
pub(crate) const COLLAPSIBLE: [Area; 5] = [Area::Settings, Area::Receive, Area::Apps, Area::Devices, Area::Network];
const OPEN_AT_START: [Area; 1] = [Area::Devices];

pub struct Rack {
    pub(crate) model: Entity<AppModel>,
    pub(crate) vu: Entity<units::MeterView>,
    pub(crate) bars: Entity<units::MeterView>,
    // The shared forms (`ui::forms`) the units host: a look never rebuilds
    // an area's controls.
    pub(crate) listen_form: Entity<crate::ui::forms::listen::ListenForm>,
    pub(crate) network_form: Entity<crate::ui::forms::network::NetworkForm>,
    pub(crate) apps_form: Entity<crate::ui::forms::apps::AppsForm>,
    pub(crate) sound_form: Entity<crate::ui::forms::sound::SoundForm>,
    pub(crate) mic_meter: Entity<crate::ui::forms::mic_meter::MicMeter>,
    focus: FocusHandle,
    /// One focus target per area's unit (⌘1…⌘7).
    pub(crate) unit_focus: Vec<(Area, FocusHandle)>,
    left: ScrollHandle,
    right: ScrollHandle,
    /// The unit ⌘1…⌘7 last went to; it keeps a ring until Escape.
    pub(crate) spot: Option<Area>,
    /// The transmitter's Details: its readouts and the analyzer.
    pub(crate) details: bool,
    /// The units that open on a key ([`COLLAPSIBLE`]) and are open now.
    pub(crate) open: Vec<Area>,
    pub(crate) this: WeakEntity<Rack>,
    _subscriptions: Vec<Subscription>,
}

impl Rack {
    fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let meter = cx.new(|cx| LevelMeter::new(model.clone(), cx));
        let vu = cx.new(|cx| units::MeterView::new(meter.clone(), units::MeterKind::Vu, cx));
        let bars = cx.new(|cx| units::MeterView::new(meter.clone(), units::MeterKind::Bars, cx));
        let listen_form = cx.new(|cx| crate::ui::forms::listen::ListenForm::new(model.clone(), window, cx));
        let network_form = cx.new(|cx| crate::ui::forms::network::NetworkForm::new(model.clone(), window, cx));
        let apps_form = cx.new(|cx| crate::ui::forms::apps::AppsForm::new(model.clone(), crate::core::apps_area::NOTE, window, cx));
        let sound_form = cx.new(|cx| crate::ui::forms::sound::SoundForm::new(model.clone(), window, cx));
        let mic_meter = cx.new(|cx| crate::ui::forms::mic_meter::MicMeter::new(model.clone(), cx));
        let subscriptions = vec![
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.subscribe_in(&model, window, Self::on_intent),
            // Reduce Motion is read again whenever the window comes forward.
            cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    motion::follow_system(cx);
                }
            }),
        ];
        Self {
            model,
            vu,
            bars,
            listen_form,
            network_form,
            apps_form,
            sound_form,
            mic_meter,
            focus: cx.focus_handle(),
            unit_focus: Area::ALL.iter().map(|a| (*a, cx.focus_handle())).collect(),
            left: ScrollHandle::new(),
            right: ScrollHandle::new(),
            spot: None,
            details: false,
            open: OPEN_AT_START.to_vec(),
            this: cx.entity().downgrade(),
            _subscriptions: subscriptions,
        }
    }

    /// The unit's body shows: always for a unit without a Details key.
    pub(crate) fn is_open(&self, area: Area) -> bool {
        !COLLAPSIBLE.contains(&area) || self.open.contains(&area)
    }

    pub(crate) fn toggle(&mut self, area: Area) {
        if let Some(at) = self.open.iter().position(|a| *a == area) {
            self.open.remove(at);
        } else {
            self.open.push(area);
        }
    }

    pub(crate) fn focus_for(&self, area: Area) -> &FocusHandle {
        &self.unit_focus.iter().find(|(a, _)| *a == area).expect("every area has a unit").1
    }

    fn on_intent(&mut self, _: &Entity<AppModel>, event: &ModelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ModelEvent::Intent(command) = event else { return };
        match command {
            Command::Navigate(area) => {
                self.spot = Some(*area);
                if !self.is_open(*area) {
                    self.open.push(*area);
                }
                let (column, index) = unit_place(*area);
                match column {
                    Column::Left => self.left.scroll_to_item(index),
                    Column::Right => self.right.scroll_to_item(index),
                }
                window.focus(&self.focus_for(*area).clone(), cx);
            }
            Command::Cancel => {
                self.spot = None;
                window.focus(&self.focus.clone(), cx);
            }
            // The rest is on the units' own controls and in ⌘K.
            _ => return,
        }
        cx.notify();
    }
}

impl Render for Rack {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = RackPalette::new(tokens(cx).dark);
        let frame = units::Frame::read(self, cx);
        let master = units::master(self, &frame, &p, window, cx);
        let left = units::left_units(self, &frame, &p, window, cx);
        let right = units::right_units(self, &frame, &p, window, cx);
        let column = |id: &'static str, label: &'static str, handle: &ScrollHandle, units: Vec<gpui::AnyElement>| {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .child(parts::rail(&p))
                .child(
                    div()
                        .id(id)
                        .role(Role::Group)
                        .aria_label(label)
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .overflow_y_scroll()
                        .track_scroll(handle)
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .pb(px(12.))
                        .children(units),
                )
                .child(parts::rail(&p))
        };
        div()
            .id("rack")
            .role(Role::Main)
            .aria_label("Audio Suite rack")
            .test_support()
            .key_context("AudioSuiteList")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(8.))
            .bg(hsla(p.cabinet))
            .child(div().flex().gap(px(4.)).child(parts::rail(&p)).child(div().flex_1().min_w_0().child(master)).child(parts::rail(&p)))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(px(8.))
                    .child(column("rack-left", "Sending units", &self.left, left))
                    .child(column("rack-right", "Activity and other units", &self.right, right)),
            )
    }
}

#[cfg(test)]
mod tests;
