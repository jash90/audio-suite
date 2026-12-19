//! `suite-desktop-gpui`: the Audio Suite app (Dock and menu bar) with a
//! native GPUI window. Wires the live (or `--demo`) backend into the library.
//!
//! Options:
//! - `--demo`: a stand-in engine and driver; no audio, no network, no files.
//! - `--background`: start in the menu bar without opening the window.

use std::sync::Arc;

use gpui::{ActivationPolicy, KeyBinding, Menu, MenuItem};
use suite_desktop_gpui::core::command::Command;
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

gpui::actions!(audio_suite, [QuitApp]);

fn demo_backend() -> Arc<dyn Backend> {
    // Automatic mode, as the real default, with the driver to install.
    Arc::new(demo::backend(None, true))
}

fn live_backend() -> Result<(Arc<dyn Backend>, WindowSettingsStore), String> {
    let settings = FileSettingsStore::default_path().ok_or("no settings directory")?;
    let engine = LiveEngine::start().map_err(|e| format!("could not start the audio engine: {e}"))?;
    // A login item for this binary: the bundle's login agent (SMAppService,
    // starts with --background) or, for a development build, a LaunchAgent
    // of its own. An earlier build's main-app item (it opened the window at
    // login) moves to the agent; this runs after the instance guard, so the
    // --background copy a new registration may start exits at once.
    let mut login = SystemLoginItem::for_current_exe().unwrap_or_else(SystemLoginItem::unavailable);
    if let Err(error) = login.migrate() {
        log::warn!("login item: {error}");
    }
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
    let backend = CoreBackend::new(core, Box::new(DriverManager::system()))
        .with_services(services)
        .with_log_export()
        .with_updater(suite_desktop_core::updater::Updater::system(env!("CARGO_PKG_VERSION")));
    Ok((Arc::new(backend), WindowSettingsStore::beside(&settings)))
}

/// One app per user (`instance`): a later launch hands off and exits here,
/// before the engine starts. The demo backend claims nothing, so it skips
/// the check.
fn claim_instance(background: bool) -> Option<suite_desktop_gpui::instance::Guard> {
    use suite_desktop_gpui::instance::{self, Launch, SocketInstances, Start};
    let dir = FileSettingsStore::default_path()?.parent()?.to_path_buf();
    let launch = if background { Launch::Background } else { Launch::Window };
    match instance::start(&SocketInstances::in_dir(&dir), launch, |w| log::warn!("single instance: {w}")) {
        Start::Run(guard) => guard,
        Start::Exit { .. } => std::process::exit(0),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let demo = args.iter().any(|a| a == "--demo");
    let background = args.iter().any(|a| a == "--background");
    // Before anything that may fail: warnings and errors always reach the
    // file; "Detailed logs" (read with the settings) adds the rest.
    if !demo {
        if let Some(dir) = suite_desktop_core::diagnostics::default_dir() {
            if let Err(error) = suite_desktop_core::diagnostics::install(&dir, concat!("Audio Suite ", env!("CARGO_PKG_VERSION"))) {
                eprintln!("suite-desktop-gpui: no log file: {error}");
            }
        }
    }
    let instance = if demo { None } else { claim_instance(background) };
    let (show_requests, shown) = async_channel::unbounded::<()>();
    if let Some(guard) = instance {
        if let Err(error) = guard.serve(move || {
            let _ = show_requests.try_send(());
        }) {
            log::warn!("later launches cannot show this window: {error}");
        }
    }
    let (backend, store) = if demo {
        (demo_backend(), WindowSettingsStore::memory())
    } else {
        match live_backend() {
            Ok(pair) => pair,
            Err(error) => {
                log::error!("cannot start: {error}");
                eprintln!("suite-desktop-gpui: {error}");
                std::process::exit(1);
            }
        }
    };

    let application = gpui_kit::application();
    // Finder, Spotlight or the Dock opening the running app: show the window.
    application.on_reopen(|cx| {
        app::open_main_window(cx);
    });
    application.run(move |cx| {
        // In the Dock (a click opens the window) and in the menu bar, with
        // an app menu of its own; set before any window.
        cx.set_activation_policy(ActivationPolicy::Regular);
        cx.on_action(|_: &QuitApp, cx| app::handle_app_command(Command::Quit, cx));
        cx.bind_keys([KeyBinding::new("cmd-q", QuitApp, None)]);
        cx.set_menus([Menu::new("Audio Suite").items([MenuItem::action("Quit Audio Suite", QuitApp)])]);
        app::init(cx);
        let model = app::install_model(backend, store, cx);
        // The Dock's Quit, a logout or a restart quits without the Quit
        // command: the engine stops here then (after the command it is
        // stopped already).
        let quitting = model.clone();
        cx.on_app_quit(move |cx| {
            quitting.update(cx, |m, _| m.shutdown_now());
            async {}
        })
        .detach();
        model.update(cx, |m, cx| m.start_polling(cx));
        if let Err(error) = tray::install(&model, cx, app::handle_app_command) {
            log::warn!("no menu-bar icon: {error}");
        }
        if !background {
            app::open_main_window(cx);
        }
        // A later launch asked for the window (`instance`).
        cx.spawn(async move |cx: &mut gpui::AsyncApp| {
            while shown.recv().await.is_ok() {
                cx.update(|cx| {
                    app::open_main_window(cx);
                });
            }
        })
        .detach();
    });
}
