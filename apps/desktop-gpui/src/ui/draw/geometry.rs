//! Pure geometry and value maths for drawn controls: angles on a knob's
//! sweep, points on arcs and sagging cables, and how keys and drags move a
//! value. No GPUI types beyond plain numbers, so all of it is unit-tested.

use std::f32::consts::PI;

/// A knob turns through 270°, from the lower left (7:30) to the lower
/// right (4:30), clockwise. Angles are radians, 0 = 3 o'clock, growing
/// clockwise (screen y points down).
pub const KNOB_START: f32 = 0.75 * PI;
pub const KNOB_SWEEP: f32 = 1.5 * PI;

/// The angle of a knob at `fraction` (0 ..= 1) of its sweep.
pub fn knob_angle(fraction: f32) -> f32 {
    KNOB_START + KNOB_SWEEP * fraction.clamp(0.0, 1.0)
}

/// The point `radius` away from `center` at `angle`.
pub fn polar(center: (f32, f32), radius: f32, angle: f32) -> (f32, f32) {
    (center.0 + radius * angle.cos(), center.1 + radius * angle.sin())
}

/// `segments + 1` points along an arc from `start` to `end` (radians).
pub fn arc_points(center: (f32, f32), radius: f32, start: f32, end: f32, segments: usize) -> Vec<(f32, f32)> {
    let segments = segments.max(1);
    (0..=segments).map(|i| polar(center, radius, start + (end - start) * i as f32 / segments as f32)).collect()
}

/// A cable hanging between `a` and `b`: a quadratic curve whose middle sags
/// `sag` pixels below the straight line, as `segments + 1` points.
pub fn sag_points(a: (f32, f32), b: (f32, f32), sag: f32, segments: usize) -> Vec<(f32, f32)> {
    let segments = segments.max(1);
    let control = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0 + 2.0 * sag);
    (0..=segments)
        .map(|i| {
            let t = i as f32 / segments as f32;
            let u = 1.0 - t;
            (u * u * a.0 + 2.0 * u * t * control.0 + t * t * b.0, u * u * a.1 + 2.0 * u * t * control.1 + t * t * b.1)
        })
        .collect()
}

/// A needle's angle for `fraction` of a meter's scale: a 90° fan centred on
/// straight up, as on a VU meter.
pub fn needle_angle(fraction: f32) -> f32 {
    -0.75 * PI + 0.5 * PI * fraction.clamp(0.0, 1.0)
}

/// A control's value range. `step` 0 means continuous.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ValueRange {
    pub min: f32,
    pub max: f32,
    pub step: f32,
}

/// What a key does to a value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyMove {
    /// Steps up (positive) or down (negative).
    By(f32),
    ToMin,
    ToMax,
}

/// Page Up / Page Down move this many steps.
pub const PAGE_STEPS: f32 = 10.0;
/// A vertical drag over this many pixels moves a knob through its range.
pub const KNOB_DRAG_PIXELS: f32 = 160.0;

/// The move for `key` (a GPUI key name) without modifiers, or `None`.
pub fn key_move(key: &str) -> Option<KeyMove> {
    match key {
        "up" | "right" => Some(KeyMove::By(1.0)),
        "down" | "left" => Some(KeyMove::By(-1.0)),
        "pageup" => Some(KeyMove::By(PAGE_STEPS)),
        "pagedown" => Some(KeyMove::By(-PAGE_STEPS)),
        "home" => Some(KeyMove::ToMin),
        "end" => Some(KeyMove::ToMax),
        _ => None,
    }
}

impl ValueRange {
    pub const fn new(min: f32, max: f32, step: f32) -> Self {
        Self { min, max, step }
    }

    /// The step keys and assistive technology use: the range's own, or a
    /// hundredth of the range when it is continuous.
    pub fn key_step(&self) -> f32 {
        if self.step > 0.0 {
            self.step
        } else {
            (self.max - self.min) / 100.0
        }
    }

    /// `value` inside the range, on the nearest step counted from `min`.
    pub fn snap(&self, value: f32) -> f32 {
        let value = if value.is_finite() { value.clamp(self.min, self.max) } else { self.min };
        if self.step > 0.0 {
            (self.min + ((value - self.min) / self.step).round() * self.step).clamp(self.min, self.max)
        } else {
            value
        }
    }

    /// Where `value` sits, 0 ..= 1.
    pub fn fraction(&self, value: f32) -> f32 {
        let span = self.max - self.min;
        if span <= 0.0 {
            0.0
        } else {
            ((value - self.min) / span).clamp(0.0, 1.0)
        }
    }

    pub fn from_fraction(&self, fraction: f32) -> f32 {
        self.snap(self.min + (self.max - self.min) * fraction.clamp(0.0, 1.0))
    }

    /// `value` after `key_move`.
    pub fn apply(&self, value: f32, key_move: KeyMove) -> f32 {
        match key_move {
            KeyMove::By(steps) => self.snap(value + steps * self.key_step()),
            KeyMove::ToMin => self.min,
            KeyMove::ToMax => self.max,
        }
    }

    /// A knob dragged `rise` pixels upward (negative: down) from where the
    /// drag began at `start`.
    pub fn drag_knob(&self, start: f32, rise: f32) -> f32 {
        self.from_fraction(self.fraction(start) + rise / KNOB_DRAG_PIXELS)
    }

    /// A vertical fader whose track spans `top ..= bottom` pixels, with the
    /// pointer at `y`: the top is the maximum.
    pub fn fader_at(&self, y: f32, top: f32, bottom: f32) -> f32 {
        let height = bottom - top;
        if height <= 0.0 {
            return self.min;
        }
        self.from_fraction(1.0 - (y - top) / height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3
    }

    #[test]
    fn a_knob_sweeps_from_lower_left_to_lower_right() {
        let c = (0.0, 0.0);
        let low = polar(c, 1.0, knob_angle(0.0));
        let mid = polar(c, 1.0, knob_angle(0.5));
        let high = polar(c, 1.0, knob_angle(1.0));
        assert!(low.0 < 0.0 && low.1 > 0.0, "lower left {low:?}");
        assert!(close(mid, (0.0, -1.0)), "straight up {mid:?}");
        assert!(high.0 > 0.0 && high.1 > 0.0, "lower right {high:?}");
        assert_eq!(knob_angle(-1.0), knob_angle(0.0));
        assert_eq!(knob_angle(2.0), knob_angle(1.0));
    }

    #[test]
    fn needles_fan_out_around_straight_up() {
        let left = polar((0.0, 0.0), 1.0, needle_angle(0.0));
        let up = polar((0.0, 0.0), 1.0, needle_angle(0.5));
        let right = polar((0.0, 0.0), 1.0, needle_angle(1.0));
        assert!(close(up, (0.0, -1.0)));
        assert!(left.0 < 0.0 && left.1 < 0.0 && right.0 > 0.0 && right.1 < 0.0);
    }

    #[test]
    fn arcs_and_cables_start_and_end_where_asked() {
        let arc = arc_points((10.0, 10.0), 5.0, 0.0, PI, 4);
        assert_eq!(arc.len(), 5);
        assert!(close(arc[0], (15.0, 10.0)) && close(arc[4], (5.0, 10.0)));
        assert!(close(arc[2], (10.0, 15.0)), "clockwise: through the bottom");
        let cable = sag_points((0.0, 0.0), (100.0, 0.0), 30.0, 10);
        assert_eq!(cable.len(), 11);
        assert!(close(cable[0], (0.0, 0.0)) && close(cable[10], (100.0, 0.0)));
        assert!(close(cable[5], (50.0, 30.0)), "the middle sags by `sag`");
        assert_eq!(sag_points((0.0, 0.0), (1.0, 1.0), 0.0, 0).len(), 2);
    }

    #[test]
    fn keys_step_snap_and_jump_to_the_ends() {
        let volume = ValueRange::new(0.0, 100.0, 1.0);
        assert_eq!(volume.apply(50.0, key_move("up").unwrap()), 51.0);
        assert_eq!(volume.apply(50.0, key_move("left").unwrap()), 49.0);
        assert_eq!(volume.apply(50.0, key_move("pageup").unwrap()), 60.0);
        assert_eq!(volume.apply(95.0, key_move("pageup").unwrap()), 100.0);
        assert_eq!(volume.apply(50.0, key_move("home").unwrap()), 0.0);
        assert_eq!(volume.apply(50.0, key_move("end").unwrap()), 100.0);
        assert_eq!(key_move("a"), None);
        let continuous = ValueRange::new(0.0, 2.0, 0.0);
        assert_eq!(continuous.key_step(), 0.02);
        assert_eq!(continuous.snap(0.123), 0.123);
        let detents = ValueRange::new(0.0, 3.0, 1.0);
        assert_eq!(detents.snap(1.6), 2.0);
        assert_eq!(detents.snap(f32::NAN), 0.0);
        assert_eq!(detents.snap(9.0), 3.0);
    }

    #[test]
    fn drags_map_to_values() {
        let volume = ValueRange::new(0.0, 100.0, 1.0);
        assert_eq!(volume.drag_knob(50.0, KNOB_DRAG_PIXELS / 4.0), 75.0);
        assert_eq!(volume.drag_knob(50.0, -KNOB_DRAG_PIXELS), 0.0);
        assert_eq!(volume.fader_at(0.0, 0.0, 200.0), 100.0, "the top is the maximum");
        assert_eq!(volume.fader_at(150.0, 0.0, 200.0), 25.0);
        assert_eq!(volume.fader_at(500.0, 0.0, 200.0), 0.0);
        assert_eq!(volume.fader_at(10.0, 5.0, 5.0), 0.0);
        assert_eq!(volume.fraction(25.0), 0.25);
        assert_eq!(ValueRange::new(1.0, 1.0, 0.0).fraction(1.0), 0.0);
    }
}
