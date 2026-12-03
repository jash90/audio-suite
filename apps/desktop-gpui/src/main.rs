//! `suite-desktop-gpui`: the Audio Suite menu-bar app with a native GPUI
//! window. Wires the live (or `--demo`) backend into the library.
//!
//! Options:
//! - `--demo`: a stand-in engine and driver; no audio, no network, no files.
//! - `--background`: start in the menu bar without opening the window.

use std::sync::Arc;

use gpui::ActivationPolicy;
use suite_desktop_core::apps::AppsPanel;
use suite_desktop_core::driver::DriverManager;
use suite_desktop_core::handoff;
use suite_desktop_core::live::LiveEngine;
use suite_desktop_core::login_item::SystemLoginItem;
use suite_desktop_core::{AppCore, FileSettingsStore};
use suite_desktop_gpui::core::backend::{Backend, CoreBackend};
use suite_desktop_gpui::core::demo;
use suite_desktop_gpui::core::services::Services;
use suite_desktop_gpui::core::look_id::WindowSettingsStore;
use suite_desktop_gpui::ui::{app, tray};

fn demo_backend() -> Arc<dyn Backend> {
    // Automatic mode, as the real default, with the driver to install.
    Arc::new(demo::backend(None, true))
}

fn live_backend() -> Result<(Arc<dyn Backend>, WindowSettingsStore), String> {
    let settings = FileSettingsStore::default_path().ok_or("no settings directory")?;
    let engine = LiveEngine::start().map_err(|e| format!("could not start the audio engine: {e}"))?;
    // A login item for this binary: the bundle (SMAppService) or, for a
    // development build, a LaunchAgent of its own.
    let login = SystemLoginItem::for_current_exe().unwrap_or_else(SystemLoginItem::unavailable);
    let mut core = AppCore::new(engine, FileSettingsStore::new(settings.clone()), login);
    // As the Tauri shell: automatic mode starts, the Bluetooth idle
    // listener comes back when it was left on.
    core.launch();
    core.resume_bt_idle();
    // Per-app audio and handoff between Macs, as the Tauri shell: handoff
    // starts on a thread of its own when it was left on (it reads the
    // keychain).
    let peers = handoff::system_panel(Some(&settings));
    let starting = peers.clone();
    std::thread::spawn(move || starting.start_if_enabled());
    let services = Services { apps: Box::new(AppsPanel::start(&settings)), handoff: Box::new(peers) };
    let backend = CoreBackend::new(core, Box::new(DriverManager::system())).with_services(services);
    Ok((Arc::new(backend), WindowSettingsStore::beside(&settings)))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let demo = args.iter().any(|a| a == "--demo");
    let background = args.iter().any(|a| a == "--background");
    let (backend, store) = if demo {
        (demo_backend(), WindowSettingsStore::memory())
    } else {
        match live_backend() {
            Ok(pair) => pair,
            Err(error) => {
                eprintln!("suite-desktop-gpui: {error}");
                std::process::exit(1);
            }
        }
    };

    gpui_kit::application().run(move |cx| {
        // A menu-bar app: no Dock icon, no app menu, set before any window.
        cx.set_activation_policy(ActivationPolicy::Accessory);
        app::init(cx);
        let model = app::install_model(backend, store, cx);
        model.update(cx, |m, cx| m.start_polling(cx));
        if let Err(error) = tray::install(&model, cx, app::handle_app_command) {
            eprintln!("suite-desktop-gpui: no menu-bar icon: {error}");
        }
        if !background {
            app::open_main_window(cx);
        }
    });
}
