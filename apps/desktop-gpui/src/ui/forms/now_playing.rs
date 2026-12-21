//! The Now Playing card: the artwork (fetched by its key, not polled), the
//! track line, and Previous, Play / Pause and Next for this Mac's player
//! (shown only while the player can be controlled).

use std::sync::Arc;

use gpui::{div, img, prelude::*, px, AnyElement, App, Entity, Image, ObjectFit, Role, SharedString};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::TestSupportExt as _;

use super::{command_button, muted};
use crate::core::now_playing::now_playing_vm;
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, Tokens};

/// `None` when nothing plays.
pub fn render(model: &Entity<AppModel>, t: &Tokens, cx: &App) -> Option<AnyElement> {
    player(model, t, cx, false)
}

pub fn route_row(model: &Entity<AppModel>, t: &Tokens, cx: &App) -> Option<AnyElement> {
    player(model, t, cx, true)
}

fn player(model: &Entity<AppModel>, t: &Tokens, cx: &App, inline: bool) -> Option<AnyElement> {
    let m = model.read(cx);
    let vm = now_playing_vm(m.snapshot())?;
    let artwork: Option<Arc<Image>> = m.artwork();
    let buttons = vm.controls.iter().map(|button| {
        let control = command_button(model, button.id, button.label, button.command.clone()).accessibility_label(button.accessible_label);
        if button.primary {
            control.primary()
        } else {
            control.ghost()
        }
    });
    Some(
        div()
            .id("form-now-playing")
            .role(Role::Group)
            .aria_label(SharedString::from(vm.label()))
            .test_support()
            .flex()
            .items_center()
            .gap(px(12.))
            .when(!inline, |d| d.p(px(10.)).rounded(px(8.)).border_1().border_color(hsla(t.line)))
            .child(match artwork {
                Some(image) => {
                    img(image).id("artwork").aria_label("Artwork").size(px(48.)).rounded(px(6.)).object_fit(ObjectFit::Cover).into_any_element()
                }
                None => div().size(px(48.)).rounded(px(6.)).bg(hsla(t.hover)).into_any_element(),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(vm.title.clone()))
                    .child(muted(vm.line.clone(), t)),
            )
            .when(!vm.controls.is_empty(), |d| {
                d.child(
                    div()
                        .id("now-playing-controls")
                        .role(Role::Group)
                        .aria_label("Player controls")
                        .test_support()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .children(buttons),
                )
            })
            .into_any_element(),
    )
}
