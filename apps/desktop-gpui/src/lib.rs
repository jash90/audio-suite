//! The Audio Suite menu-bar app with a native GPUI window.
//!
//! Three layers, so a completely different look can be added later:
//! 1. [`core`]: state, commands, view models, feed. No GPUI types.
//! 2. [`ui`]: services every look reuses (palette, keys, theme, widgets,
//!    tray, the app model and the window shell).
//! 3. [`looks`]: each look owns its root view and layout and talks only to
//!    the two layers above.
//!
//! [`instance`] keeps one app running per user (process plumbing for the
//! binary, outside the three layers).

pub mod core;
pub mod instance;
pub mod looks;
pub mod ui;

#[cfg(test)]
mod coverage_tests;
#[cfg(test)]
mod forms_tests;
#[cfg(test)]
mod form_window_tests;
#[cfg(test)]
mod window_tests;
