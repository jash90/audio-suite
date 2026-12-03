//! Binds the keyboard map ([`KEYMAP`]) into GPUI. Every binding dispatches
//! the same action, carrying its command; the window shell runs it through
//! the app model, so a key does exactly what the palette entry and the
//! button do.

use gpui::{Action, App, KeyBinding};

use crate::core::command::Command;
use crate::core::keymap::KEYMAP;

/// "Run this command", dispatched by a key binding.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = audio_suite, no_json)]
pub struct RunKey(pub Command);

pub fn bindings() -> Vec<KeyBinding> {
    KEYMAP
        .iter()
        .map(|spec| KeyBinding::new(spec.keys, RunKey(spec.command.clone()), Some(spec.scope.context())))
        .collect()
}

pub fn bind(cx: &mut App) {
    cx.bind_keys(bindings());
}
