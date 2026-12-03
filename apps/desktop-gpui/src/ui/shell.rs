//! The window shell: the root of the window. It hosts the current look,
//! puts the palette over it, binds the keys to the app model, follows the
//! system appearance, asks before driver actions, asks for a typed
//! address, opens System Settings for a permission, shows failures, and
//! swaps the look when the model says so. Looks never do any of this.

use gpui::{div, prelude::*, AnyView, Context, Entity, FocusHandle, Focusable, Subscription, Window};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt as _;

use crate::core::command::Command;
use crate::core::devices_area::HandoffAction;
use crate::core::look_id::LookId;
use crate::core::window_place::{place, Placement, Rect};
use crate::looks::{look, LookView};
use crate::ui::keys::RunKey;
use crate::ui::model::{AppModel, ModelEvent};
use crate::ui::palette::{Palette, PaletteEvent};
use crate::ui::theme::{self, hsla};

pub struct Shell {
    model: Entity<AppModel>,
    look_id: LookId,
    content: AnyView,
    content_focus: FocusHandle,
    /// Set by a look switch: the window is still where the previous look
    /// put it, so only its size is noted for this look until it reopens.
    size_only: bool,
    palette: Option<(Entity<Palette>, Subscription)>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Shell {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let look_id = model.read(cx).look();
        let LookView { view, focus: content_focus } = look(look_id).build(model.clone(), window, cx);
        let subscriptions = vec![
            cx.subscribe_in(&model, window, Self::on_model_event),
            cx.observe_window_appearance(window, |this, window, cx| this.apply_theme(window, cx)),
            // Remembered per look; written when the window closes.
            cx.observe_window_bounds(window, |this, window, cx| this.note_place(window, cx)),
        ];
        let mut shell = Self {
            model,
            look_id,
            content: view,
            content_focus,
            size_only: false,
            palette: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        shell.apply_theme(window, cx);
        window.focus(&shell.content_focus, cx);
        shell
    }

    pub fn look_id(&self) -> LookId {
        self.look_id
    }

    pub fn palette(&self) -> Option<&Entity<Palette>> {
        self.palette.as_ref().map(|(p, _)| p)
    }

    fn apply_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dark = theme::is_dark(window.appearance());
        theme::apply(look(self.look_id).tokens(dark), cx);
        cx.notify();
    }

    fn on_model_event(&mut self, model: &Entity<AppModel>, event: &ModelEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ModelEvent::Intent(Command::OpenPalette) => self.open_palette(window, cx),
            ModelEvent::Intent(Command::HideWindow) => window.remove_window(),
            ModelEvent::Intent(Command::SwitchLook(id)) => self.switch_look(*id, window, cx),
            ModelEvent::Intent(Command::EnterManualAddress) => {
                crate::ui::forms::network::open_address_prompt(model.clone(), window, cx)
            }
            ModelEvent::Intent(Command::OpenSystemSettings(url)) if crate::core::permission::is_settings_url(url) => {
                cx.open_url(url)
            }
            ModelEvent::Confirm(command) => confirm(model.clone(), command.clone(), window, cx),
            ModelEvent::Ask(command) => crate::ui::prompt::ask(model.clone(), command.clone(), window, cx),
            ModelEvent::Failed { command, error } => {
                window.push_notification(Notification::error(error.clone()).title(format!("{} did not work", command.title())), cx);
            }
            _ => {}
        }
    }

    /// Notes where the window is for the current look (in memory; the
    /// settings file is written on close, quit and a look switch). After a
    /// look switch only the size is the look's own ([`Rect::resized_at`]).
    fn note_place(&self, window: &Window, cx: &mut Context<Self>) {
        let b = window.bounds();
        let rect = Rect::new(f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height));
        let look = self.look_id;
        let size_only = self.size_only;
        self.model.update(cx, |m, _| {
            let rect = if size_only { rect.resized_at(m.window_place(look)) } else { rect };
            m.note_window_place(look, rect)
        });
    }

    fn switch_look(&mut self, id: LookId, window: &mut Window, cx: &mut Context<Self>) {
        if id != self.look_id {
            // The window may not have moved since it opened: keep where the
            // outgoing look is before the new one takes over.
            self.note_place(window, cx);
            let LookView { view, focus } = look(id).build(self.model.clone(), window, cx);
            self.look_id = id;
            // From here on the window's origin is not this look's place.
            self.size_only = true;
            self.content = view;
            self.content_focus = focus;
            // The old look's handle is gone with it: keys must reach the new one.
            window.focus(&self.content_focus, cx);
            self.apply_theme(window, cx);
            // The new look's size (GPUI can resize an open window, not move it;
            // the place comes back when the window next opens).
            let saved = self.model.update(cx, |m, _| {
                m.save_window_places();
                m.window_place(id)
            });
            let displays = crate::ui::app::display_rects(cx);
            let (width, height) = match place(saved, look(id).window_size(), &displays) {
                Placement::At(r) => (r.width, r.height),
                Placement::Centered { width, height } => (width, height),
            };
            window.resize(gpui::size(gpui::px(width), gpui::px(height)));
        }
        self.close_palette(window, cx);
    }

    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        let entries = self.model.read(cx).palette_entries();
        let palette = cx.new(|cx| Palette::new(entries, window, cx));
        let subscription = cx.subscribe_in(&palette, window, |this, _, event: &PaletteEvent, window, cx| {
            let event = event.clone();
            this.close_palette(window, cx);
            if let PaletteEvent::Run(command) = event {
                this.model.update(cx, |m, cx| m.run(command, cx));
            }
        });
        self.palette = Some((palette, subscription));
        cx.notify();
    }

    /// The key bindings sit on this shell's element, and GPUI looks for a
    /// key's bindings from the focused element up. Focus that is outside
    /// the shell (nothing focused, or the focused element gone after a
    /// re-render) would leave ⌘K and every other shortcut dead, in every
    /// look, so it is put back: on the palette while it is open, else on
    /// the look. A sheet owns focus while it is open and is left alone.
    fn keep_keys_working(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus.contains_focused(window, cx) || window.has_active_dialog(cx) {
            return;
        }
        let target = match &self.palette {
            Some((palette, _)) => palette.read(cx).focus_handle(cx),
            None => self.content_focus.clone(),
        };
        cx.defer_in(window, move |_, window, cx| window.focus(&target, cx));
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_some() {
            window.focus(&self.content_focus, cx);
            cx.notify();
        }
    }
}

/// The confirmation sheet: says what happens before the administrator
/// prompt, or before a Mac is unpaired.
fn confirm(model: Entity<AppModel>, command: Command, window: &mut Window, cx: &mut gpui::App) {
    const DRIVER: &str =
        "macOS asks for an administrator password. Sound on this Mac stops for a few seconds while Core Audio restarts.";
    let (title, description, ok): (String, &str, &str) = match &command {
        Command::RemoveDriver => ("Remove the audio driver?".into(), DRIVER, "Remove"),
        Command::Handoff(HandoffAction::Forget { name, .. }) => (
            format!("Forget {name}?"),
            "Devices no longer move between this Mac and that one until you pair them again.",
            "Forget",
        ),
        _ => ("Install the audio driver?".into(), DRIVER, "Install"),
    };
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let model = model.clone();
        let command = command.clone();
        dialog
            .title(title.clone())
            .description(description)
            .ok_text(ok)
            .cancel_text("Cancel")
            .show_cancel(true)
            .on_ok(move |_, _, cx| {
                model.update(cx, |m, cx| m.run_confirmed(command.clone(), cx));
                true
            })
    });
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.keep_keys_working(window, cx);
        let t = theme::tokens(cx);
        div()
            .id("shell")
            .key_context("AudioSuite")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, action: &RunKey, _, cx| {
                let command = action.0.clone();
                this.model.update(cx, |m, cx| m.run(command, cx));
            }))
            .relative()
            .size_full()
            .bg(hsla(t.window))
            .text_color(hsla(t.text))
            .text_size(gpui::px(13.))
            .child(self.content.clone())
            .children(self.palette.as_ref().map(|(p, _)| p.clone()))
    }
}
