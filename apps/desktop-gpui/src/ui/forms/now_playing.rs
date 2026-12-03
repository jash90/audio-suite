//! The Now Playing card: the artwork (fetched by its key, not polled) and
//! the track line.

use std::sync::Arc;

use gpui::{div, img, prelude::*, px, AnyElement, App, Entity, Image, ObjectFit, Role, SharedString};
use gpui_kit::TestSupportExt as _;

use super::muted;
use crate::core::now_playing::now_playing_vm;
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, Tokens};

/// `None` when nothing plays.
pub fn render(model: &Entity<AppModel>, t: &Tokens, cx: &App) -> Option<AnyElement> {
    let m = model.read(cx);
    let vm = now_playing_vm(m.snapshot())?;
    let artwork: Option<Arc<Image>> = m.artwork();
    Some(
        div()
            .id("form-now-playing")
            .role(Role::Group)
            .aria_label(SharedString::from(vm.label()))
            .test_support()
            .flex()
            .items_center()
            .gap(px(12.))
            .p(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(hsla(t.line))
            .child(match artwork {
                Some(image) => img(image).id("artwork").aria_label("Artwork").size(px(48.)).rounded(px(6.)).object_fit(ObjectFit::Cover).into_any_element(),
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
            .into_any_element(),
    )
}
