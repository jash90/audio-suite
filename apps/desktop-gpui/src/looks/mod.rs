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
use crate::core::window_place::WindowSize;
use crate::ui::model::AppModel;
use crate::ui::theme::Tokens;

pub mod command_centre;
pub mod plain_list;
pub mod rack;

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

    /// The window's size the first time it opens in this look, and its
    /// minimum. The window comes back where it was left in each look.
    fn window_size(&self) -> WindowSize {
        WindowSize::WIDE
    }

    /// Builds the root view. It should subscribe to the model's
    /// `ModelEvent::Intent`s for the look commands it supports (navigation,
    /// list keys); the rest stay reachable through the palette.
    fn build(&self, model: Entity<AppModel>, window: &mut Window, cx: &mut App) -> LookView;
}

/// The smallest minimum of all looks: the window's own minimum, so a
/// switch to any look fits (GPUI sets it once, when the window opens).
pub fn window_min_size() -> (f32, f32) {
    LookId::ALL.iter().map(|id| look(*id).window_size().min).fold((f32::MAX, f32::MAX), |a, b| (a.0.min(b.0), a.1.min(b.1)))
}

/// The registry: one entry per [`LookId`].
pub fn look(id: LookId) -> &'static dyn Look {
    match id {
        LookId::CommandCentre => &command_centre::CommandCentreLook,
        LookId::PlainList => &plain_list::PlainListLook,
        LookId::Rack => &rack::RackLook,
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
            // The shared forms obey the same rule: view models only.
            ("ui/forms/mod.rs", include_str!("../ui/forms/mod.rs")),
            ("ui/forms/apps.rs", include_str!("../ui/forms/apps.rs")),
            ("ui/forms/devices.rs", include_str!("../ui/forms/devices.rs")),
            ("ui/forms/bt_idle.rs", include_str!("../ui/forms/bt_idle.rs")),
            ("ui/forms/now_playing.rs", include_str!("../ui/forms/now_playing.rs")),
            ("ui/forms/settings.rs", include_str!("../ui/forms/settings.rs")),
            ("ui/forms/listen.rs", include_str!("../ui/forms/listen.rs")),
            ("ui/forms/network.rs", include_str!("../ui/forms/network.rs")),
            ("ui/forms/mic_meter.rs", include_str!("../ui/forms/mic_meter.rs")),
            ("ui/forms/permission.rs", include_str!("../ui/forms/permission.rs")),
            ("ui/prompt.rs", include_str!("../ui/prompt.rs")),
            ("rack/mod.rs", include_str!("rack/mod.rs")),
            ("rack/palette.rs", include_str!("rack/palette.rs")),
            ("rack/parts.rs", include_str!("rack/parts.rs")),
            ("rack/units.rs", include_str!("rack/units.rs")),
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
