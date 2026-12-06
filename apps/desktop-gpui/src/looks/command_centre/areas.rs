//! The command centre's areas with shared forms (`ui::forms`): Listen and
//! Network in the main panel with the list keys forwarded to them, and
//! Apps, Devices and Settings placed in the main column. No controls are
//! built here.

use gpui::{div, prelude::*, px, AnyElement, App, Context, ElementId, Window};

use super::{CommandCentre, Frame};
use crate::core::command::{Area, Command};
use crate::ui::forms;
use crate::ui::theme::hsla;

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

    /// The area's forms, or `None` for an area without one yet.
    pub(crate) fn area_panel(&self, area: Area, f: &Frame, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = &f.t;
        let body: Vec<AnyElement> = match area {
            Area::Apps => vec![self.apps_form.clone().into_any_element()],
            Area::Devices => forms::sound::render(&self.model, t, cx).into_iter().chain([forms::devices::render(&self.model, t, cx)]).collect(),
            Area::Settings => {
                let mut body = vec![self.driver_card(f), forms::settings::render(&self.model, t, cx)];
                body.extend(forms::bt_idle::render(&self.model, t, cx));
                body
            }
            _ => return None,
        };
        Some(
            div()
                .id(ElementId::Name(format!("area-{}", area.label().to_lowercase()).into()))
                .flex()
                .flex_col()
                .gap(px(12.))
                .p(px(16.))
                .child(div().text_size(px(15.)).font_weight(gpui::FontWeight::SEMIBOLD).child(area.label()))
                .child(div().text_size(px(12.)).text_color(hsla(t.muted_text)).child(area.subtitle()))
                .children(body)
                .into_any_element(),
        )
    }
}
