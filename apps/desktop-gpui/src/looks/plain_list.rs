//! The plain-list look: the list fallback and nothing else. One column of
//! sections, a button for each action, ⌘K for every choice. It exists to
//! prove the seam (a second look built only from layers 1 and 2) and as an
//! accessible, low-density alternative.

use gpui::{div, prelude::*, px, App, Context, Entity, FocusHandle, Role, Subscription, Window};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::TestSupportExt as _;

use crate::core::command::Command;
use crate::core::fallback::{fallback_sections, FallbackSection};
use crate::core::keymap::{display, shortcut_for};
use crate::core::look_id::LookId;
use crate::looks::{Look, LookView};
use crate::ui::forms::mic_meter::MicMeter;
use crate::ui::model::{AppModel, ModelEvent};
use crate::ui::theme::{hsla, tokens};
use crate::ui::widgets::{fallback_list, kbd, run_command};

pub struct PlainListLook;

impl Look for PlainListLook {
    fn id(&self) -> LookId {
        LookId::PlainList
    }

    fn build(&self, model: Entity<AppModel>, window: &mut Window, cx: &mut App) -> LookView {
        let view = cx.new(|cx| PlainList::new(model, window, cx));
        let focus = view.read(cx).focus.clone();
        LookView { view: view.into(), focus }
    }
}

pub struct PlainList {
    model: Entity<AppModel>,
    focus: FocusHandle,
    /// The selected row (by id), moved with J/K.
    selected: Option<String>,
    /// Shown under the list while mic audio arrives.
    mic_meter: Entity<MicMeter>,
    _subscriptions: Vec<Subscription>,
}

impl PlainList {
    fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.observe(&model, |_, _, cx| cx.notify()), cx.subscribe_in(&model, window, Self::on_intent)];
        let mic_meter = cx.new(|cx| MicMeter::new(model.clone(), cx));
        Self { model, focus: cx.focus_handle(), selected: None, mic_meter, _subscriptions: subscriptions }
    }

    fn sections(&self, cx: &App) -> Vec<FallbackSection> {
        let model = self.model.read(cx);
        fallback_sections(model.snapshot(), model.feed())
    }

    fn on_intent(&mut self, _: &Entity<AppModel>, event: &ModelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let ModelEvent::Intent(command) = event else { return };
        let rows: Vec<_> = self.sections(cx).into_iter().flat_map(|s| s.rows).collect();
        let position = self.selected.as_ref().and_then(|id| rows.iter().position(|r| &r.id == id));
        match command {
            Command::ListNext | Command::ListPrevious if !rows.is_empty() => {
                let step: isize = if *command == Command::ListNext { 1 } else { -1 };
                let next = position.map_or(0, |p| (p as isize + step).rem_euclid(rows.len() as isize) as usize);
                self.selected = Some(rows[next].id.clone());
            }
            Command::Navigate(area) => {
                self.selected = rows.iter().find(|r| r.area == *area).map(|r| r.id.clone());
            }
            Command::RunPrimary | Command::RunSecondary => {
                let index = usize::from(*command == Command::RunSecondary);
                if let Some(action) = position.and_then(|p| rows[p].actions.get(index)) {
                    let action = action.1.clone();
                    self.model.update(cx, |m, cx| m.run(action, cx));
                }
            }
            Command::Cancel => self.selected = None,
            // No inspector, no peek, no done marks per row: the palette
            // offers "Mark all activity done".
            _ => return,
        }
        cx.notify();
    }
}

impl Render for PlainList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let sections = self.sections(cx);
        let model = self.model.clone();
        let palette_keys = shortcut_for(&Command::OpenPalette).map(display).unwrap_or_default();
        div()
            .id("plain-list")
            .key_context("AudioSuiteList")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(hsla(t.window))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .h(px(40.))
                    .border_b_1()
                    .border_color(hsla(t.line))
                    .child(div().id("plain-title").role(Role::Heading).flex_1().font_weight(gpui::FontWeight::SEMIBOLD).child("Audio Suite"))
                    .child(
                        Button::new("plain-commands")
                            .label("All commands")
                            .ghost()
                            .small()
                            .on_click(move |_, _, cx| run_command(&model, Command::OpenPalette, cx)),
                    )
                    .child(kbd(palette_keys, &t)),
            )
            .child(
                div()
                    .id("plain-scroll")
                    .role(Role::Main)
                    .aria_label("Audio Suite")
                    .test_support()
                    .flex_1()
                    .overflow_y_scroll()
                    .child(fallback_list(&sections, &self.model, &t, self.selected.as_deref()))
                    .child(div().px(px(12.)).py(px(8.)).child(self.mic_meter.clone())),
            )
    }
}
