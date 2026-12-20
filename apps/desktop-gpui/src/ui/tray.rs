//! The menu-bar icon (tray-icon): a left click opens the panel
//! (`ui::panel`), a right click its native menu (muda). Created on the
//! main thread inside GPUI's run loop; muda calls its event handler on the
//! main thread too, and the handler only forwards the command through a
//! channel to a GPUI task, so no AppKit callback ever re-enters GPUI.

use gpui::{App, AsyncApp, Entity, Global};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::core::command::Command;
use crate::core::tray_model::{command_for_menu_id, TrayIconKind, TrayVm, MENU};
use crate::ui::model::AppModel;

const IDLE_PNG: &[u8] = include_bytes!("../../../desktop/icons/tray.png");
const ACTIVE_PNG: &[u8] = include_bytes!("../../../desktop/icons/tray-active.png");

/// An RGBA image.
#[derive(Clone, Debug, PartialEq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub fn decode_png(bytes: &[u8]) -> Result<Rgba, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buffer = vec![0; reader.output_buffer_size().ok_or("image too large")?];
    let info = reader.next_frame(&mut buffer).map_err(|e| e.to_string())?;
    buffer.truncate(info.buffer_size());
    let pixels = match info.color_type {
        png::ColorType::Rgba => buffer,
        png::ColorType::GrayscaleAlpha => buffer.chunks(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        other => return Err(format!("unexpected tray icon colour type {other:?}")),
    };
    Ok(Rgba { width: info.width, height: info.height, pixels })
}

/// The problem variant: a warning triangle in the lower right corner, cut
/// out of the icon with a clear margin so it reads as its own shape in the
/// (template, single-colour) menu bar.
pub fn with_problem_badge(image: &Rgba) -> Rgba {
    let (w, h) = (image.width as f32, image.height as f32);
    let size = w.min(h) * 0.55;
    let (left, bottom) = (w - size, h);
    let top = h - size;
    let inside = |x: f32, y: f32, grow: f32| {
        // An upward triangle: apex at the top centre, base at the bottom.
        let cx = left + size / 2.0;
        let half_at_y = (y - (top - grow)) / (size + 2.0 * grow) * (size / 2.0 + grow);
        y >= top - grow && y <= bottom + grow && (x - cx).abs() <= half_at_y
    };
    let margin = (w / 18.0).max(1.0);
    let mut out = image.clone();
    for y in 0..image.height {
        for x in 0..image.width {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let i = ((y * image.width + x) * 4) as usize;
            if inside(fx, fy, 0.0) {
                // The triangle, with a transparent "!" stroke.
                let cx = left + size / 2.0;
                let bang = (fx - cx).abs() < size * 0.07 && fy > top + size * 0.35 && fy < bottom - size * 0.12 && (fy < bottom - size * 0.3 || fy > bottom - size * 0.22);
                out.pixels[i..i + 4].copy_from_slice(if bang { &[0, 0, 0, 0] } else { &[0, 0, 0, 255] });
            } else if inside(fx, fy, margin) {
                out.pixels[i..i + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    out
}

/// The icons per kind, decoded once.
pub struct TrayIcons {
    idle: Rgba,
    active: Rgba,
    problem: Rgba,
}

impl TrayIcons {
    pub fn load() -> Result<Self, String> {
        let idle = decode_png(IDLE_PNG)?;
        let active = decode_png(ACTIVE_PNG)?;
        let problem = with_problem_badge(&active);
        Ok(Self { idle, active, problem })
    }

    pub fn image(&self, kind: TrayIconKind) -> &Rgba {
        match kind {
            TrayIconKind::Idle => &self.idle,
            TrayIconKind::Active => &self.active,
            TrayIconKind::Problem => &self.problem,
        }
    }

    fn icon(&self, kind: TrayIconKind) -> Option<Icon> {
        let image = self.image(kind);
        Icon::from_rgba(image.pixels.clone(), image.width, image.height).ok()
    }
}

/// The live menu-bar item (main thread only).
pub struct Tray {
    icon: TrayIcon,
    icons: TrayIcons,
    status: MenuItem,
    stop: MenuItem,
    /// The Bluetooth idle line, where the listener exists (as the Tauri
    /// tray: a disabled item above Quit).
    bt_idle: Option<MenuItem>,
    shown: Option<TrayVm>,
}

impl Global for Tray {}

impl Tray {
    fn update(&mut self, vm: TrayVm) {
        if self.shown.as_ref() == Some(&vm) {
            return;
        }
        if self.shown.as_ref().map(|s| s.icon) != Some(vm.icon) {
            let _ = self.icon.set_icon_templated(self.icons.icon(vm.icon));
        }
        let _ = self.icon.set_tooltip(Some(&vm.tooltip));
        self.status.set_text(&vm.status_line);
        self.stop.set_enabled(vm.stop_enabled);
        if let (Some(item), Some(line)) = (&self.bt_idle, &vm.bt_idle_line) {
            item.set_text(line);
        }
        self.shown = Some(vm);
    }
}

/// Puts the icon in the menu bar; `on_command` gets the menu's commands
/// on the main thread.
pub fn install(model: &Entity<AppModel>, cx: &mut App, on_command: fn(Command, &mut App)) -> Result<(), String> {
    let icons = TrayIcons::load()?;
    let vm = model.read(cx).tray();
    let menu = Menu::new();
    let status = MenuItem::with_id("status", &vm.status_line, false, None);
    let mut stop = None;
    // Decided once: the model asked the backend at start.
    let bt_idle = vm.bt_idle_line.as_ref().map(|line| MenuItem::with_id("bt-idle-status", line, false, None));
    menu.append(&status).map_err(|e| e.to_string())?;
    menu.append(&PredefinedMenuItem::separator()).map_err(|e| e.to_string())?;
    for item in &MENU {
        if item.command == Command::Quit {
            menu.append(&PredefinedMenuItem::separator()).map_err(|e| e.to_string())?;
            if let Some(line) = &bt_idle {
                menu.append(line).map_err(|e| e.to_string())?;
                menu.append(&PredefinedMenuItem::separator()).map_err(|e| e.to_string())?;
            }
        }
        let accelerator = item.accelerator.and_then(|a| a.parse().ok());
        let entry = MenuItem::with_id(item.id, item.label, true, accelerator);
        menu.append(&entry).map_err(|e| e.to_string())?;
        if item.command == Command::StopAll {
            stop = Some(entry);
        }
    }
    let icon = TrayIconBuilder::new()
        .with_id("audio-suite")
        .with_menu(Box::new(menu))
        // A left click opens the panel; the menu stays on a right click.
        .with_menu_on_left_click(false)
        .with_icon_templated(icons.icon(vm.icon).ok_or("bad tray icon")?)
        .with_tooltip(&vm.tooltip)
        .build()
        .map_err(|e| e.to_string())?;

    let (sender, receiver) = async_channel::unbounded::<Command>();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
        if let Some(command) = command_for_menu_id(&event.id.0) {
            let _ = sender.try_send(command);
        }
    })));
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok(command) = receiver.recv().await {
            cx.update(|cx| on_command(command, cx));
        }
    })
    .detach();

    // The icon's left click, with its frame: the panel opens under it. The
    // handler runs on the main thread inside AppKit's event dispatch, so it
    // only forwards, like the menu's.
    // The pointer is read here, at the click, to tell which display's menu
    // bar it was.
    type Click = ((f64, f64, f64, f64), Option<gpui::Point<gpui::Pixels>>);
    let (clicks, clicked) = async_channel::unbounded::<Click>();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click { rect, button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
            let icon = (rect.position.x, rect.position.y, f64::from(rect.size.width), f64::from(rect.size.height));
            let _ = clicks.try_send((icon, crate::ui::panel::pointer()));
        }
    }));
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok((icon, pointer)) = clicked.recv().await {
            cx.update(|cx| {
                let placement = crate::ui::panel::place(icon, pointer, &crate::ui::panel::screens());
                crate::ui::panel::toggle(placement, cx);
            });
        }
    })
    .detach();

    let mut tray = Tray { icon, icons, status, stop: stop.ok_or("no stop item")?, bt_idle, shown: None };
    tray.update(vm);
    cx.set_global(tray);
    cx.observe(model, |model, cx| {
        let vm = model.read(cx).tray();
        if cx.has_global::<Tray>() {
            cx.global_mut::<Tray>().update(vm);
        }
    })
    .detach();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_icons_decode_as_rgba() {
        let icons = TrayIcons::load().unwrap();
        for kind in [TrayIconKind::Idle, TrayIconKind::Active, TrayIconKind::Problem] {
            let image = icons.image(kind);
            assert_eq!(image.pixels.len(), (image.width * image.height * 4) as usize);
        }
        assert_ne!(icons.image(TrayIconKind::Idle), icons.image(TrayIconKind::Active));
    }

    #[test]
    fn the_problem_badge_changes_only_the_corner() {
        let icons = TrayIcons::load().unwrap();
        let active = icons.image(TrayIconKind::Active);
        let problem = icons.image(TrayIconKind::Problem);
        assert_ne!(active, problem);
        let w = active.width;
        let alpha = |img: &Rgba, x: u32, y: u32| img.pixels[((y * w + x) * 4 + 3) as usize];
        // The top-left quarter is untouched.
        for y in 0..active.height / 3 {
            for x in 0..w / 3 {
                assert_eq!(alpha(active, x, y), alpha(problem, x, y));
            }
        }
        // The triangle is solid near its base centre.
        let base_x = w - (w as f32 * 0.55 / 2.0) as u32;
        assert_eq!(alpha(problem, base_x - 4, active.height - 2), 255);
    }
}
