//! The keyboard map: one table, read by the GPUI binding code, the palette's
//! shortcut hints and the on-screen hints. Keys use GPUI's keystroke syntax
//! ("cmd-k", "shift-cmd-enter").

use crate::core::command::{Area, Command};

/// Where a binding applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyScope {
    /// Anywhere in the window, also while a text field has focus.
    Window,
    /// Only while a list (not a text field) has focus: single letters and
    /// Space would otherwise eat typing.
    List,
}

impl KeyScope {
    /// The GPUI key context the binding is registered in.
    pub fn context(self) -> &'static str {
        match self {
            KeyScope::Window => "AudioSuite",
            KeyScope::List => "AudioSuiteList",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyBindingSpec {
    pub keys: &'static str,
    pub command: Command,
    pub scope: KeyScope,
}

const fn bind(keys: &'static str, command: Command, scope: KeyScope) -> KeyBindingSpec {
    KeyBindingSpec { keys, command, scope }
}

/// Every shortcut. ⌘↩ is Start/Stop sending everywhere (one shortcut, one
/// meaning), so a row's secondary action sits on ⌥↩.
pub const KEYMAP: [KeyBindingSpec; 25] = [
    bind("cmd-k", Command::OpenPalette, KeyScope::Window),
    bind("cmd-enter", Command::ToggleSending, KeyScope::Window),
    bind("cmd-m", Command::ToggleMute, KeyScope::Window),
    bind("cmd-i", Command::ToggleDetails, KeyScope::Window),
    bind("cmd-w", Command::HideWindow, KeyScope::Window),
    bind("cmd-q", Command::Quit, KeyScope::Window),
    bind("cmd-1", Command::Navigate(Area::Activity), KeyScope::Window),
    bind("cmd-2", Command::Navigate(Area::Send), KeyScope::Window),
    bind("cmd-3", Command::Navigate(Area::Receive), KeyScope::Window),
    bind("cmd-4", Command::Navigate(Area::Apps), KeyScope::Window),
    bind("cmd-5", Command::Navigate(Area::Devices), KeyScope::Window),
    bind("cmd-6", Command::Navigate(Area::Network), KeyScope::Window),
    // ⌘, opens Settings, as in every Mac app; ⌘7 still does.
    bind("cmd-,", Command::Navigate(Area::Settings), KeyScope::Window),
    bind("cmd-7", Command::Navigate(Area::Settings), KeyScope::Window),
    bind("cmd-r", Command::RefreshDevices, KeyScope::Window),
    bind("alt-enter", Command::RunSecondary, KeyScope::Window),
    bind("j", Command::ListNext, KeyScope::List),
    bind("down", Command::ListNext, KeyScope::List),
    bind("k", Command::ListPrevious, KeyScope::List),
    bind("up", Command::ListPrevious, KeyScope::List),
    bind("space", Command::Peek, KeyScope::List),
    bind("e", Command::MarkDone, KeyScope::List),
    bind("enter", Command::RunPrimary, KeyScope::List),
    bind("escape", Command::Cancel, KeyScope::List),
    bind("/", Command::FocusSearch, KeyScope::List),
];

/// The first shortcut bound to `command`, for hints ("⌘K").
pub fn shortcut_for(command: &Command) -> Option<&'static str> {
    KEYMAP.iter().find(|b| &b.command == command).map(|b| b.keys)
}

/// A keystroke as macOS menus print it: "cmd-shift-enter" → "⇧⌘↩".
pub fn display(keys: &str) -> String {
    keys.split(' ')
        .map(|stroke| {
            let mut modifiers = String::new();
            let mut key = "";
            for part in stroke.split('-') {
                match part {
                    "ctrl" => modifiers.push('⌃'),
                    "alt" => modifiers.push('⌥'),
                    "shift" => modifiers.push('⇧'),
                    "cmd" => modifiers.push('⌘'),
                    other => key = other,
                }
            }
            // macOS order: ⌃ ⌥ ⇧ ⌘.
            let mut ordered: Vec<char> = modifiers.chars().collect();
            ordered.sort_by_key(|c| "⌃⌥⇧⌘".find(*c));
            let key = match key {
                "enter" => "↩".to_owned(),
                "escape" => "esc".to_owned(),
                "space" => "Space".to_owned(),
                "up" => "↑".to_owned(),
                "down" => "↓".to_owned(),
                "left" => "←".to_owned(),
                "right" => "→".to_owned(),
                "tab" => "⇥".to_owned(),
                other => other.to_uppercase(),
            };
            format!("{}{key}", ordered.into_iter().collect::<String>())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A key without modifiers that types a character in a text field.
pub fn types_text(keys: &str) -> bool {
    keys == "space" || keys.chars().count() == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_key_is_bound_twice_in_one_scope() {
        let mut seen = std::collections::HashSet::new();
        for b in &KEYMAP {
            assert!(seen.insert((b.keys, b.scope)), "{} bound twice in {:?}", b.keys, b.scope);
        }
    }

    #[test]
    fn keys_that_type_are_told_apart() {
        assert!(types_text("j") && types_text("space") && types_text("/"));
        assert!(!types_text("enter") && !types_text("down") && !types_text("cmd-k") && !types_text("escape"));
    }

    #[test]
    fn single_letters_only_work_in_lists() {
        for b in &KEYMAP {
            let has_modifier = b.keys.contains("cmd-") || b.keys.contains("alt-") || b.keys.contains("ctrl-");
            if !has_modifier {
                assert_eq!(b.scope, KeyScope::List, "{} would eat typing", b.keys);
            }
        }
    }

    #[test]
    fn command_enter_means_start_stop_sending() {
        assert_eq!(shortcut_for(&Command::ToggleSending), Some("cmd-enter"));
        assert_eq!(shortcut_for(&Command::RunSecondary), Some("alt-enter"));
        assert_eq!(shortcut_for(&Command::OpenPalette), Some("cmd-k"));
    }

    #[test]
    fn every_area_has_its_number_and_settings_has_command_comma() {
        for (i, area) in Area::ALL.iter().enumerate() {
            assert_eq!(shortcut_for(&Command::Navigate(*area)), Some(["cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-,"][i]));
        }
        assert!(KEYMAP.iter().any(|b| b.keys == "cmd-7" && b.command == Command::Navigate(Area::Settings)), "⌘7 still opens Settings");
        assert_eq!(display("cmd-,"), "⌘,");
    }

    #[test]
    fn display_uses_mac_symbols_in_mac_order() {
        assert_eq!(display("cmd-k"), "⌘K");
        assert_eq!(display("shift-cmd-enter"), "⇧⌘↩");
        assert_eq!(display("cmd-shift-a"), "⇧⌘A");
        assert_eq!(display("alt-enter"), "⌥↩");
        assert_eq!(display("escape"), "esc");
    }
}
