//! The command centre's areas with shared forms (`ui::forms`): Listen and
//! Network in the main panel with the list keys forwarded to them, and
//! Apps, Devices and Settings placed in the main column. No controls are
//! built here.

use gpui::{div, prelude::*, px, AnyElement, App, Context, ElementId, Window};

use super::{CommandCentre, Frame};
use crate::core::command::{Area, Command};
use crate::ui::forms;
use crate::ui::forms::{segmented, subheading};
use crate::ui::widgets::run_command;
use gpui_kit::component::switch::Switch;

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

    /// What the stream does, set once: quality, the phone's control of the
    /// player, the stats log. (The Rack has its own knob and lever for the
    /// first two, so this section is the command centre's.)
    fn stream_settings(&self, f: &Frame) -> AnyElement {
        let t = &f.t;
        let send = &f.send;
        let media_model = self.model.clone();
        let stats_model = self.model.clone();
        let media = send.media_control;
        let stats_log = send.stats_log;
        let mut children = vec![subheading("Stream", t)];
        if !send.qualities.is_empty() {
            children.push(segmented(&self.model, "quality", "Quality", &send.qualities));
        }
        children.push(
            Switch::new("media-switch")
                .checked(media)
                .label("The phone controls this Mac's player")
                .accessibility_label("The phone controls this Mac's player")
                .on_click(move |checked, _, cx| run_command(&media_model, Command::SetMediaControl(*checked), cx))
                .into_any_element(),
        );
        children.extend(send.media_note.clone().map(|n| forms::muted(n, t)));
        children.push(
            Switch::new("stats-log-switch")
                .checked(stats_log)
                .label("Write the stream's stats log")
                .accessibility_label("Write the stream's stats log (from the next start)")
                .on_click(move |checked, _, cx| run_command(&stats_model, Command::SetStatsLog(*checked), cx))
                .into_any_element(),
        );
        div().id("stream-settings").flex().flex_col().gap(px(8.)).children(children).into_any_element()
    }

    /// The area's forms, or `None` for an area without one yet.
    pub(crate) fn area_panel(&self, area: Area, f: &Frame, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = &f.t;
        let body: Vec<AnyElement> = match area {
            Area::Apps => vec![self.apps_form.clone().into_any_element()],
            Area::Devices => vec![self.sound_form.clone().into_any_element(), forms::devices::render(&self.model, t, cx)],
            Area::Settings => {
                let mut body = vec![forms::settings::render(&self.model, t, cx), self.stream_settings(f)];
                body.extend(forms::bt_idle::render(&self.model, t, cx));
                body.push(div().pt(px(6.)).child(self.driver_card(f)).into_any_element());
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
                .children(body)
                .into_any_element(),
        )
    }
}
