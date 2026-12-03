//! Reduce Motion. GPUI's `App::reduce_motion` is read from the system once
//! at start on macOS; [`follow_system`] reads it again (a look calls it when
//! its window becomes active), so a change in System Settings applies
//! without a restart. Looks check [`reduced`] before animating: no
//! ballistics, no turning reels, no blinking, at most 2 updates a second.

use gpui::App;

/// Reads the system setting again and applies it.
pub fn follow_system(cx: &mut App) {
    gpui_kit::base::apply_system_reduce_motion(cx);
}

/// Motion is reduced now.
pub fn reduced(cx: &App) -> bool {
    cx.reduce_motion()
}

/// Whether a blinking mark is lit at `seconds`, blinking at 1 Hz. Under
/// Reduce Motion it stays lit.
pub fn blink_lit(seconds: f64, reduced: bool) -> bool {
    reduced || seconds.fract() < 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blinking_stops_under_reduce_motion() {
        assert!(blink_lit(0.2, false));
        assert!(!blink_lit(0.7, false));
        assert!(blink_lit(0.7, true));
    }

    #[gpui::test]
    fn the_flag_is_read_from_the_app(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            assert!(reduced(cx));
            // In tests the system is not read: the flag stays as set.
            follow_system(cx);
            assert!(reduced(cx));
        });
    }
}
