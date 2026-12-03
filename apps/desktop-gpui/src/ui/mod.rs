//! Layer 2: services every look reuses. The app model ([`model`]), the
//! window shell that hosts a look ([`shell`]), the ⌘K palette
//! ([`palette`]), the key bindings ([`keys`]), the theme tokens
//! ([`theme`]), shared elements and the list fallback ([`widgets`]), the
//! menu-bar icon ([`tray`]) and the app lifecycle ([`app`]).

pub mod app;
pub mod keys;
pub mod levels;
pub mod model;
pub mod palette;
pub mod shell;
pub mod theme;
pub mod tray;
pub mod widgets;
