//! Screenshots of the rack for design review, rendered with the real macOS
//! renderer into an off-screen window (it never takes focus). Without
//! `RACK_SHOTS_DIR` it does nothing; with it, run
//! `RACK_SHOTS_DIR=<dir> cargo test -p suite-desktop-gpui --test rack_shots`.
//! No libtest harness: AppKit wants the main thread.

#[cfg(target_os = "macos")]
use std::sync::Arc;

#[cfg(target_os = "macos")]
use gpui::{px, size, AppContext as _, VisualTestAppContext};

#[cfg(target_os = "macos")]
use suite_desktop_gpui::core::command::{Area, Command};
#[cfg(target_os = "macos")]
use suite_desktop_gpui::core::look_id::{LookId, WindowSettingsStore};
#[cfg(target_os = "macos")]
use suite_desktop_gpui::ui::model::AppModel;
#[cfg(target_os = "macos")]
use suite_desktop_gpui::ui::shell::Shell;
#[cfg(target_os = "macos")]
use suite_desktop_gpui::ui::theme;

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    let Some(dir) = std::env::var_os("RACK_SHOTS_DIR").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    // A taller window shows every unit at once (`RACK_SHOTS_HEIGHT=2600`).
    let height = std::env::var("RACK_SHOTS_HEIGHT").ok().and_then(|h| h.parse::<f32>().ok()).unwrap_or(860.);
    let mut cx = VisualTestAppContext::new(gpui_kit::platform::current_platform(false));
    cx.update(suite_desktop_gpui::ui::app::init);
    for (name, dark, sending) in [("dark-idle", true, false), ("dark-sending", true, true), ("light-sending", false, true)] {
        let backend = Arc::new(suite_desktop_gpui::core::demo::backend(Some("1.0"), false));
        let model = cx.new(|_| AppModel::new(backend, WindowSettingsStore::memory()));
        cx.update(|cx| {
            model.update(cx, |m, cx| {
                m.run(Command::SwitchLook(LookId::Rack), cx);
                m.refresh(cx);
            })
        });
        cx.run_until_parked();
        if sending {
            cx.update(|cx| model.update(cx, |m, cx| m.run(Command::StartSending, cx)));
            cx.run_until_parked();
            cx.update(|cx| model.update(cx, |m, cx| m.refresh(cx)));
            cx.run_until_parked();
        }
        let shell_model = model.clone();
        let window = cx
            .open_offscreen_window(size(px(1180.), px(height)), move |window, cx| {
                // As `gpui_kit::open_window`: the component root hosts the view.
                let shell = cx.new(|cx| Shell::new(shell_model, window, cx));
                cx.new(|cx| gpui_kit::base::Root::new(shell, window, cx))
            })
            .unwrap();
        // The shell follows the system appearance; pin the finish instead.
        cx.update_window(window.into(), |_, window, cx| {
            theme::apply(suite_desktop_gpui::looks::look(LookId::Rack).tokens(dark), cx);
            window.refresh();
        })
        .unwrap();
        cx.run_until_parked();
        let image = cx.capture_screenshot(window.into()).unwrap();
        image.save(dir.join(format!("rack-{name}.png"))).unwrap();
        // The lower units, scrolled to as navigation does.
        if name == "dark-sending" {
            for area in [Area::Settings, Area::Devices, Area::Network] {
                cx.update(|cx| model.update(cx, |m, cx| m.run(Command::Navigate(area), cx)));
                cx.run_until_parked();
                cx.update_window(window.into(), |_, window, _| window.refresh()).unwrap();
                cx.run_until_parked();
                let image = cx.capture_screenshot(window.into()).unwrap();
                image.save(dir.join(format!("rack-{name}-{}.png", area.label().to_lowercase()))).unwrap();
            }
        }
        cx.update_window(window.into(), |_, window, _| window.remove_window()).unwrap();
        cx.run_until_parked();
    }
}
