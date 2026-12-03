//! The window shell: the root of the window. It hosts the current look,
//! puts the palette over it, binds the keys to the app model, follows the
//! system appearance, asks before driver actions, asks for a typed
//! address, opens System Settings for a permission, shows failures, and
//! swaps the look when the model says so. Looks never do any of this.

use gpui::{div, prelude::*, AnyView, Context, Entity, FocusHandle, Focusable, Subscription, Window};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt as _;

use crate::core::command::Command;
use crate::core::look_id::LookId;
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
        ];
        let mut shell = Self {
            model,
            look_id,
            content: view,
            content_focus,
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
            ModelEvent::Failed { command, error } => {
                window.push_notification(Notification::error(error.clone()).title(format!("{} did not work", command.title())), cx);
            }
            _ => {}
        }
    }

    fn switch_look(&mut self, id: LookId, window: &mut Window, cx: &mut Context<Self>) {
        if id != self.look_id {
            let LookView { view, focus } = look(id).build(self.model.clone(), window, cx);
            self.look_id = id;
            self.content = view;
            self.content_focus = focus;
            self.apply_theme(window, cx);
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

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_some() {
            window.focus(&self.content_focus, cx);
            cx.notify();
        }
    }
}

/// The driver sheet: says what happens before the administrator prompt.
fn confirm(model: Entity<AppModel>, command: Command, window: &mut Window, cx: &mut gpui::App) {
    let (title, ok) = match command {
        Command::RemoveDriver => ("Remove the audio driver?", "Remove"),
        _ => ("Install the audio driver?", "Install"),
    };
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let model = model.clone();
        let command = command.clone();
        dialog
            .title(title)
            .description(
                "macOS asks for an administrator password. Sound on this Mac stops for a few seconds while Core Audio restarts.",
            )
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
