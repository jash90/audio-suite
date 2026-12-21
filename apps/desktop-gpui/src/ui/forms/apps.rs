//! The Apps form: one card per app with its volume slider (committed on
//! release), mute, EQ preset and reset; the area's notice and Retry.

use std::collections::HashMap;

use gpui::{div, prelude::*, px, App, Context, ElementId, Entity, Role, SharedString, Subscription, Window};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::TestSupportExt as _;

use super::{button, group, muted, segmented};
use crate::core::apps_area::{apps_vm, AppVm, AppsVm, EMPTY, NOTE, UNSUPPORTED};
use crate::core::status::Status;
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, tokens, Tokens};
use crate::ui::widgets::{banner, run_command, status_glyph};

struct AppSlider {
    state: Entity<SliderState>,
    dragging: bool,
    _subscription: Subscription,
}

/// Holds one slider per app (by key), so a drag survives the polls.
pub struct AppsForm {
    model: Entity<AppModel>,
    sliders: HashMap<String, AppSlider>,
    expanded: Option<String>,
    _subscription: Subscription,
}

impl AppsForm {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe_in(&model, window, |this, _, window, cx| {
            this.sync(window, cx);
            cx.notify();
        });
        let mut form = Self { model, expanded: None, sliders: HashMap::new(), _subscription: subscription };
        form.sync(window, cx);
        form
    }

    fn vm(&self, cx: &App) -> AppsVm {
        apps_vm(self.model.read(cx).snapshot())
    }

    /// One slider per app; a slider not being dragged follows the state.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vm = self.vm(cx);
        self.sliders.retain(|key, _| vm.apps.iter().any(|a| &a.key == key));
        for app in &vm.apps {
            let value = f32::from(app.volume_percent);
            match self.sliders.get(&app.key) {
                Some(slider) => {
                    if !slider.dragging && (slider.state.read(cx).value().start() - value).abs() > 0.5 {
                        slider.state.update(cx, |s, cx| s.set_value(value, window, cx));
                    }
                }
                None => {
                    let state = cx.new(|_| SliderState::new().min(0.).max(100.).step(1.).default_value(value));
                    let key = app.key.clone();
                    let subscription = cx.subscribe_in(&state, window, move |this, _, event: &SliderEvent, _, cx| {
                        let Some(slider) = this.sliders.get_mut(&key) else { return };
                        match event {
                            SliderEvent::Change(_) => slider.dragging = true,
                            SliderEvent::Release(value) => {
                                slider.dragging = false;
                                let command = this.vm(cx).apps.iter().find(|a| a.key == key).map(|a| a.volume_command(value.start()));
                                if let Some(command) = command {
                                    run_command(&this.model, command, cx);
                                }
                            }
                        }
                    });
                    self.sliders.insert(app.key.clone(), AppSlider { state, dragging: false, _subscription: subscription });
                }
            }
        }
    }

    fn mixer_row(&self, i: usize, app: &AppVm, t: &Tokens, cx: &Context<Self>) -> gpui::AnyElement {
        let open = self.expanded.as_ref() == Some(&app.key);
        let key = app.key.clone();
        let state = if app.error.is_some() {
            "Pominięto"
        } else if app.muted {
            "Wyciszono"
        } else if app.playing {
            "Odtwarzanie"
        } else {
            "Nieaktywna"
        };
        let label = format!("{}: {} %{}, {}", app.name, app.volume_percent, if app.muted { ", muted" } else { "" }, app.state);
        div()
            .id(ElementId::Name(format!("app-{i}").into()))
            .role(Role::Group)
            .aria_label(SharedString::from(label))
            .test_support()
            .border_t_1()
            .border_color(hsla(t.line))
            .py(px(16.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .flex_wrap()
                    .child(
                        div().rounded(px(10.)).p(px(9.)).bg(hsla(t.selection)).child(
                            gpui_kit::component::Icon::default()
                                .data(include_bytes!("../../../assets/icons/route-music.svg"))
                                .size(px(20.))
                                .text_color(hsla(t.accent)),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(110.))
                            .child(div().truncate().font_weight(gpui::FontWeight::BOLD).text_size(px(16.)).child(app.name.clone()))
                            .child(muted(state, t)),
                    )
                    .when_some(self.sliders.get(&app.key), |d, s| {
                        d.child(div().w(px(180.)).child(Slider::new(&s.state).accessibility_label(format!("{} volume", app.name))))
                    })
                    .child(div().w(px(44.)).child(format!("{}%", app.volume_percent)))
                    .child(
                        gpui_kit::component::button::Button::new(ElementId::Name(format!("app-{i}-preset").into()))
                            .label(format!("{}   ⌄", app.preset))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.expanded = (!open).then(|| key.clone());
                                cx.notify();
                            })),
                    )
                    .child(
                        button(&self.model, format!("app-{i}-mute"), if app.muted { "Włącz" } else { "Wycisz" }, app.mute.clone())
                            .h(px(38.))
                            .toggled(app.muted),
                    )
                    .when(!app.neutral, |d| {
                        d.child(button(&self.model, format!("app-{i}-reset"), "Resetuj", app.reset.clone()).ghost().text_color(hsla(t.accent_text)))
                    }),
            )
            .when(open, |d| d.child(segmented(&self.model, &format!("app-{i}-eq"), format!("{} EQ", app.name), &app.presets)))
            .children(app.error.clone().map(|e| muted(e, t)))
            .into_any_element()
    }

    fn card(&self, i: usize, app: &AppVm, t: &Tokens) -> impl IntoElement {
        let label = format!("{}: {} %{}, {}", app.name, app.volume_percent, if app.muted { ", muted" } else { "" }, app.state);
        let slider = self.sliders.get(&app.key).map(|s| s.state.clone());
        div()
            .id(ElementId::Name(format!("app-{i}").into()))
            .role(Role::Group)
            .aria_label(SharedString::from(label))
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
                    .child(status_glyph(app.status, t, 12.))
                    .child(div().flex_1().font_weight(gpui::FontWeight::SEMIBOLD).child(app.name.clone()))
                    .child(muted(app.state, t))
                    .when(!app.neutral, |d| {
                        d.child(
                            button(&self.model, format!("app-{i}-reset"), "Reset", app.reset.clone())
                                .ghost()
                                .accessibility_label(format!("Reset {} to 100 % and Flat", app.name)),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .children(slider.map(|s| div().flex_1().child(Slider::new(&s).accessibility_label(format!("{} volume", app.name)))))
                    .child(div().w(px(40.)).child(format!("{} %", app.volume_percent)))
                    .child(
                        button(&self.model, format!("app-{i}-mute"), if app.muted { "Unmute" } else { "Mute" }, app.mute.clone())
                            .ghost()
                            .toggled(app.muted)
                            .accessibility_label(format!("{} {}", if app.muted { "Unmute" } else { "Mute" }, app.name)),
                    ),
            )
            .child(segmented(&self.model, &format!("app-{i}-eq"), format!("{} EQ", app.name), &app.presets))
            .children(app.error.clone().map(|e| muted(e, t)))
    }
}

impl Render for AppsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let vm = self.vm(cx);
        // The area's header already says what it is: the form adds only the note.
        let standard = self.model.read(cx).look() == crate::core::look_id::LookId::CommandCentre;
        let intro = div().id("apps-intro").aria_label(NOTE).test_support();
        let mut children = vec![if standard {
            intro.text_size(px(18.)).font_weight(gpui::FontWeight::BOLD).child("Aplikacje").into_any_element()
        } else {
            intro.child(muted(NOTE, &t)).into_any_element()
        }];
        if !vm.supported {
            let detail = vm.notice.clone().unwrap_or_else(|| UNSUPPORTED.into());
            children.push(banner("apps-unsupported", Status::Info, "Per-app volume is not available", detail, &t).into_any_element());
            return group("form-apps", "Per-app volume and EQ", children);
        }
        if let Some(notice) = &vm.notice {
            children.push(banner("apps-notice", Status::Attention, "Per-app audio needs a look", notice.clone(), &t).into_any_element());
        }
        if let Some(retry) = &vm.retry {
            children.push(
                div()
                    .child(button(&self.model, "apps-retry", "Retry", retry.clone()).primary().accessibility_label("Retry per-app audio"))
                    .into_any_element(),
            );
        }
        if vm.apps.is_empty() {
            children.push(muted(EMPTY, &t));
        }
        children.extend(vm.apps.iter().enumerate().map(|(i, app)| {
            if standard {
                self.mixer_row(i, app, &t, cx)
            } else {
                self.card(i, app, &t).into_any_element()
            }
        }));
        if standard {
            children.push(muted("Gdy głośność wynosi 100%, a korekcja jest płaska, dźwięk aplikacji pozostaje bez zmian.", &t));
        }
        group("form-apps", "Per-app volume and EQ", children)
    }
}
