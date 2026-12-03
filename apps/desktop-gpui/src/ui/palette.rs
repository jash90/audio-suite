//! The ⌘K palette: a search field over the command registry
//! ([`crate::core::command::palette_entries`]). Shared by every look; it
//! only emits what was chosen, the window shell runs it.

use gpui::{div, prelude::*, px, App, Context, ElementId, Entity, EventEmitter, FocusHandle, Focusable, MouseButton, Role, SharedString, Subscription, Window};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::TestSupportExt as _;

use crate::core::command::{filter_entries, PaletteEntry, GROUP_ORDER};
use crate::core::keymap::{display, shortcut_for};
use crate::ui::theme::{hsla, tokens};
use crate::ui::widgets::kbd;

#[derive(Clone, Debug, PartialEq)]
pub enum PaletteEvent {
    Run(crate::core::command::Command),
    Dismiss,
}

pub struct Palette {
    input: Entity<InputState>,
    entries: Vec<PaletteEntry>,
    /// Indices into `entries` that match, in display order.
    shown: Vec<usize>,
    selected: usize,
    _subscription: Subscription,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Focusable for Palette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

/// Matching entries grouped in [`GROUP_ORDER`], keeping their order inside
/// a group.
pub fn ordered_matches(entries: &[PaletteEntry], query: &str) -> Vec<usize> {
    let matching = filter_entries(entries, query);
    let mut out = Vec::new();
    for group in GROUP_ORDER {
        for entry in &matching {
            if entry.group == group {
                let index = entries.iter().position(|e| std::ptr::eq(e, *entry)).unwrap_or_default();
                out.push(index);
            }
        }
    }
    out
}

impl Palette {
    pub fn new(entries: Vec<PaletteEntry>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Type a command or a setting…"));
        let subscription = cx.subscribe_in(&input, window, Self::on_input);
        input.update(cx, |state, cx| state.focus(window, cx));
        let shown = ordered_matches(&entries, "");
        Self { input, entries, shown, selected: 0, _subscription: subscription }
    }

    pub fn shown(&self) -> Vec<&PaletteEntry> {
        self.shown.iter().map(|&i| &self.entries[i]).collect()
    }

    pub fn selected(&self) -> Option<&PaletteEntry> {
        self.shown.get(self.selected).map(|&i| &self.entries[i])
    }

    fn on_input(&mut self, input: &Entity<InputState>, event: &InputEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                let query = input.read(cx).value();
                self.shown = ordered_matches(&self.entries, &query);
                self.selected = 0;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.run_selected(cx),
            _ => {}
        }
    }

    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.shown.is_empty() {
            return;
        }
        let len = self.shown.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
        cx.notify();
    }

    pub fn run_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.selected() {
            cx.emit(PaletteEvent::Run(entry.command.clone()));
        }
    }

    fn run_index(&mut self, position: usize, cx: &mut Context<Self>) {
        self.selected = position;
        self.run_selected(cx);
    }
}

impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let mut last_group = "";
        let mut rows = Vec::new();
        for (position, &index) in self.shown.iter().enumerate() {
            let entry = &self.entries[index];
            if entry.group != last_group {
                last_group = entry.group;
                rows.push(
                    div()
                        .px(px(12.))
                        .pt(px(8.))
                        .pb(px(2.))
                        .text_size(px(11.))
                        .text_color(hsla(t.muted_text))
                        .child(entry.group)
                        .into_any_element(),
                );
            }
            let selected = position == self.selected;
            let label: SharedString = entry.label.clone().into();
            let this = cx.entity();
            let shortcut = shortcut_for(&entry.command).map(display);
            rows.push(
                div()
                    .id(ElementId::Name(format!("palette-entry-{position}").into()))
                    .role(Role::ListBoxOption)
                    .aria_label(label.clone())
                    .aria_selected(selected)
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .mx(px(6.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .when(selected, |d| d.bg(hsla(t.selection)))
                    .hover(|d| d.bg(hsla(t.hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.run_index(position, cx)))
                    // The default action of assistive technology (VoiceOver's
                    // press) picks the row itself rather than clicking where
                    // the row's centre is, which may be off screen or covered.
                    .on_a11y_action(gpui::accesskit::Action::Click, move |_, _, cx| {
                        this.update(cx, |this, cx| this.run_index(position, cx))
                    })
                    .child(div().w(px(14.)).text_color(hsla(t.accent_text)).child(if entry.checked { "✓" } else { "" }))
                    .child(div().flex_1().child(label))
                    .children(shortcut.map(|keys| kbd(keys, &t)))
                    .into_any_element(),
            );
        }
        let empty = self.shown.is_empty();
        div()
            .id("palette-overlay")
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .pt(px(72.))
            .px(px(8.))
            .bg(hsla(if t.dark { 0x00000066 } else { 0x14161a26 }))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Dismiss)))
            .child(
                div()
                    .id("palette")
                    .role(Role::Dialog)
                    .aria_label("Commands")
                    .test_support()
                    .key_context("AudioSuitePalette")
                    .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                        this.move_selection(-1, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                        this.move_selection(1, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|_, _: &Escape, _, cx| {
                        cx.emit(PaletteEvent::Dismiss);
                        cx.stop_propagation();
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px(560.))
                    // The narrow look's window is narrower than 560.
                    .max_w_full()
                    .max_h(px(440.))
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(hsla(t.line_strong))
                    .bg(hsla(t.surface))
                    .shadow_lg()
                    .overflow_hidden()
                    .child(div().p(px(8.)).border_b_1().border_color(hsla(t.line)).child(Input::new(&self.input).id("palette-input").aria_label("Search commands")))
                    .child(
                        div()
                            .id("palette-list")
                            .role(Role::ListBox)
                            .aria_label("Commands")
                            .flex_1()
                            .overflow_y_scroll()
                            .py(px(4.))
                            .children(rows)
                            .when(empty, |d| d.child(div().p(px(12.)).text_color(hsla(t.muted_text)).child("No command matches."))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(12.))
                            .px(px(12.))
                            .py(px(6.))
                            .border_t_1()
                            .border_color(hsla(t.line))
                            .text_size(px(11.))
                            .text_color(hsla(t.muted_text))
                            .child("↑↓ to move · ↩ to run · esc to close"),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::command::Command;

    fn entry(group: &'static str, label: &str) -> PaletteEntry {
        PaletteEntry { command: Command::Quit, group, label: label.into(), keywords: &[], checked: false }
    }

    #[test]
    fn matches_are_grouped_in_group_order() {
        let entries = vec![entry("App", "Quit"), entry("Stream", "Start sending"), entry("Go to", "Go to Stream")];
        assert_eq!(ordered_matches(&entries, ""), vec![1, 2, 0]);
        assert_eq!(ordered_matches(&entries, "stream"), vec![1, 2]);
        assert!(ordered_matches(&entries, "zzz").is_empty());
    }
}
