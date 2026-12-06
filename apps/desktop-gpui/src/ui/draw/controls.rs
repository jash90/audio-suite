//! Drawn controls that are still real controls: a knob, a fader, a detent
//! knob with clickable legends, a lever switch and a key cap. Each is one
//! focusable `div` with an id, an AccessKit role, name and value (so
//! VoiceOver and the headless tests see it), keys, and a `canvas` child
//! that draws it. Drag state and commit-on-release live here, not in the
//! look; a look passes the value and a callback and draws nothing itself.
//!
//! Keys: arrows step, Page Up / Page Down step ten, Home / End jump to the
//! ends; Space and Return press keys and flip switches. Every drag has a
//! key and an accessibility action with the same result (WCAG 2.5.7).

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::accesskit::ActionData;
use gpui::{
    canvas, div, linear_color_stop, linear_gradient, prelude::*, px, AccessibleAction, AnyElement, App, BoxShadow,
    Bounds, DragMoveEvent, ElementId, Empty, EntityId, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    Orientation, Pixels, Role, SharedString, Toggled, Window,
};
use gpui_kit::TestSupportExt as _;

use crate::ui::draw::geometry::{key_move, knob_angle, polar, ValueRange, KNOB_START, KNOB_SWEEP};
use crate::ui::draw::paint;
use crate::ui::theme::hsla;

/// Called with the new value when the user commits one (release, key,
/// accessibility action, legend click).
pub type OnChange = Rc<dyn Fn(f32, &mut Window, &mut App)>;
/// Called when a key is pressed, or with the new state of a switch.
pub type OnPress = Rc<dyn Fn(&mut Window, &mut App)>;

/// The colours a drawn control uses (`0xRRGGBBAA`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlColors {
    /// The cap's light and dark ends (a two-stop gradient).
    pub cap_light: u32,
    pub cap_dark: u32,
    /// The pointer line and the value arc.
    pub mark: u32,
    /// The scale ticks, a fader's slot, an unlit arc.
    pub scale: u32,
    /// Legend text.
    pub legend: u32,
    /// The selected legend.
    pub legend_on: u32,
    /// The focus ring (≥ 3:1 against the panel).
    pub focus: u32,
}

/// A 2 px focus ring that does not take space and is not clipped by the
/// control's own bounds.
pub fn focus_ring(color: u32) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(0.), hsla(color)).spread_radius(px(2.))]
}

/// A raised part: a hard drop edge and a soft shadow.
pub fn raised(depth: f32) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(depth), hsla(0x000000cc)),
        BoxShadow::new(px(0.), px(depth * 2.0), hsla(0x00000066)).blur_radius(px(depth * 3.0)),
    ]
}

/// A recess: inner shadow at the top, a light lip below.
pub fn inset(depth: f32, lip: u32) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(depth), hsla(0x000000b3)).blur_radius(px(depth * 2.5)).inset(),
        BoxShadow::new(px(0.), px(1.), hsla(lip)),
    ]
}

/// A glow behind a lit element: stacked soft shadows (GPUI has no blur
/// filter or radial gradient, so layered alpha stands in for one).
pub fn glow(color: u32, radius: f32) -> Vec<BoxShadow> {
    let soft = (color & 0xffffff00) | 0x66;
    let faint = (color & 0xffffff00) | 0x2e;
    vec![
        BoxShadow::new(px(0.), px(0.), hsla(soft)).blur_radius(px(radius * 0.5)),
        BoxShadow::new(px(0.), px(0.), hsla(faint)).blur_radius(px(radius)).spread_radius(px(radius * 0.2)),
    ]
}

// MARK: - Knob and fader

/// What a [`Dial`] looks like.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DialStyle {
    /// A round knob `size` px across; drag up or down to turn.
    Knob,
    /// A vertical fader `size` px wide and `length` px tall.
    Fader { length: f32 },
}

/// Per-control state across frames, keyed by the control's id.
struct DialState {
    focus: FocusHandle,
    /// Where a pointer drag began: `(y, value)`.
    drag_from: Option<(f32, f32)>,
    preview: Preview,
    /// The drawing's bounds (set at prepaint), for pointer maths.
    bounds: Option<Bounds<Pixels>>,
}

/// The value shown while dragging, or just after a commit until the
/// model's value catches up (`until`), so the knob does not jump back.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Preview {
    value: Option<f32>,
    /// The model's value when the commit was made.
    base: f32,
    until: Option<Instant>,
}

impl Preview {
    /// How long a committed value is shown while the model catches up.
    const SETTLE: Duration = Duration::from_millis(1500);

    /// The value to draw: a drag or a fresh commit, else the model's.
    fn shown(&mut self, value: f32) -> f32 {
        if let (Some(_), Some(until)) = (self.value, self.until) {
            if value != self.base || Instant::now() > until {
                *self = Self::default();
            }
        }
        self.value.unwrap_or(value)
    }

    /// Holds `committed` on screen until the model reports a change.
    fn hold(&mut self, committed: f32, model_value: f32) {
        *self = Self { value: Some(committed), base: model_value, until: Some(Instant::now() + Self::SETTLE) };
    }

    /// Shows a value being dragged (no time limit).
    fn drag(&mut self, value: f32) {
        *self = Self { value: Some(value), base: 0.0, until: None };
    }

    fn dragging(&self) -> Option<f32> {
        self.value.filter(|_| self.until.is_none())
    }
}

#[derive(Clone)]
struct DialDrag(EntityId);

impl Render for DialDrag {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A knob or fader: an accessible slider.
#[derive(IntoElement)]
pub struct Dial {
    id: ElementId,
    label: SharedString,
    value: f32,
    range: ValueRange,
    style: DialStyle,
    size: f32,
    value_text: Option<SharedString>,
    colors: ControlColors,
    disabled: bool,
    on_change: Option<OnChange>,
}

impl Dial {
    pub fn knob(id: impl Into<ElementId>, label: impl Into<SharedString>, value: f32, range: ValueRange) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            value,
            range,
            style: DialStyle::Knob,
            size: 44.0,
            value_text: None,
            colors: ControlColors {
                cap_light: 0x5c5e63ff,
                cap_dark: 0x1b1c1eff,
                mark: 0xffb020ff,
                scale: 0x8a8a8eff,
                legend: 0xa8a395ff,
                legend_on: 0xece6d5ff,
                focus: 0x64f3ffff,
            },
            disabled: false,
            on_change: None,
        }
    }

    pub fn fader(id: impl Into<ElementId>, label: impl Into<SharedString>, value: f32, range: ValueRange) -> Self {
        Self { style: DialStyle::Fader { length: 120.0 }, size: 28.0, ..Self::knob(id, label, value, range) }
    }

    /// A knob's diameter, or a fader's width.
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    /// A fader's travel.
    pub fn length(mut self, length: f32) -> Self {
        if let DialStyle::Fader { .. } = self.style {
            self.style = DialStyle::Fader { length };
        }
        self
    }

    /// What VoiceOver reads as the value ("80 %", "Opus 128").
    pub fn value_text(mut self, text: impl Into<SharedString>) -> Self {
        self.value_text = Some(text.into());
        self
    }

    pub fn colors(mut self, colors: ControlColors) -> Self {
        self.colors = colors;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_change(mut self, on_change: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(on_change));
        self
    }

    fn box_size(&self) -> (f32, f32) {
        match self.style {
            DialStyle::Knob => (self.size, self.size),
            DialStyle::Fader { length } => (self.size, length),
        }
    }
}

impl RenderOnce for Dial {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_, cx| DialState {
            focus: cx.focus_handle(),
            drag_from: None,
            preview: Preview::default(),
            bounds: None,
        });
        let (shown, focus) = state.update(cx, |s, _| (s.preview.shown(self.value), s.focus.clone()));
        let focused = focus.is_focused(window);
        let range = self.range;
        let style = self.style;
        let model_value = self.value;
        let disabled = self.disabled;
        let on_change = self.on_change.clone();
        // Commits `value` (snapped), shows it until the model catches up.
        let commit = {
            let state = state.clone();
            move |value: f32, window: &mut Window, cx: &mut App| {
                let value = range.snap(value);
                state.update(cx, |s, cx| {
                    s.drag_from = None;
                    s.preview.hold(value, model_value);
                    cx.notify();
                });
                if let Some(on_change) = &on_change {
                    on_change(value, window, cx);
                }
            }
        };
        let commit = Rc::new(commit);
        let state_id = state.entity_id();
        let (width, height) = self.box_size();
        let text = self.value_text.clone().unwrap_or_else(|| format!("{}", range.snap(shown)).into());
        let colors = self.colors;
        let fraction = range.fraction(shown);

        let el = div()
            .id(self.id.clone())
            .role(Role::Slider)
            .aria_label(self.label.clone())
            .aria_numeric_value(f64::from(range.snap(shown)))
            .aria_min_numeric_value(f64::from(range.min))
            .aria_max_numeric_value(f64::from(range.max))
            .aria_numeric_value_step(f64::from(range.key_step()))
            .aria_value(text)
            .aria_orientation(Orientation::Vertical)
            .test_support()
            .track_focus(&focus)
            .tab_index(0)
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(height))
            .when(matches!(style, DialStyle::Knob), |d| d.rounded_full())
            .when(matches!(style, DialStyle::Fader { .. }), |d| d.rounded(px(4.)))
            .when(focused, |d| d.shadow(focus_ring(colors.focus)))
            .when(disabled, |d| d.opacity(0.5))
            .child(
                canvas(
                    {
                        let state = state.clone();
                        move |bounds, _, cx| state.update(cx, |s, _| s.bounds = Some(bounds))
                    },
                    move |bounds, _, window, _| match style {
                        DialStyle::Knob => paint_knob(window, bounds, fraction, &colors),
                        DialStyle::Fader { .. } => paint_fader(window, bounds, fraction, &colors),
                    },
                )
                .size_full(),
            );
        if disabled {
            return el;
        }
        let step = {
            let commit = commit.clone();
            let state = state.clone();
            move |key: &str, window: &mut Window, cx: &mut App| -> bool {
                let Some(movement) = key_move(key) else { return false };
                let base = state.update(cx, |s, _| s.preview.shown(model_value));
                commit(range.apply(base, movement), window, cx);
                true
            }
        };
        let step = Rc::new(step);
        el.on_a11y_action(AccessibleAction::Increment, {
            let step = step.clone();
            move |_, window, cx| {
                step("up", window, cx);
            }
        })
        .on_a11y_action(AccessibleAction::Decrement, {
            let step = step.clone();
            move |_, window, cx| {
                step("down", window, cx);
            }
        })
        .on_a11y_action(AccessibleAction::SetValue, {
            let commit = commit.clone();
            move |data, window, cx| {
                if let Some(ActionData::NumericValue(value)) = data {
                    if value.is_finite() {
                        commit(*value as f32, window, cx);
                    }
                }
            }
        })
        .on_key_down({
            let step = step.clone();
            move |event: &KeyDownEvent, window, cx| {
                if !event.keystroke.modifiers.modified() && step(&event.keystroke.key, window, cx) {
                    cx.stop_propagation();
                }
            }
        })
        .on_mouse_down(MouseButton::Left, {
            let state = state.clone();
            let focus = focus.clone();
            move |event: &MouseDownEvent, window, cx| {
                window.focus(&focus, cx);
                let y = f32::from(event.position.y);
                state.update(cx, |s, cx| {
                    let from = s.preview.shown(model_value);
                    s.drag_from = Some((y, from));
                    // A fader jumps to where it was pressed.
                    if let (DialStyle::Fader { .. }, Some(b)) = (style, s.bounds) {
                        s.preview.drag(fader_value(range, b, y));
                    }
                    cx.notify();
                });
            }
        })
        .on_drag(DialDrag(state_id), |drag, _, _, cx| {
            cx.stop_propagation();
            cx.new(|_| drag.clone())
        })
        .on_drag_move({
            let state = state.clone();
            move |event: &DragMoveEvent<DialDrag>, _, cx| {
                if event.drag(cx).0 != state_id {
                    return;
                }
                let y = f32::from(event.event.position.y);
                state.update(cx, |s, cx| {
                    let Some((start_y, start)) = s.drag_from else { return };
                    let value = match (style, s.bounds) {
                        (DialStyle::Fader { .. }, Some(b)) => fader_value(range, b, y),
                        _ => range.drag_knob(start, start_y - y),
                    };
                    s.preview.drag(value);
                    cx.notify();
                });
            }
        })
        .on_mouse_up(MouseButton::Left, {
            let state = state.clone();
            let commit = commit.clone();
            move |_, window, cx| release(&state, model_value, &commit, window, cx)
        })
        .on_mouse_up_out(MouseButton::Left, {
            let state = state.clone();
            let commit = commit.clone();
            move |_, window, cx| release(&state, model_value, &commit, window, cx)
        })
    }
}

/// Ends a pointer drag: commits the dragged value if it changed.
fn release(
    state: &gpui::Entity<DialState>,
    model_value: f32,
    commit: &Rc<impl Fn(f32, &mut Window, &mut App)>,
    window: &mut Window,
    cx: &mut App,
) {
    let dragged = state.update(cx, |s, _| {
        let dragging = s.drag_from.take().is_some();
        dragging.then(|| s.preview.dragging()).flatten()
    });
    match dragged {
        Some(value) if value != model_value => commit(value, window, cx),
        Some(_) => state.update(cx, |s, cx| {
            s.preview = Preview::default();
            cx.notify();
        }),
        None => {}
    }
}

/// The fader's travel inside its bounds (the cap's half height off each
/// end), and the value at pointer height `y`.
fn fader_value(range: ValueRange, bounds: Bounds<Pixels>, y: f32) -> f32 {
    let (top, bottom) = fader_travel(bounds);
    range.fader_at(y, top, bottom)
}

const FADER_CAP: f32 = 16.0;

fn fader_travel(bounds: Bounds<Pixels>) -> (f32, f32) {
    let top = f32::from(bounds.origin.y) + FADER_CAP / 2.0;
    (top, top + f32::from(bounds.size.height) - FADER_CAP)
}

fn paint_knob(window: &mut Window, bounds: Bounds<Pixels>, fraction: f32, c: &ControlColors) {
    let (center, r) = paint::circle_in(bounds);
    // The scale: a thin arc over the sweep, the lit part up to the value.
    paint::arc(window, center, r - 1.0, KNOB_START, KNOB_START + KNOB_SWEEP, 1.5, c.scale);
    if fraction > 0.0 {
        paint::arc(window, center, r - 1.0, KNOB_START, knob_angle(fraction), 2.0, c.mark);
    }
    // The cap: a dark rim, a lit dome (two-stop gradient), a machined top.
    paint::disc(window, center, r - 4.0, hsla(0x000000cc));
    paint::disc(
        window,
        center,
        r - 5.0,
        linear_gradient(160., linear_color_stop(hsla(c.cap_light), 0.0), linear_color_stop(hsla(c.cap_dark), 1.0)),
    );
    paint::disc(
        window,
        center,
        (r - 5.0) * 0.72,
        linear_gradient(340., linear_color_stop(hsla(c.cap_light), 0.0), linear_color_stop(hsla(c.cap_dark), 1.0)),
    );
    // The pointer, with a faint glow under it.
    let angle = knob_angle(fraction);
    let glow = (c.mark & 0xffffff00) | 0x55;
    paint::needle(window, center, (r - 5.0) * 0.25, (r - 5.0) * 0.92, angle, 5.0, glow);
    paint::needle(window, center, (r - 5.0) * 0.25, (r - 5.0) * 0.92, angle, 2.5, c.mark);
}

fn paint_fader(window: &mut Window, bounds: Bounds<Pixels>, fraction: f32, c: &ControlColors) {
    let x = f32::from(bounds.center().x);
    let (top, bottom) = fader_travel(bounds);
    // The slot.
    paint::stroke(window, &[(x, top), (x, bottom)], 5.0, false, hsla(0x000000e6));
    paint::stroke(window, &[(x, top), (x, bottom)], 1.0, false, hsla(c.scale));
    // Scale ticks on the left.
    let left = f32::from(bounds.origin.x);
    for i in 0..=10 {
        let y = top + (bottom - top) * i as f32 / 10.0;
        let len = if i % 5 == 0 { 6.0 } else { 3.0 };
        paint::stroke(window, &[(left, y), (left + len, y)], 1.0, false, hsla(c.scale));
    }
    // The cap, with a lit index line.
    let y = bottom - (bottom - top) * fraction;
    let w = f32::from(bounds.size.width) * 0.42;
    let h = FADER_CAP / 2.0;
    paint::fill(window, &[(x - w, y - h + 1.0), (x + w, y - h + 1.0), (x + w, y + h + 1.0), (x - w, y + h + 1.0)], hsla(0x000000aa));
    paint::fill(
        window,
        &[(x - w, y - h), (x + w, y - h), (x + w, y + h), (x - w, y + h)],
        linear_gradient(180., linear_color_stop(hsla(c.cap_light), 0.0), linear_color_stop(hsla(c.cap_dark), 1.0)),
    );
    paint::stroke(window, &[(x - w + 2.0, y), (x + w - 2.0, y)], 2.0, false, hsla(c.mark));
}

// MARK: - Detent knob

/// A knob with named positions (a radio choice drawn as a knob): the knob
/// is a slider whose value reads as the position's name, and each legend
/// around it is a radio button that picks its position on click.
#[derive(IntoElement)]
pub struct DetentKnob {
    id: SharedString,
    label: SharedString,
    options: Vec<SharedString>,
    selected: usize,
    size: f32,
    colors: ControlColors,
    disabled: bool,
    on_change: Option<OnChange>,
}

impl DetentKnob {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, options: Vec<SharedString>, selected: usize) -> Self {
        let knob = Dial::knob("unused", "", 0.0, ValueRange::new(0.0, 1.0, 1.0));
        Self {
            id: id.into(),
            label: label.into(),
            options,
            selected,
            size: 40.0,
            colors: knob.colors,
            disabled: false,
            on_change: None,
        }
    }

    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub fn colors(mut self, colors: ControlColors) -> Self {
        self.colors = colors;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Called with the picked position's index.
    pub fn on_change(mut self, on_change: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(move |value: f32, window: &mut Window, cx: &mut App| {
            on_change(value.round().max(0.0) as usize, window, cx)
        }));
        self
    }

    /// Room for the legends around the knob, px.
    pub const LEGEND_WIDTH: f32 = 100.0;
    const LEGEND_HEIGHT: f32 = 16.0;
}

/// The left edge of a detent legend `width` wide whose point is `x` from
/// the knob's centre: left of the knob it ends there, right of it it starts
/// there, near the middle it is centred.
fn legend_left(x: f32, width: f32) -> f32 {
    if x < -1.0 {
        x - width
    } else if x > 1.0 {
        x
    } else {
        x - width / 2.0
    }
}

impl RenderOnce for DetentKnob {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let n = self.options.len().max(1);
        let last = (n - 1) as f32;
        let r = self.size / 2.0;
        // Legends on a ring around the knob, on its scale's angles.
        let ring = r + 10.0;
        let points: Vec<(f32, f32)> =
            (0..n).map(|i| polar((0.0, 0.0), ring, knob_angle(if last > 0.0 { i as f32 / last } else { 0.5 }))).collect();
        let half_h = Self::LEGEND_HEIGHT / 2.0;
        // Each legend's box, relative to the knob's centre: a legend left of
        // the knob ends at its point, one on the right starts there, one at
        // the top or bottom is centred on it (so two legends never overlap).
        let boxes: Vec<(f32, f32)> = points.iter().map(|&(x, y)| (legend_left(x, Self::LEGEND_WIDTH), y - half_h)).collect();
        let min_x = boxes.iter().map(|b| b.0).fold(-r, f32::min);
        let max_x = boxes.iter().map(|b| b.0 + Self::LEGEND_WIDTH).fold(r, f32::max);
        let min_y = boxes.iter().map(|b| b.1).fold(-r, f32::min);
        let max_y = boxes.iter().map(|b| b.1 + Self::LEGEND_HEIGHT).fold(r, f32::max);
        let width = max_x - min_x;
        let height = max_y - min_y;
        let origin = (-min_x, -min_y);
        let selected = self.selected.min(n - 1);
        let value_text = self.options.get(selected).cloned().unwrap_or_default();
        let mut knob = Dial::knob(
            ElementId::Name(format!("{}-knob", self.id).into()),
            self.label.clone(),
            selected as f32,
            ValueRange::new(0.0, last, 1.0),
        )
        .size(self.size)
        .colors(self.colors)
        .disabled(self.disabled)
        .value_text(value_text);
        if let Some(on_change) = self.on_change.clone() {
            knob = knob.on_change(move |v, window, cx| on_change(v, window, cx));
        }
        let colors = self.colors;
        let legends = self.options.iter().enumerate().map(|(i, option)| {
            let (x, _) = points[i];
            let (left, top) = boxes[i];
            // Legends on the left read toward the knob (right-aligned).
            let align_right = x < -1.0;
            let align_left = x > 1.0;
            let on = i == selected;
            let on_change = self.on_change.clone();
            div()
                .id(ElementId::Name(format!("{}-{i}", self.id).into()))
                .role(Role::RadioButton)
                .aria_label(SharedString::from(format!("{}: {option}", self.label)))
                .aria_selected(on)
                .test_support()
                .absolute()
                .left(px(origin.0 + left))
                .top(px(origin.1 + top))
                .w(px(Self::LEGEND_WIDTH))
                .h(px(Self::LEGEND_HEIGHT))
                .flex()
                .items_center()
                .when(align_right, |d| d.justify_end())
                .when(align_left, |d| d.justify_start())
                .when(!align_left && !align_right, |d| d.justify_center())
                .text_size(px(11.))
                .text_color(hsla(if on { colors.legend_on } else { colors.legend }))
                .when(on, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                .when(!self.disabled, |d| {
                    d.cursor_pointer().on_click(move |_, window, cx| {
                        if let Some(on_change) = &on_change {
                            on_change(i as f32, window, cx);
                        }
                    })
                })
                .child(div().truncate().child(option.clone()))
                .into_any_element()
        });
        div()
            .id(ElementId::Name(self.id.clone()))
            .role(Role::RadioGroup)
            .aria_label(self.label.clone())
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(height))
            .children(legends)
            .child(div().absolute().left(px(origin.0 - r)).top(px(origin.1 - r)).child(knob))
    }
}

// MARK: - Switch and key

/// What a lever runs when it is flipped (the new position).
type ToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// A lever switch: an accessible switch.
#[derive(IntoElement)]
pub struct LeverSwitch {
    id: ElementId,
    label: SharedString,
    on: bool,
    colors: ControlColors,
    disabled: bool,
    on_toggle: Option<ToggleHandler>,
}

impl LeverSwitch {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Self {
        let knob = Dial::knob("unused", "", 0.0, ValueRange::new(0.0, 1.0, 1.0));
        Self { id: id.into(), label: label.into(), on, colors: knob.colors, disabled: false, on_toggle: None }
    }

    pub fn colors(mut self, colors: ControlColors) -> Self {
        self.colors = colors;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Called with the new state.
    pub fn on_toggle(mut self, on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Rc::new(on_toggle));
        self
    }
}

impl RenderOnce for LeverSwitch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = window.use_keyed_state(self.id.clone(), cx, |_, cx| cx.focus_handle()).read(cx).clone();
        let focused = focus.is_focused(window);
        let on = self.on;
        let colors = self.colors;
        let toggle = self.on_toggle.clone().filter(|_| !self.disabled);
        div()
            .id(self.id.clone())
            .role(Role::Switch)
            .aria_label(self.label.clone())
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .test_support()
            .track_focus(&focus)
            .tab_index(0)
            .flex_none()
            .w(px(24.))
            .h(px(36.))
            .rounded(px(4.))
            .when(focused, |d| d.shadow(focus_ring(colors.focus)))
            .when(self.disabled, |d| d.opacity(0.5))
            // GPUI clicks a focused element on Space and Return.
            .when_some(toggle, |d, toggle| d.cursor_pointer().on_click(move |_, window, cx| toggle(!on, window, cx)))
            .child(canvas(|_, _, _| (), move |bounds, _, window, _| paint_lever(window, bounds, on, &colors)).size_full())
    }
}

fn paint_lever(window: &mut Window, bounds: Bounds<Pixels>, on: bool, c: &ControlColors) {
    let (cx, cy) = {
        let center = bounds.center();
        (f32::from(center.x), f32::from(center.y))
    };
    // The bezel nut, then the bat: up for on, down for off.
    paint::disc(window, (cx, cy), 9.0, hsla(0x000000b3));
    paint::disc(
        window,
        (cx, cy),
        8.0,
        linear_gradient(180., linear_color_stop(hsla(c.cap_light), 0.0), linear_color_stop(hsla(c.cap_dark), 1.0)),
    );
    let tip = if on { cy - 15.0 } else { cy + 15.0 };
    paint::stroke(window, &[(cx, cy), (cx, tip)], 5.0, false, hsla(0x000000aa));
    paint::stroke(
        window,
        &[(cx, cy), (cx, tip)],
        3.5,
        false,
        linear_gradient(90., linear_color_stop(hsla(c.cap_light), 0.0), linear_color_stop(hsla(0xd8d9dcff), 1.0)),
    );
    paint::disc(window, (cx, tip), 3.0, hsla(if on { c.mark } else { c.scale }));
}

/// Adds key-cap behaviour to `element`: focusable, in the Tab order, a
/// button (or a toggle when `pressed` is set) that runs `on_press` on a
/// click, Space or Return. The look styles the cap itself.
pub fn key_cap(
    element: gpui::Stateful<gpui::Div>,
    focus: &FocusHandle,
    label: impl Into<SharedString>,
    pressed: Option<bool>,
    disabled: bool,
    on_press: OnPress,
) -> AnyElement {
    let element = element
        .role(Role::Button)
        .aria_label(label.into())
        .when_some(pressed, |d, pressed| d.aria_toggled(if pressed { Toggled::True } else { Toggled::False }));
    pressable(element, focus, disabled, on_press)
}

/// An option of a list box drawn by the look (a drum, a selector row):
/// focusable, picked by a click, Space or Return.
pub fn option_cap(
    element: gpui::Stateful<gpui::Div>,
    focus: &FocusHandle,
    label: impl Into<SharedString>,
    selected: bool,
    on_press: OnPress,
) -> AnyElement {
    let element = element.role(Role::ListBoxOption).aria_label(label.into()).aria_selected(selected);
    pressable(element, focus, false, on_press)
}

fn pressable(
    element: gpui::Stateful<gpui::Div>,
    focus: &FocusHandle,
    disabled: bool,
    on_press: OnPress,
) -> AnyElement {
    element
        .test_support()
        .track_focus(focus)
        .tab_index(0)
        .when(disabled, |d| d.opacity(0.5))
        // GPUI clicks a focused element on Space and Return.
        .when(!disabled, |d| d.cursor_pointer().on_click(move |_, window, cx| on_press(window, cx)))
        .into_any_element()
}

/// A focus handle that lives as long as the element with `id` renders
/// (for [`key_cap`]).
pub fn keyed_focus(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> FocusHandle {
    window.use_keyed_state(id, cx, |_, cx| cx.focus_handle()).read(cx).clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    use gpui::{size, Bounds as GBounds, Point, TestAppContext, WindowBounds, WindowOptions};
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

    /// A test view with one of each control, recording what they report.
    struct Bench {
        volume: f32,
        detent: usize,
        on: bool,
        presses: usize,
        log: Rc<RefCell<Vec<String>>>,
    }

    impl Render for Bench {
        fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
            let entity = cx.entity();
            let log = self.log.clone();
            let focus = keyed_focus("key", window, cx);
            div()
                .flex()
                .gap(px(20.))
                .p(px(20.))
                .child(Dial::knob("volume", "Volume", self.volume, ValueRange::new(0.0, 100.0, 1.0)).value_text("vol").on_change({
                    let entity = entity.clone();
                    let log = log.clone();
                    move |v, _, cx| {
                        log.borrow_mut().push(format!("volume {v}"));
                        entity.update(cx, |b, cx| {
                            b.volume = v;
                            cx.notify();
                        });
                    }
                }))
                .child(Dial::fader("fader", "Fader", 50.0, ValueRange::new(0.0, 100.0, 1.0)).length(100.0))
                .child(
                    DetentKnob::new("quality", "Quality", vec!["Low".into(), "Mid".into(), "High".into()], self.detent).on_change({
                        let entity = entity.clone();
                        move |i, _, cx| {
                            entity.update(cx, |b, cx| {
                                b.detent = i;
                                cx.notify();
                            })
                        }
                    }),
                )
                .child(LeverSwitch::new("lever", "Launch at login", self.on).on_toggle({
                    let entity = entity.clone();
                    move |on, _, cx| {
                        entity.update(cx, |b, cx| {
                            b.on = on;
                            cx.notify();
                        })
                    }
                }))
                .child(key_cap(
                    div().id("key").w(px(40.)).h(px(28.)),
                    &focus,
                    "Mute",
                    Some(false),
                    false,
                    Rc::new(move |_, cx| {
                        entity.update(cx, |b, cx| {
                            b.presses += 1;
                            cx.notify();
                        })
                    }),
                ))
        }
    }

    #[gpui::test]
    fn drawn_controls_are_accessible_and_work_by_key_click_and_drag(cx: &mut TestAppContext) {
        cx.update(crate::ui::app::init);
        let log = Rc::new(RefCell::new(Vec::new()));
        let bench_log = log.clone();
        let (window, bench) = cx
            .update(|cx| {
                let bounds = GBounds { origin: Point::default(), size: size(px(800.), px(300.)) };
                let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
                let bench = cx.new(|_| Bench { volume: 40.0, detent: 0, on: false, presses: 0, log: bench_log });
                let view = bench.clone();
                cx.open_window(options, move |_, _| view).map(|w| (w, bench))
            })
            .unwrap();
        let window: gpui::AnyWindowHandle = window.into();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let knob = window.find("volume");
            assert_eq!(knob.role(), Some(Role::Slider));
            assert_eq!(knob.label(), Some("Volume"));
            assert_eq!(knob.value(), Some("vol"));
            assert_eq!(window.find("lever").role(), Some(Role::Switch));
            assert_eq!(window.find("key").role(), Some(Role::Button));
            assert_eq!(window.find("quality-1").role(), Some(Role::RadioButton));
            assert_eq!(window.find("quality-knob").value(), Some("Low"));
            // A click focuses the knob; the arrows then step it.
            window.click("volume", cx);
            window.press("up", cx);
            window.press("pageup", cx);
            window.press("home", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(log.borrow().as_slice(), ["volume 41", "volume 51", "volume 0"]);
        // Drag up a quarter of the knob's drag distance: +25.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let c = window.find("volume").bounds().center();
            let rise = crate::ui::draw::geometry::KNOB_DRAG_PIXELS / 4.0;
            window.drag(c, gpui::point(c.x, c.y - px(rise)), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(log.borrow().last().map(String::as_str), Some("volume 25"));
        // Legends pick a detent; the lever and the key respond to clicks and keys.
        cx.update_window(window, |_, window, cx| {
            window.click("quality-2", cx);
            window.click("lever", cx);
            window.click("key", cx);
            window.press("space", cx);
        })
        .unwrap();
        cx.run_until_parked();
        bench.read_with(cx, |b, _| {
            assert_eq!(b.detent, 2);
            assert!(b.on);
            assert_eq!(b.presses, 2, "a click, then Space on the focused key");
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("quality-knob").value(), Some("High"));
            assert_eq!(window.find_all_by_role(Role::Slider).len(), 3);
        })
        .unwrap();
    }

    #[test]
    fn a_committed_value_shows_until_the_model_catches_up() {
        let mut p = Preview::default();
        assert_eq!(p.shown(10.0), 10.0);
        p.drag(20.0);
        assert_eq!(p.shown(10.0), 20.0, "a drag shows for as long as it lasts");
        assert_eq!(p.dragging(), Some(20.0));
        p.hold(30.0, 10.0);
        assert_eq!(p.dragging(), None, "committed, no longer dragging");
        assert_eq!(p.shown(10.0), 30.0, "the model has not answered yet");
        assert_eq!(p.shown(30.0), 30.0, "it answered");
        assert_eq!(p, Preview::default());
        p.hold(50.0, 30.0);
        p.until = Some(Instant::now() - Duration::from_millis(1));
        assert_eq!(p.shown(30.0), 30.0, "a refused value gives up after a moment");
    }
}
