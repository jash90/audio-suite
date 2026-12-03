//! The text prompt: a small sheet with one field, for a command that needs
//! a line of text (`Command::text_prompt`, e.g. a pairing code). The shell
//! opens it; every look gets it, and the palette entry that needs text
//! works the same as its button.

use gpui::{div, prelude::*, px, App, Entity, SharedString, Window};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::WindowExt as _;

use crate::core::command::Command;
use crate::ui::model::AppModel;

/// Asks for the text `command` needs, then runs the completed command.
pub fn ask(model: Entity<AppModel>, command: Command, window: &mut Window, cx: &mut App) {
    let Some(prompt) = command.text_prompt() else { return };
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(prompt.placeholder));
    let handle = window.window_handle();
    let submit = {
        let model = model.clone();
        let command = command.clone();
        let input = input.clone();
        move |cx: &mut App| {
            let text = input.read(cx).value().to_string();
            if text.trim().is_empty() {
                return;
            }
            if let Some(done) = command.with_text(&text) {
                model.update(cx, |m, cx| m.run(done, cx));
            }
            handle.update(cx, |_, window, cx| window.close_dialog(cx)).ok();
        }
    };
    let on_enter = submit.clone();
    cx.subscribe(&input, move |_, event: &InputEvent, cx| {
        if let InputEvent::PressEnter { .. } = event {
            on_enter(cx);
        }
    })
    .detach();
    let title: SharedString = prompt.title.clone().into();
    let detail: SharedString = prompt.detail.clone().into();
    let ok: SharedString = prompt.ok.into();
    let focus_input = input.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let submit = submit.clone();
        dialog
            .title(title.clone())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(div().child(detail.clone()))
                    .child(Input::new(&input).id("prompt-input").aria_label(title.clone())),
            )
            .footer(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(Button::new("prompt-cancel").label("Cancel").ghost().on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("prompt-ok").label(ok.clone()).primary().on_click(move |_, _, cx| submit(cx))),
            )
    });
    focus_input.update(cx, |state, cx| state.focus(window, cx));
}
