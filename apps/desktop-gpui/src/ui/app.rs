//! App lifecycle: a menu-bar app (no Dock icon), the tray, one window that
//! is closed rather than hidden and reopened from the tray, and Quit that
//! stops the audio off the main thread first.

use std::sync::Arc;

use gpui::{px, size, AnyWindowHandle, App, AppContext as _, Bounds, Entity, Global, TitlebarOptions, WindowBounds, WindowOptions};

use crate::core::backend::Backend;
use crate::core::command::Command;
use crate::core::look_id::WindowSettingsStore;
use crate::ui::model::{AppModel, GlobalModel, ModelEvent};
use crate::ui::shell::Shell;

/// The open window, if any.
#[derive(Default)]
struct MainWindow(Option<AnyWindowHandle>);

impl Global for MainWindow {}

/// Everything GPUI needs before the first window: components, keys.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    crate::ui::keys::bind(cx);
}

/// Creates the app model and registers it as the global one.
pub fn install_model(backend: Arc<dyn Backend>, store: WindowSettingsStore, cx: &mut App) -> Entity<AppModel> {
    let model = cx.new(|_| AppModel::new(backend, store));
    cx.set_global(GlobalModel(model.clone()));
    cx.set_global(MainWindow::default());
    // One handler for every window this app opens (registered once: GPUI
    // keeps window-closed handlers for the app's lifetime).
    let closed_model = model.clone();
    cx.on_window_closed(move |cx, closed| {
        let ours = cx.try_global::<MainWindow>().and_then(|w| w.0).is_some_and(|h| h.window_id() == closed);
        if ours {
            cx.global_mut::<MainWindow>().0 = None;
            closed_model.update(cx, |m, cx| m.set_window_open(false, cx));
        }
    })
    .detach();
    cx.subscribe(&model, |_, event: &ModelEvent, cx| {
        if let ModelEvent::Intent(command @ (Command::ShowWindow | Command::Quit)) = event {
            handle_app_command(command.clone(), cx);
        }
    })
    .detach();
    model
}

/// The commands that act on the app rather than on a window.
pub fn handle_app_command(command: Command, cx: &mut App) {
    let Some(model) = cx.try_global::<GlobalModel>().map(|g| g.0.clone()) else { return };
    match command {
        Command::ShowWindow => {
            open_main_window(cx);
        }
        Command::Quit => model.update(cx, |m, cx| m.shutdown(cx, |cx| cx.quit())),
        other => model.update(cx, |m, cx| m.run(other, cx)),
    }
}

/// Opens the window, or brings the open one forward.
pub fn open_main_window(cx: &mut App) -> Option<AnyWindowHandle> {
    let model = cx.try_global::<GlobalModel>()?.0.clone();
    if let Some(handle) = cx.global::<MainWindow>().0 {
        if handle.update(cx, |_, window, _| window.activate_window()).is_ok() {
            cx.activate(true);
            return Some(handle);
        }
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1180.), px(760.)), cx))),
        window_min_size: Some(size(px(880.), px(540.))),
        titlebar: Some(TitlebarOptions { title: Some("Audio Suite".into()), ..Default::default() }),
        ..Default::default()
    };
    let shell_model = model.clone();
    let (handle, _) = gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| Shell::new(shell_model, window, cx))).ok()?;
    cx.global_mut::<MainWindow>().0 = Some(handle);
    model.update(cx, |m, cx| m.set_window_open(true, cx));
    cx.activate(true);
    Some(handle)
}
