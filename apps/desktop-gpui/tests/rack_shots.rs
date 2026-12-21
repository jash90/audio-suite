//! Screenshots of a look (the rack unless `RACK_SHOTS_LOOK` names
//! another: `command-centre`) for design review, rendered with the real macOS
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
    let look = std::env::var("RACK_SHOTS_LOOK").ok().and_then(|k| LookId::from_key(&k)).unwrap_or(LookId::Rack);
    let mut cx = VisualTestAppContext::new(gpui_kit::platform::current_platform(false));
    cx.update(suite_desktop_gpui::ui::app::init);
    let width = if look == LookId::CommandCentre { 1440. } else { 1180. };
    for (name, dark, sending) in
        [("light-idle", false, false), ("dark-idle", true, false), ("dark-sending", true, true), ("light-sending", false, true)]
    {
        let backend = Arc::new(suite_desktop_gpui::core::demo::backend(Some("1.0"), false));
        let model = cx.new(|_| AppModel::new(backend, WindowSettingsStore::memory()));
        cx.update(|cx| {
            model.update(cx, |m, cx| {
                m.run(Command::SwitchLook(look), cx);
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
            .open_offscreen_window(size(px(width), px(height)), move |window, cx| {
                // As `gpui_kit::open_window`: the component root hosts the view.
                let shell = cx.new(|cx| Shell::new(shell_model, window, cx));
                cx.new(|cx| gpui_kit::base::Root::new(shell, window, cx))
            })
            .unwrap();
        // The shell follows the system appearance; pin the finish instead.
        cx.update_window(window.into(), |_, window, cx| {
            theme::apply(suite_desktop_gpui::looks::look(look).tokens(dark), cx);
            window.refresh();
        })
        .unwrap();
        cx.run_until_parked();
        let image = cx.capture_screenshot(window.into()).unwrap();
        let prefix = look.key();
        image.save(dir.join(format!("{prefix}-{name}.png"))).unwrap();
        // The lower units (every area in the other looks), as navigation goes.
        if name == "dark-sending" {
            let areas: Vec<Area> = if look == LookId::Rack { vec![Area::Settings, Area::Devices, Area::Network] } else { Area::ALL.to_vec() };
            for area in areas {
                cx.update(|cx| model.update(cx, |m, cx| m.run(Command::Navigate(area), cx)));
                cx.run_until_parked();
                cx.update_window(window.into(), |_, window, _| window.refresh()).unwrap();
                cx.run_until_parked();
                let image = cx.capture_screenshot(window.into()).unwrap();
                image.save(dir.join(format!("{prefix}-{name}-{}.png", area.label().to_lowercase()))).unwrap();
            }
        }
        cx.update_window(window.into(), |_, window, _| window.remove_window()).unwrap();
        cx.run_until_parked();
        // The menu-bar panel, in the same state and finish.
        let panel_model = model.clone();
        let panel = cx
            .open_offscreen_window(
                size(px(suite_desktop_gpui::ui::panel::PANEL_WIDTH), px(suite_desktop_gpui::ui::panel::PANEL_HEIGHT)),
                move |window, cx| {
                    let panel = cx.new(|cx| suite_desktop_gpui::ui::panel::MenuBarPanel::new(panel_model, window, cx));
                    cx.new(|cx| gpui_kit::base::Root::new(panel, window, cx))
                },
            )
            .unwrap();
        cx.update_window(panel.into(), |_, window, cx| {
            theme::apply(suite_desktop_gpui::looks::look(look).tokens(dark), cx);
            window.refresh();
        })
        .unwrap();
        cx.run_until_parked();
        let image = cx.capture_screenshot(panel.into()).unwrap();
        image.save(dir.join(format!("panel-{}-{name}.png", look.key()))).unwrap();
        if name == "light-idle" && look == LookId::CommandCentre {
            use suite_desktop_gpui::core::devices_area::HandoffAction;
            cx.update(|cx| model.update(cx, |m, cx| m.run(Command::Handoff(HandoffAction::SetEnabled(true)), cx)));
            cx.run_until_parked();
            cx.update_window(panel.into(), |_, window, _| window.refresh()).unwrap();
            cx.run_until_parked();
            cx.capture_screenshot(panel.into()).unwrap().save(dir.join("panel-bluetooth.png")).unwrap();
        }
        cx.update_window(panel.into(), |_, window, _| window.remove_window()).unwrap();
        cx.run_until_parked();
    }
}
