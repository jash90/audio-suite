//! Where the window opens: each look has its own default and minimum size,
//! and the window comes back where it was last left in that look, as long as
//! that place is still on a display. Pure; the shell feeds it the displays.

use serde::{Deserialize, Serialize};

/// A rectangle in screen points (GPUI's window coordinates).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self { x, y, width, height }
    }

    /// `self`'s size at `saved`'s place, or `self` when nothing is saved.
    /// After a look switch the window is where the previous look left it
    /// (GPUI cannot move an open window), so only its size belongs to the
    /// new look until the window opens again.
    pub fn resized_at(self, saved: Option<Rect>) -> Rect {
        saved.map_or(self, |s| Rect { width: self.width, height: self.height, ..s })
    }

    fn intersection_area(&self, other: &Rect) -> f32 {
        let w = (self.x + self.width).min(other.x + other.width) - self.x.max(other.x);
        let h = (self.y + self.height).min(other.y + other.height) - self.y.max(other.y);
        if w > 0.0 && h > 0.0 {
            w * h
        } else {
            0.0
        }
    }

    fn is_valid(&self) -> bool {
        [self.x, self.y, self.width, self.height].iter().all(|v| v.is_finite()) && self.width > 0.0 && self.height > 0.0
    }
}

/// A look's window size: what it opens with the first time, and the least
/// it can be resized to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowSize {
    pub default: (f32, f32),
    pub min: (f32, f32),
}

impl WindowSize {
    /// The command centre's (sidebar, list and inspector side by side).
    pub const WIDE: WindowSize = WindowSize { default: (1180.0, 760.0), min: (880.0, 540.0) };
    /// One column.
    pub const NARROW: WindowSize = WindowSize { default: (560.0, 760.0), min: (420.0, 480.0) };
}

/// Where to open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    /// Centred on the main display at this size.
    Centered { width: f32, height: f32 },
    At(Rect),
}

/// How much of a saved window must be on one display to put it back there
/// (the rest is not reachable with the mouse).
const MIN_VISIBLE: f32 = 0.5;

/// The placement for a look whose window was last at `saved` (`None`:
/// never), given the displays' usable areas. The size never goes below the
/// look's minimum or beyond the largest display; a place that is no longer
/// on a display (a monitor was unplugged) opens centred at the saved size.
pub fn place(saved: Option<Rect>, size: WindowSize, displays: &[Rect]) -> Placement {
    let largest = displays.iter().fold((0.0f32, 0.0f32), |acc, d| (acc.0.max(d.width), acc.1.max(d.height)));
    let (max_w, max_h) = if largest.0 > 0.0 && largest.1 > 0.0 { largest } else { (f32::MAX, f32::MAX) };
    // At least the minimum (a display smaller than that still gets it).
    let fit = |width: f32, height: f32| (width.min(max_w).max(size.min.0), height.min(max_h).max(size.min.1));
    let Some(saved) = saved.filter(Rect::is_valid) else {
        let (width, height) = fit(size.default.0, size.default.1);
        return Placement::Centered { width, height };
    };
    let (width, height) = fit(saved.width, saved.height);
    let rect = Rect { width, height, ..saved };
    let area = width * height;
    let on_screen = displays.iter().any(|d| d.intersection_area(&rect) >= area * MIN_VISIBLE);
    if on_screen {
        Placement::At(rect)
    } else {
        Placement::Centered { width, height }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: Rect = Rect { x: 0.0, y: 0.0, width: 1512.0, height: 945.0 };
    const SIDE: Rect = Rect { x: 1512.0, y: 0.0, width: 1920.0, height: 1080.0 };

    #[test]
    fn a_resize_after_a_switch_keeps_the_saved_place() {
        let now = Rect::new(40.0, 50.0, 600.0, 700.0);
        assert_eq!(now.resized_at(Some(Rect::new(900.0, 80.0, 560.0, 760.0))), Rect::new(900.0, 80.0, 600.0, 700.0));
        assert_eq!(now.resized_at(None), now, "nothing saved: where the window is");
    }

    #[test]
    fn first_open_is_centred_at_the_default() {
        assert_eq!(place(None, WindowSize::WIDE, &[MAIN]), Placement::Centered { width: 1180.0, height: 760.0 });
        assert_eq!(place(None, WindowSize::NARROW, &[]), Placement::Centered { width: 560.0, height: 760.0 });
    }

    #[test]
    fn a_saved_place_on_a_display_comes_back() {
        let saved = Rect::new(1700.0, 100.0, 900.0, 600.0);
        assert_eq!(place(Some(saved), WindowSize::WIDE, &[MAIN, SIDE]), Placement::At(saved));
    }

    #[test]
    fn an_unplugged_display_centres_at_the_saved_size() {
        let saved = Rect::new(1700.0, 100.0, 900.0, 600.0);
        assert_eq!(place(Some(saved), WindowSize::WIDE, &[MAIN]), Placement::Centered { width: 900.0, height: 600.0 });
    }

    #[test]
    fn sizes_are_clamped_to_the_minimum_and_the_largest_display() {
        let tiny = Rect::new(10.0, 10.0, 100.0, 80.0);
        assert_eq!(place(Some(tiny), WindowSize::WIDE, &[MAIN]), Placement::At(Rect::new(10.0, 10.0, 880.0, 540.0)));
        let huge = Rect::new(0.0, 0.0, 5000.0, 4000.0);
        assert_eq!(place(Some(huge), WindowSize::WIDE, &[MAIN]), Placement::At(Rect::new(0.0, 0.0, 1512.0, 945.0)));
        let garbage = Rect::new(f32::NAN, 0.0, 10.0, 10.0);
        assert_eq!(place(Some(garbage), WindowSize::WIDE, &[MAIN]), Placement::Centered { width: 1180.0, height: 760.0 });
    }
}
