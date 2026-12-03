//! Audio Suite tray app: a menu-bar icon, a popover-style window with the
//! static UI in `ui/`, and the commands it invokes. All state and logic is
//! in `suite-desktop-core` ([`AppCore`]); each command here only locks it
//! and forwards.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod apps;
mod driver;
mod peers;

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use suite_desktop_core::live::LiveEngine;
use suite_desktop_core::model::UiState;
use suite_desktop_core::handoff::PeerPanel;
use suite_desktop_core::tray::TrayState;
use suite_desktop_core::{AppCore, FileSettingsStore, LoginItem};
use tauri::menu::{MenuBuilder, MenuItem, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, Rect, RunEvent, State, WebviewWindow, WindowEvent, Wry};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

/// "Launch at login" through the autostart plugin (a LaunchAgent on macOS).
struct Autostart(AppHandle);

impl LoginItem for Autostart {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        let manager = self.0.autolaunch();
        let result = if enabled { manager.enable() } else { manager.disable() };
        result.map_err(|e| format!("launch at login: {e}"))
    }
}

type Core = AppCore<LiveEngine, FileSettingsStore, Autostart>;

struct AppState {
    core: Mutex<Core>,
    /// When the window last hid on losing focus: a click on the tray icon
    /// takes the focus first, and must not show the window right again.
    hidden_at: Mutex<Option<Instant>>,
    /// The tray menu's Bluetooth idle status line (disabled item).
    /// `None` where the listener is not available (no menu line there).
    bt_idle_item: Option<MenuItem<Wry>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Commands run off the main thread (`async`): a start opens devices and
/// registers Bonjour, which must not freeze the tray. Async commands with
/// borrowed arguments must return a `Result`.
type Reply = Result<UiState, String>;

#[tauri::command(async)]
fn get_state(state: State<'_, AppState>) -> Reply {
    Ok(lock(&state.core).state())
}

#[tauri::command(async)]
fn refresh_devices(state: State<'_, AppState>) -> Reply {
    lock(&state.core).refresh_devices()
}

#[tauri::command(async)]
fn start_sending(state: State<'_, AppState>, device: Option<String>) -> Reply {
    lock(&state.core).start_sending(device)
}

#[tauri::command(async)]
fn stop_sending(state: State<'_, AppState>) -> Reply {
    lock(&state.core).stop_sending()
}

#[tauri::command(async)]
fn set_capture_device(state: State<'_, AppState>, device: Option<String>) -> Reply {
    lock(&state.core).set_capture_device(device)
}

#[tauri::command(async)]
fn set_sender_volume(state: State<'_, AppState>, volume: f32) -> Reply {
    lock(&state.core).set_sender_volume(volume)
}

#[tauri::command(async)]
fn set_sender_muted(state: State<'_, AppState>, muted: bool) -> Reply {
    lock(&state.core).set_sender_muted(muted)
}

#[tauri::command(async)]
fn set_quality(state: State<'_, AppState>, quality: String) -> Reply {
    lock(&state.core).set_quality(&quality)
}

#[tauri::command(async)]
fn select_receiver(state: State<'_, AppState>, receiver: Option<String>) -> Reply {
    lock(&state.core).select_receiver(receiver)
}

#[tauri::command(async)]
fn use_manual_address(state: State<'_, AppState>, address: String) -> Reply {
    lock(&state.core).use_manual_address(&address)
}

#[tauri::command(async)]
fn use_receivers(state: State<'_, AppState>) -> Reply {
    lock(&state.core).use_receivers()
}

#[tauri::command(async)]
fn set_media_control(state: State<'_, AppState>, enabled: bool) -> Reply {
    lock(&state.core).set_media_control(enabled)
}

/// "Stream when the Mac's output is iPhone (Mac Audio Bridge)".
#[tauri::command(async)]
fn set_follow_output(state: State<'_, AppState>, enabled: bool) -> Reply {
    lock(&state.core).set_follow_output(enabled)
}

#[tauri::command(async)]
fn use_iphone_output(state: State<'_, AppState>) -> Reply {
    lock(&state.core).use_iphone_output()
}

#[tauri::command(async)]
fn switch_back_output(state: State<'_, AppState>) -> Reply {
    lock(&state.core).switch_back_output()
}

#[tauri::command(async)]
fn resume_streaming(state: State<'_, AppState>) -> Reply {
    lock(&state.core).resume_streaming()
}

/// The phone mic's level meter (polled while mic audio arrives).
#[tauri::command(async)]
fn get_mic_level(state: State<'_, AppState>) -> Result<suite_desktop_core::app::MicLevelView, String> {
    Ok(lock(&state.core).mic_level())
}

/// The Now Playing artwork for `key` as a `data:` URL (kept out of the
/// polled state; `None`: the picture changed since).
#[tauri::command(async)]
fn get_artwork(state: State<'_, AppState>, key: String) -> Result<Option<String>, String> {
    Ok(lock(&state.core).artwork(&key))
}

#[tauri::command(async)]
fn start_receiving(state: State<'_, AppState>, mac: Option<String>) -> Reply {
    lock(&state.core).start_receiving(mac)
}

#[tauri::command(async)]
fn stop_receiving(state: State<'_, AppState>) -> Reply {
    lock(&state.core).stop_receiving()
}

#[tauri::command(async)]
fn set_receiver_volume(state: State<'_, AppState>, volume: f32) -> Reply {
    lock(&state.core).set_receiver_volume(volume)
}

#[tauri::command(async)]
fn set_latency(state: State<'_, AppState>, latency: String) -> Reply {
    lock(&state.core).set_latency(&latency)
}

#[tauri::command(async)]
fn set_launch_at_login(state: State<'_, AppState>, enabled: bool) -> Reply {
    lock(&state.core).set_launch_at_login(enabled)
}

#[tauri::command(async)]
fn set_bt_idle(state: State<'_, AppState>, enabled: bool, minutes: f64) -> Reply {
    lock(&state.core).set_bt_idle(enabled, minutes)
}

#[tauri::command(async)]
fn quit(app: AppHandle) {
    quit_app(&app);
}

/// Stops both sides and exits, on a thread of its own: the core mutex can
/// be held by a slow start (opening a device, a permission prompt), and the
/// main thread, which runs the tray menu, must never wait for it. The exit
/// comes only after the shutdown, so quitting cannot overtake it.
fn quit_app(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        if let Some(state) = app.try_state::<AppState>() {
            lock(&state.core).shutdown();
        }
        apps::shutdown(&app);
        app.exit(0);
    });
}

/// The tray's "Stop": off the main thread, for the same reason as
/// [`quit_app`]. In automatic mode it switches the Mac's output back
/// instead of stopping the sender ([`AppCore::stop_all`]).
fn stop_all(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        if let Some(state) = app.try_state::<AppState>() {
            lock(&state.core).stop_all();
        }
    });
}

/// Shows the window under the tray icon (`rect`: the icon's frame).
fn show_window(window: &WebviewWindow, rect: Option<Rect>) {
    if let Some(rect) = rect {
        let scale = window.scale_factor().unwrap_or(1.0);
        let icon = rect.position.to_physical::<f64>(scale);
        let icon_size = rect.size.to_physical::<f64>(scale);
        if let Ok(size) = window.outer_size() {
            let x = icon.x + icon_size.width / 2.0 - f64::from(size.width) / 2.0;
            let y = icon.y + icon_size.height + 4.0 * scale;
            let _ = window.set_position(PhysicalPosition::new(x, y));
        }
    } else {
        let _ = window.center();
    }
    let _ = window.show();
    let _ = window.set_focus();
    // The UI polls the state only while shown.
    let _ = window.emit("popover-shown", ());
}

fn toggle_window(app: &AppHandle, rect: Option<Rect>) {
    let Some(window) = app.get_webview_window("main") else { return };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        return;
    }
    let state = app.state::<AppState>();
    let just_hidden = lock(&state.hidden_at).is_some_and(|at| at.elapsed() < Duration::from_millis(300));
    if !just_hidden {
        show_window(&window, rect);
    }
}

const TRAY_IDLE: &[u8] = include_bytes!("../icons/tray.png");
const TRAY_ACTIVE: &[u8] = include_bytes!("../icons/tray-active.png");

/// Swaps the tray icon and tooltip for `state` (both icons are templates).
fn apply_tray_state(app: &AppHandle, state: TrayState) {
    let Some(tray) = app.tray_by_id("main") else { return };
    let bytes = if state.is_active() { TRAY_ACTIVE } else { TRAY_IDLE };
    if let Ok(icon) = tauri::image::Image::from_bytes(bytes) {
        let _ = tray.set_icon_templated(Some(icon));
    }
    let _ = tray.set_tooltip(Some(state.tooltip()));
}

/// Keeps the tray icon in step with the engine, whether or not the window
/// is open. Changes the icon only when the state changes.
fn watch_tray(app: AppHandle) {
    std::thread::spawn(move || {
        let mut shown = TrayState::Idle;
        let mut shown_line = String::new();
        loop {
            std::thread::sleep(Duration::from_millis(750));
            let Some(state) = app.try_state::<AppState>() else { continue };
            let (activity, line) = {
                let mut core = lock(&state.core);
                (core.activity(), core.bt_idle_menu_line())
            };
            if line != shown_line {
                if let Some(item) = &state.bt_idle_item {
                    let _ = item.set_text(&line);
                }
                shown_line = line;
            }
            let now = TrayState::from_activity(activity);
            if now != shown {
                apply_tray_state(&app, now);
                shown = now;
            }
        }
    });
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .manage(driver::DriverLock::default())
        .invoke_handler(tauri::generate_handler![
            get_state,
            refresh_devices,
            start_sending,
            stop_sending,
            set_capture_device,
            set_sender_volume,
            set_sender_muted,
            set_quality,
            select_receiver,
            use_manual_address,
            use_receivers,
            set_media_control,
            set_follow_output,
            use_iphone_output,
            switch_back_output,
            resume_streaming,
            get_mic_level,
            get_artwork,
            start_receiving,
            stop_receiving,
            set_receiver_volume,
            set_latency,
            set_launch_at_login,
            set_bt_idle,
            quit,
            apps::get_apps,
            apps::set_app_volume,
            apps::set_app_muted,
            apps::set_app_preset,
            apps::reset_app,
            apps::retry_apps,
            driver::get_driver,
            driver::install_driver,
            driver::remove_driver,
            peers::peer_state,
            peers::peer_set_enabled,
            peers::peer_start_pairing,
            peers::peer_cancel_pairing,
            peers::peer_join,
            peers::peer_move,
            peers::peer_forget,
            peers::peer_refresh,
        ])
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let settings_path = FileSettingsStore::default_path()
                .or_else(|| app.path().app_config_dir().ok().map(|dir| dir.join("desktop.json")))
                .ok_or("no settings directory")?;
            apps::manage(app.handle(), &settings_path);
            // Handoff between Macs: off until the user turns it on; when on,
            // it starts on a thread of its own (it reads the keychain).
            let peer_panel = peers::panel(Some(&settings_path));
            let starting = peer_panel.clone();
            std::thread::spawn(move || starting.start_if_enabled());
            app.manage(peer_panel);
            let engine = LiveEngine::start()?;
            let mut core = AppCore::new(engine, FileSettingsStore::new(settings_path), Autostart(app.handle().clone()));
            // The Bluetooth idle listener comes back when it was left on.
            core.resume_bt_idle();
            let bt_idle_item = if core.bt_idle_supported() {
                Some(MenuItemBuilder::with_id("bt-idle-status", core.bt_idle_menu_line()).enabled(false).build(app)?)
            } else {
                None
            };
            app.manage(AppState { core: Mutex::new(core), hidden_at: Mutex::new(None), bt_idle_item: bt_idle_item.clone() });
            // Automatic mode starts the sender at launch, off the main thread
            // (opening the control server, mDNS and the media system takes a
            // moment).
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                if let Some(state) = handle.try_state::<AppState>() {
                    lock(&state.core).launch();
                }
            });

            let open = MenuItemBuilder::with_id("open", "Open Audio Suite").build(app)?;
            let stop = MenuItemBuilder::with_id("stop", "Stop Sending and Receiving").build(app)?;
            let quit = MenuItemBuilder::with_id("quit", "Quit Audio Suite").accelerator("Cmd+Q").build(app)?;
            let mut menu = MenuBuilder::new(app).items(&[&open, &stop]).separator();
            if let Some(item) = &bt_idle_item {
                menu = menu.item(item).separator();
            }
            let menu = menu.item(&quit).build()?;
            TrayIconBuilder::with_id("main")
                // A template image: macOS tints it for the menu bar.
                .icon_templated(tauri::image::Image::from_bytes(TRAY_IDLE)?)
                .tooltip("Audio Suite")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => {
                        if let Some(window) = app.get_webview_window("main") {
                            show_window(&window, None);
                        }
                    }
                    "stop" => stop_all(app),
                    "quit" => quit_app(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, rect, .. } =
                        event
                    {
                        toggle_window(tray.app_handle(), Some(rect));
                    }
                })
                .build(app)?;
            watch_tray(app.handle().clone());

            if let Some(window) = app.get_webview_window("main") {
                // For screenshots and UI checks: open the window at launch,
                // without taking the focus.
                if std::env::var_os("AUDIO_SUITE_OPEN_WINDOW").is_some() {
                    let _ = window.center();
                    let _ = window.show();
                }
                let handle = app.handle().clone();
                window.on_window_event(move |event| match event {
                    // A popover: it goes away when something else is clicked.
                    WindowEvent::Focused(false) => {
                        if let Some(window) = handle.get_webview_window("main") {
                            let _ = window.hide();
                        }
                        *lock(&handle.state::<AppState>().hidden_at) = Some(Instant::now());
                    }
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        if let Some(window) = handle.get_webview_window("main") {
                            let _ = window.hide();
                        }
                    }
                    _ => {}
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the Audio Suite app");

    app.run(|app, event| match event {
        // Hiding the window must not end a menu-bar app.
        RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
        RunEvent::Exit => {
            if let Some(state) = app.try_state::<AppState>() {
                lock(&state.core).shutdown();
            }
            apps::shutdown(app);
            if let Some(panel) = app.try_state::<PeerPanel>() {
                panel.shutdown();
            }
        }
        _ => {}
    });
}
