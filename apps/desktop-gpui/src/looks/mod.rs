//! Layer 3: looks. A look owns its root view and layout and nothing else:
//! it reads the view models through the app model, runs commands through
//! it, and draws with the shared widgets, palette and theme tokens. It never
//! talks to `suite-desktop-core` (a test checks the sources).
//!
//! To add a look: add a [`LookId`] variant, write a module here with a
//! type implementing [`Look`], and list it in [`look`]. See "How to add a
//! look" in `docs/reports/m5-gpui-report.md`.

use gpui::{AnyView, App, Entity, FocusHandle, Window};

use crate::core::look_id::LookId;
use crate::ui::model::AppModel;
use crate::ui::theme::Tokens;

pub mod command_centre;
pub mod plain_list;

/// What the shell hosts: the look's root view and the element to focus
/// when the window (or the palette's dismissal) hands focus back.
pub struct LookView {
    pub view: AnyView,
    pub focus: FocusHandle,
}

pub trait Look: Sync {
    fn id(&self) -> LookId;

    /// The colours. Defaults to the standard palette.
    fn tokens(&self, dark: bool) -> Tokens {
        Tokens::standard(dark)
    }

    /// Builds the root view. It should subscribe to the model's
    /// `ModelEvent::Intent`s for the look commands it supports (navigation,
    /// list keys); the rest stay reachable through the palette.
    fn build(&self, model: Entity<AppModel>, window: &mut Window, cx: &mut App) -> LookView;
}

/// The registry: one entry per [`LookId`].
pub fn look(id: LookId) -> &'static dyn Look {
    match id {
        LookId::CommandCentre => &command_centre::CommandCentreLook,
        LookId::PlainList => &plain_list::PlainListLook,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_id_has_its_look() {
        for id in LookId::ALL {
            assert_eq!(look(id).id(), id);
        }
    }

    /// Looks reach the core only through layers 1 and 2: no imports of the
    /// core crates, and no reads of the raw snapshot (only view models).
    #[test]
    fn looks_do_not_use_desktop_core() {
        let sources = [
            ("mod.rs", include_str!("mod.rs")),
            ("plain_list.rs", include_str!("plain_list.rs")),
            ("command_centre/mod.rs", include_str!("command_centre/mod.rs")),
            ("command_centre/panels.rs", include_str!("command_centre/panels.rs")),
            ("command_centre/areas.rs", include_str!("command_centre/areas.rs")),
        ];
        let forbidden = ["suite_desktop", "_core::", "bridge_"];
        // Built at run time so this test's own source does not match.
        let raw_reads = ["ui", "driver"].map(|field| format!("snapshot().{field}"));
        let raw_ui = [".", "ui", "."].concat();
        for (name, text) in sources {
            for word in raw_reads.iter().chain([&raw_ui]) {
                assert!(!text.contains(word.as_str()), "{name} reads the raw snapshot ({word}); use a view model");
            }
            for line in text.lines().filter(|l| l.trim_start().starts_with("use ")) {
                for word in forbidden {
                    assert!(!line.contains(word), "{name} imports {word}: {line}");
                }
            }
        }
    }
}
