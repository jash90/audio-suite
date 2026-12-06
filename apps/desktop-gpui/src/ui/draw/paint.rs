//! Painting helpers for `canvas` closures: polylines, discs, rings, arcs,
//! needles and the shaped status LEDs, from plain `(x, y)` points in window
//! pixels. GPUI rebuilds every path each frame (there is no path cache), so
//! many small marks (LED rows, meter segments) are better drawn as quads
//! with `div`s; these helpers are for the few curved things per control.

use std::f32::consts::PI;

use gpui::{point, px, Background, Bounds, PathBuilder, Pixels, Point, Window};

use crate::core::status::Shape;
use crate::ui::draw::geometry::{arc_points, polar};
use crate::ui::theme::hsla;

fn to_points(points: &[(f32, f32)]) -> Vec<Point<Pixels>> {
    points.iter().map(|(x, y)| point(px(*x), px(*y))).collect()
}

/// The centre and the radius of the largest circle in `bounds`.
pub fn circle_in(bounds: Bounds<Pixels>) -> ((f32, f32), f32) {
    let c = bounds.center();
    ((f32::from(c.x), f32::from(c.y)), f32::from(bounds.size.width.min(bounds.size.height)) / 2.0)
}

/// A line through `points`, `width` pixels wide.
pub fn stroke(window: &mut Window, points: &[(f32, f32)], width: f32, closed: bool, fill: impl Into<Background>) {
    if points.len() < 2 {
        return;
    }
    let mut builder = PathBuilder::stroke(px(width));
    builder.add_polygon(&to_points(points), closed);
    if let Ok(path) = builder.build() {
        window.paint_path(path, fill);
    }
}

/// A filled polygon.
pub fn fill(window: &mut Window, points: &[(f32, f32)], fill: impl Into<Background>) {
    if points.len() < 3 {
        return;
    }
    let mut builder = PathBuilder::fill();
    builder.add_polygon(&to_points(points), true);
    if let Ok(path) = builder.build() {
        window.paint_path(path, fill);
    }
}

/// A filled disc (a 32-gon; at control sizes it reads as round).
pub fn disc(window: &mut Window, center: (f32, f32), radius: f32, background: impl Into<Background>) {
    let points: Vec<_> = (0..32).map(|i| polar(center, radius, 2.0 * PI * i as f32 / 32.0)).collect();
    fill(window, &points, background);
}

/// An arc from `start` to `end` (radians, clockwise from 3 o'clock).
pub fn arc(window: &mut Window, center: (f32, f32), radius: f32, start: f32, end: f32, width: f32, color: u32) {
    let segments = ((end - start).abs() / (PI / 24.0)).ceil().max(2.0) as usize;
    stroke(window, &arc_points(center, radius, start, end, segments), width, false, hsla(color));
}

/// A needle or pointer from `inner` to `outer` radius at `angle`.
pub fn needle(window: &mut Window, center: (f32, f32), inner: f32, outer: f32, angle: f32, width: f32, color: u32) {
    stroke(window, &[polar(center, inner, angle), polar(center, outer, angle)], width, false, hsla(color));
}

/// A status LED of `radius`: its shape tells the status without colour
/// (filled disc for ok, triangle for attention, diamond for a problem, a
/// thick ring for progress or info, a thin ring for off).
pub fn led(window: &mut Window, shape: Shape, center: (f32, f32), radius: f32, color: u32, off: u32) {
    let (x, y) = center;
    let r = radius;
    match shape {
        Shape::CheckCircle => disc(window, center, r, hsla(color)),
        Shape::Triangle => fill(window, &[(x, y - r), (x + r * 1.1, y + r * 0.9), (x - r * 1.1, y + r * 0.9)], hsla(color)),
        Shape::Octagon => fill(window, &[(x, y - r * 1.15), (x + r * 1.15, y), (x, y + r * 1.15), (x - r * 1.15, y)], hsla(color)),
        Shape::HalfRing | Shape::InfoSquare => {
            let points: Vec<_> = (0..24).map(|i| polar(center, r * 0.78, 2.0 * PI * i as f32 / 24.0)).collect();
            stroke(window, &points, r * 0.45, true, hsla(color));
        }
        Shape::Ring => {
            let points: Vec<_> = (0..24).map(|i| polar(center, r * 0.85, 2.0 * PI * i as f32 / 24.0)).collect();
            stroke(window, &points, r * 0.3, true, hsla(off));
        }
    }
}
