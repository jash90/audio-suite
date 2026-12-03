//! The banner for a privacy permission that keeps the stream from working,
//! with the button that opens the System Settings pane.

use gpui::{div, prelude::*, px, AnyElement, Entity};
use gpui_kit::component::button::ButtonVariants as _;

use crate::core::permission::{PermissionVm, OPEN_SETTINGS};
use crate::core::status::Status;
use crate::ui::forms::command_button;
use crate::ui::model::AppModel;
use crate::ui::theme::Tokens;
use crate::ui::widgets::banner;

pub fn permission_banner(vm: &PermissionVm, model: &Entity<AppModel>, t: &Tokens) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(banner(
            "permission",
            Status::Problem,
            vm.title.clone(),
            vm.detail.clone(),
            t,
        ))
        .child(div().child(
            command_button(model, "permission-open", OPEN_SETTINGS, vm.command.clone()).primary(),
        ))
        .into_any_element()
}
