//! This Mac's sound: its output and input as System Settings > Sound shows
//! them (the same devices, the same selection). A pick here changes the
//! system default, for every app; the Send area's "Send from" only picks
//! what the phone hears.

use gpui::{AnyElement, App, Entity};

use super::{group, muted, segmented, subheading};
use crate::core::view_model::sound_vm;
use crate::ui::model::AppModel;
use crate::ui::theme::Tokens;

/// `None` where the system devices are not known (not macOS).
pub fn render(model: &Entity<AppModel>, t: &Tokens, cx: &App) -> Option<AnyElement> {
    let vm = sound_vm(model.read(cx).snapshot())?;
    Some(group(
        "form-sound",
        "This Mac's sound",
        vec![
            subheading("Output", t),
            segmented(model, "sound-output", "Mac output", &vm.outputs),
            subheading("Input", t),
            segmented(model, "sound-input", "Mac input", &vm.inputs),
            muted("As in System Settings > Sound: a pick here changes it for every app.", t),
        ],
    ))
}
