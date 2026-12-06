//! The plain-list look: the list fallback and nothing else. One column of
//! sections, a button for each action, ⌘K for every choice. It exists to
//! prove the seam (a second look built only from layers 1 and 2) and as an
//! accessible, low-density alternative.

use gpui::{div, prelude::*, px, AnyElement, App, Context, Entity, FocusHandle, Role, ScrollHandle, Subscription, Window};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::TestSupportExt as _;

use crate::core::command::{Area, Command};
use crate::core::fallback::{fallback_sections, FallbackSection};
use crate::core::keymap::{display, shortcut_for};
use crate::core::look_id::LookId;
use crate::core::window_place::WindowSize;
use crate::looks::{Look, LookView};
use crate::ui::forms::mic_meter::MicMeter;
use crate::ui::model::{AppModel, ModelEvent};
use crate::ui::theme::{hsla, tokens};
use crate::ui::forms::{self, apps::AppsForm};
use crate::ui::widgets::{fallback_section, kbd, run_command, section_frame};

pub struct PlainListLook;

impl Look for PlainListLook {
    fn id(&self) -> LookId {
        LookId::PlainList
    }

    fn window_size(&self) -> WindowSize {
        WindowSize::NARROW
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
    apps_form: Entity<AppsForm>,
    sound_form: Entity<crate::ui::forms::sound::SoundForm>,
    /// Scrolls to an area's section on ⌘1…⌘n and Go to.
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

/// The sections this look shows as the shared forms instead of rows, and
/// the area each one is.
const FORM_SECTIONS: [(&str, Area); 4] = [("now-playing", Area::Send), ("apps", Area::Apps), ("devices", Area::Devices), ("settings", Area::Settings)];

/// The activity feed's sections: a scroll target only for an area with
/// nothing else.
const FEED_SECTIONS: [&str; 2] = ["needs", "recent"];

fn is_form(id: &str) -> bool {
    FORM_SECTIONS.iter().any(|(form, _)| *form == id)
}

impl PlainList {
    fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.observe(&model, |_, _, cx| cx.notify()), cx.subscribe_in(&model, window, Self::on_intent)];
        let mic_meter = cx.new(|cx| MicMeter::new(model.clone(), cx));
        let apps_form = cx.new(|cx| AppsForm::new(model.clone(), crate::core::apps_area::INTRO, window, cx));
        let sound_form = cx.new(|cx| crate::ui::forms::sound::SoundForm::new(model.clone(), window, cx));
        Self {
            model,
            focus: cx.focus_handle(),
            selected: None,
            mic_meter,
            apps_form,
            sound_form,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Every section, in order (form sections included).
    fn all_sections(&self, cx: &App) -> Vec<FallbackSection> {
        let model = self.model.read(cx);
        fallback_sections(model.snapshot(), model.feed())
    }

    /// The sections shown as rows (what J/K move through).
    fn sections(&self, cx: &App) -> Vec<FallbackSection> {
        self.all_sections(cx).into_iter().filter(|s| !is_form(s.id)).collect()
    }

    /// The shared form for a form section.
    fn form(&self, id: &str, cx: &App) -> Option<AnyElement> {
        let t = tokens(cx);
        match id {
            "now-playing" => forms::now_playing::render(&self.model, &t, cx),
            "apps" => Some(self.apps_form.clone().into_any_element()),
            "devices" => {
                let sound = self.sound_form.clone().into_any_element();
                Some(div().flex().flex_col().gap(px(12.)).child(sound).child(forms::devices::render(&self.model, &t, cx)).into_any_element())
            }
            "settings" => {
                let bt = forms::bt_idle::render(&self.model, &t, cx);
                Some(div().flex().flex_col().gap(px(12.)).child(forms::settings::render(&self.model, &t, cx)).children(bt).into_any_element())
            }
            _ => None,
        }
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
                // The first section that is the area's form or holds its rows,
                // the feed's sections (needs a look, recent) last.
                let sections = self.all_sections(cx);
                let form = FORM_SECTIONS.iter().find(|(_, a)| a == area).map(|(id, _)| *id);
                let ours = |s: &FallbackSection| Some(s.id) == form || s.rows.iter().any(|r| r.area == *area);
                let feed = |s: &FallbackSection| FEED_SECTIONS.contains(&s.id);
                let index = sections.iter().position(|s| !feed(s) && ours(s)).or_else(|| sections.iter().position(ours));
                if let Some(index) = index {
                    self.scroll.scroll_to_top_of_item(index);
                }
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
        let sections = self.all_sections(cx);
        let selected = self.selected.as_deref();
        let body: Vec<AnyElement> = sections
            .iter()
            .map(|section| match self.form(section.id, cx) {
                Some(form) => section_frame(section.id, section.title, &t, form),
                None => fallback_section(section, &self.model, &t, selected),
            })
            .collect();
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
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .children(body)
                    .child(div().px(px(12.)).py(px(8.)).child(self.mic_meter.clone())),
            )
    }
}
