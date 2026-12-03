//! The command centre's Listen and Network areas: the shared forms in the
//! main panel, with the list keys forwarded to them.

use gpui::{div, prelude::*, px, AnyElement, App, ElementId, Window};

use super::CommandCentre;
use crate::core::command::{Area, Command};

impl CommandCentre {
    pub(crate) fn form_panel(&self, area: Area) -> AnyElement {
        let form = match area {
            Area::Receive => self.listen_form.clone().into_any_element(),
            _ => self.network_form.clone().into_any_element(),
        };
        div()
            .id(ElementId::Name(
                format!("area-{}", area.label().to_lowercase()).into(),
            ))
            .p(px(16.))
            .child(form)
            .into_any_element()
    }

    /// J/K and ↩ in an area with a form go to the form's list; ⌥↩ does
    /// nothing there (the forms' rows have one action, and an Activity line
    /// selected earlier is not on screen). True when the command is taken.
    pub(crate) fn forward_to_form(
        &mut self,
        command: &Command,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let step = match command {
            Command::ListNext => Some(1),
            Command::ListPrevious => Some(-1),
            Command::RunPrimary => None,
            Command::RunSecondary => return matches!(self.area, Area::Receive | Area::Network),
            _ => return false,
        };
        match (self.area, step) {
            (Area::Receive, Some(step)) => self
                .listen_form
                .update(cx, |f, cx| f.move_row(step, window, cx)),
            (Area::Receive, None) => self.listen_form.update(cx, |f, cx| f.run_row(window, cx)),
            (Area::Network, Some(step)) => self
                .network_form
                .update(cx, |f, cx| f.move_row(step, window, cx)),
            (Area::Network, None) => self.network_form.update(cx, |f, cx| f.run_row(window, cx)),
            _ => return false,
        }
        true
    }

    pub(crate) fn clear_form_rows(&mut self, cx: &mut App) {
        self.listen_form.update(cx, |f, cx| f.clear_row(cx));
        self.network_form.update(cx, |f, cx| f.clear_row(cx));
    }
}
