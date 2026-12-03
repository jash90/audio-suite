//! Binds the keyboard map ([`KEYMAP`]) into GPUI. Every binding dispatches
//! the same action, carrying its command; the window shell runs it through
//! the app model, so a key does exactly what the palette entry and the
//! button do. A list key that types text (J, K, E, Space, /) is turned off
//! inside a text field, which sits in a list in the Network form: the
//! field's own context binds it to nothing, so the letter is typed.

use gpui::{Action, App, KeyBinding, NoAction};

use crate::core::command::Command;
use crate::core::keymap::{types_text, KEYMAP};

/// "Run this command", dispatched by a key binding.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = audio_suite, no_json)]
pub struct RunKey(pub Command);

/// gpui-component's text field context.
const TEXT_FIELD: &str = "Input";

pub fn bindings() -> Vec<KeyBinding> {
    let mut bindings: Vec<KeyBinding> = KEYMAP
        .iter()
        .map(|spec| KeyBinding::new(spec.keys, RunKey(spec.command.clone()), Some(spec.scope.context())))
        .collect();
    bindings.extend(KEYMAP.iter().filter(|spec| types_text(spec.keys)).map(|spec| KeyBinding::new(spec.keys, NoAction, Some(TEXT_FIELD))));
    bindings
}

pub fn bind(cx: &mut App) {
    cx.bind_keys(bindings());
}
