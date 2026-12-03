//! Small shared elements every look can use: the status glyph (a shape per
//! status, so status never depends on colour alone), a key hint, a banner,
//! and the list fallback (the rows of [`crate::core::fallback`]).

use std::f32::consts::PI;

use gpui::{
    canvas, div, point, prelude::*, px, AnyElement, App, Bounds, ElementId, Entity, PathBuilder, Pixels, Point, Role,
    SharedString,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::TestSupportExt as _;

use crate::core::command::Command;
use crate::core::fallback::{FallbackRow, FallbackSection};
use crate::core::status::{Shape, Status};
use crate::ui::model::AppModel;
use crate::ui::theme::{hsla, Tokens};

/// A runner for buttons: runs the command through the app model.
pub fn run_command(model: &Entity<AppModel>, command: Command, cx: &mut App) {
    model.update(cx, |m, cx| m.run(command, cx));
}

fn polygon(center: Point<Pixels>, radius: f32, sides: usize, rotation: f32) -> Vec<Point<Pixels>> {
    (0..sides)
        .map(|i| {
            let angle = rotation + 2.0 * PI * i as f32 / sides as f32;
            point(center.x + px(radius * angle.cos()), center.y + px(radius * angle.sin()))
        })
        .collect()
}

fn paint_glyph(shape: Shape, color: u32, ink: u32, bounds: Bounds<Pixels>, window: &mut gpui::Window) {
    let c = bounds.center();
    let r = f32::from(bounds.size.width.min(bounds.size.height)) / 2.0;
    let fill = |points: Vec<Point<Pixels>>| {
        let mut b = PathBuilder::fill();
        b.add_polygon(&points, true);
        b.build().ok()
    };
    let stroke = |width: f32, points: &[Point<Pixels>], closed: bool| {
        let mut b = PathBuilder::stroke(px(width));
        b.add_polygon(points, closed);
        b.build().ok()
    };
    let circle = |radius: f32, segments: usize| polygon(c, radius, segments, 0.0);
    match shape {
        Shape::Octagon => {
            if let Some(p) = fill(polygon(c, r, 8, PI / 8.0)) {
                window.paint_path(p, hsla(color));
            }
            // A bar: "stop".
            let w = r * 0.55;
            if let Some(p) = stroke(r * 0.28, &[point(c.x - px(w), c.y), point(c.x + px(w), c.y)], false) {
                window.paint_path(p, hsla(ink));
            }
        }
        Shape::Triangle => {
            let top = point(c.x, c.y - px(r));
            let left = point(c.x - px(r * 1.05), c.y + px(r * 0.85));
            let right = point(c.x + px(r * 1.05), c.y + px(r * 0.85));
            if let Some(p) = fill(vec![top, right, left]) {
                window.paint_path(p, hsla(color));
            }
            if let Some(p) = stroke(r * 0.22, &[point(c.x, c.y - px(r * 0.35)), point(c.x, c.y + px(r * 0.25))], false) {
                window.paint_path(p, hsla(ink));
            }
        }
        Shape::CheckCircle => {
            if let Some(p) = fill(circle(r, 24)) {
                window.paint_path(p, hsla(color));
            }
            let check = [
                point(c.x - px(r * 0.45), c.y + px(r * 0.02)),
                point(c.x - px(r * 0.1), c.y + px(r * 0.35)),
                point(c.x + px(r * 0.48), c.y - px(r * 0.3)),
            ];
            if let Some(p) = stroke(r * 0.24, &check, false) {
                window.paint_path(p, hsla(ink));
            }
        }
        Shape::Ring => {
            if let Some(p) = stroke(r * 0.3, &circle(r * 0.82, 24), true) {
                window.paint_path(p, hsla(color));
            }
        }
        Shape::HalfRing => {
            // Three dashes of a ring: "in progress".
            for start in [0.0f32, 2.0 * PI / 3.0, 4.0 * PI / 3.0] {
                let arc: Vec<_> = (0..=5)
                    .map(|i| {
                        let a = start + (PI / 2.0) * i as f32 / 5.0;
                        point(c.x + px(r * 0.8 * a.cos()), c.y + px(r * 0.8 * a.sin()))
                    })
                    .collect();
                if let Some(p) = stroke(r * 0.3, &arc, false) {
                    window.paint_path(p, hsla(color));
                }
            }
        }
        Shape::InfoSquare => {
            let s = r * 0.9;
            let square = vec![
                point(c.x - px(s), c.y - px(s)),
                point(c.x + px(s), c.y - px(s)),
                point(c.x + px(s), c.y + px(s)),
                point(c.x - px(s), c.y + px(s)),
            ];
            if let Some(p) = fill(square) {
                window.paint_path(p, hsla(color));
            }
            if let Some(p) = stroke(r * 0.24, &[point(c.x, c.y - px(r * 0.05)), point(c.x, c.y + px(r * 0.5))], false) {
                window.paint_path(p, hsla(ink));
            }
            if let Some(p) = stroke(r * 0.24, &[point(c.x, c.y - px(r * 0.5)), point(c.x, c.y - px(r * 0.3))], false) {
                window.paint_path(p, hsla(ink));
            }
        }
    }
}

/// The status glyph, `size` pixels square. Decorative: the row it sits in
/// names the status in its accessible label.
pub fn status_glyph(status: Status, tokens: &Tokens, size: f32) -> impl IntoElement {
    let color = tokens.status(status);
    let ink = tokens.status_ink;
    let shape = status.shape();
    div().size(px(size)).flex_none().child(
        canvas(|_, _, _| (), move |bounds, _, window, _| paint_glyph(shape, color, ink, bounds, window)).size_full(),
    )
}

/// A key hint ("⌘K"), muted.
pub fn kbd(keys: impl Into<SharedString>, tokens: &Tokens) -> impl IntoElement {
    div()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(4.))
        .border_1()
        .border_color(hsla(tokens.line_strong))
        .text_color(hsla(tokens.muted_text))
        .text_size(px(11.))
        .child(keys.into())
}

/// A problem (bad) or attention (warn) banner with recovery copy.
pub fn banner(id: impl Into<ElementId>, status: Status, title: impl Into<SharedString>, detail: impl Into<SharedString>, tokens: &Tokens) -> impl IntoElement {
    let title: SharedString = title.into();
    let bg = if status == Status::Problem { tokens.banner_bad } else { tokens.banner_warn };
    div()
        .id(id)
        .role(Role::Alert)
        .aria_label(SharedString::from(format!("{}: {}", status.label(), title)))
        .test_support()
        .flex()
        .gap(px(10.))
        .p(px(10.))
        .rounded(px(8.))
        .bg(hsla(bg))
        .child(status_glyph(status, tokens, 14.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                .child(div().text_color(hsla(tokens.muted_text)).child(detail.into())),
        )
}

/// The accessible name of a fallback row: status, title, detail.
pub fn row_label(row: &FallbackRow) -> SharedString {
    if row.detail.is_empty() {
        format!("{}: {}", row.status.label(), row.title).into()
    } else {
        format!("{}: {}. {}", row.status.label(), row.title, row.detail).into()
    }
}

/// One fallback row with its action buttons.
pub fn fallback_row(row: &FallbackRow, model: &Entity<AppModel>, tokens: &Tokens, selected: bool) -> AnyElement {
    let actions = row.actions.iter().enumerate().map(|(i, (label, command))| {
        let model = model.clone();
        let command = command.clone();
        let button = Button::new(ElementId::Name(format!("{}-action-{i}", row.id).into()))
            .label(label.clone())
            .small()
            .on_click(move |_, _, cx| run_command(&model, command.clone(), cx));
        if i == 0 { button.primary() } else { button.ghost() }
    });
    div()
        .id(ElementId::Name(format!("row-{}", row.id).into()))
        .role(Role::ListItem)
        .aria_label(row_label(row))
        .test_support()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(hsla(tokens.line))
        .when(selected, |d| d.bg(hsla(tokens.selection)))
        .child(status_glyph(row.status, tokens, 14.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().child(row.title.clone()))
                .when(!row.detail.is_empty(), |d| {
                    d.child(div().text_size(px(12.)).text_color(hsla(tokens.muted_text)).child(row.detail.clone()))
                }),
        )
        .child(div().flex().gap(px(6.)).children(actions))
        .into_any_element()
}

/// Sections of fallback rows under small headings.
pub fn fallback_list(sections: &[FallbackSection], model: &Entity<AppModel>, tokens: &Tokens, selected: Option<&str>) -> impl IntoElement {
    div().flex().flex_col().children(sections.iter().map(|section| fallback_section(section, model, tokens, selected)))
}

/// One section of fallback rows under its heading; `body` replaces the rows
/// (a look that shows the area's form there).
pub fn section_frame(id: &str, title: &str, tokens: &Tokens, body: AnyElement) -> AnyElement {
    div()
        .id(ElementId::Name(format!("section-{id}").into()))
        .role(Role::Group)
        .aria_label(SharedString::from(title.to_owned()))
        .test_support()
        .flex()
        .flex_col()
        .child(
            div()
                .id(ElementId::Name(format!("heading-{id}").into()))
                .role(Role::Heading)
                .px(px(12.))
                .pt(px(14.))
                .pb(px(4.))
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hsla(tokens.muted_text))
                .child(title.to_uppercase()),
        )
        .child(div().px(px(12.)).pb(px(8.)).child(body))
        .into_any_element()
}

/// One section of fallback rows under a small heading.
pub fn fallback_section(section: &FallbackSection, model: &Entity<AppModel>, tokens: &Tokens, selected: Option<&str>) -> AnyElement {
        div()
            .id(ElementId::Name(format!("section-{}", section.id).into()))
            .role(Role::List)
            .aria_label(SharedString::from(section.title))
            .test_support()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(ElementId::Name(format!("heading-{}", section.id).into()))
                    .role(Role::Heading)
                    .px(px(12.))
                    .pt(px(14.))
                    .pb(px(4.))
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hsla(tokens.muted_text))
                    .child(section.title.to_uppercase()),
            )
            .children(section.rows.iter().map(|row| fallback_row(row, model, tokens, selected == Some(row.id.as_str()))))
            .into_any_element()
}
