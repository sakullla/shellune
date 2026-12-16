//! Settings → Terminal → Shell profiles (R6): the shells a user adds beside the ones
//! found on this computer - a name, a program, its arguments, a working directory and
//! extra environment variables. They are kept in this device's preferences and never
//! synced, and the default shell is remembered by its name.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    Bounds, Context, Div, Entity, KeyDownEvent, Pixels, ScrollHandle, SharedString, Window, div, px,
};

use super::ShelluneView;
use super::proxy_form::StopKey;
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::shells::ProfileDraft;
use crate::app::text_field::{TabStop, TextField};
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// One button of the profile list, in the order the arrow keys walk them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileAction {
    Edit(usize),
    Remove(usize),
    Add,
}

/// The Cancel and Save buttons of the open profile form, in their order on screen.
const FORM_ACTIONS: usize = 2;

/// The profile form while it is open.
pub(crate) struct ShellProfileEditor {
    /// The configured shell being edited, or `None` for a new one.
    index: Option<usize>,
    name: Entity<TextField>,
    program: Entity<TextField>,
    args: Entity<TextField>,
    cwd: Entity<TextField>,
    env: Entity<TextField>,
    /// Why the last save was refused.
    error: Option<String>,
    /// Whether the form still has to be brought into the settings' view: it opens
    /// under the list, which can sit at the bottom of the page, and its fields and
    /// Save button must not open below the fold (R6).
    reveal: Rc<Cell<bool>>,
}

impl ShellProfileEditor {
    fn fields(&self) -> [&Entity<TextField>; 5] {
        [&self.name, &self.program, &self.args, &self.cwd, &self.env]
    }

    fn draft(&self, cx: &gpui::App) -> ProfileDraft {
        ProfileDraft {
            name: self.name.read(cx).text().to_owned(),
            program: self.program.read(cx).text().to_owned(),
            args: self.args.read(cx).text().to_owned(),
            cwd: self.cwd.read(cx).text().to_owned(),
            env: self.env.read(cx).text().to_owned(),
        }
    }
}

impl ShelluneView {
    /// Opens the profile form, empty for a new shell or filled with a configured one.
    pub(super) fn open_shell_profile(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let strings = copy::telnet_for(self.workspace.locale());
        let draft = index
            .and_then(|index| self.workspace.custom_shells().get(index))
            .map(ProfileDraft::of)
            .unwrap_or_default();
        let field = |label: &'static str, text: String, cx: &mut Context<Self>| {
            cx.new(|cx| TextField::with_text(label, text, cx))
        };
        let name = field(strings.shell_name, draft.name, cx);
        let program = field(strings.shell_program, draft.program, cx);
        let args = field(strings.shell_args, draft.args, cx);
        let cwd = field(strings.shell_cwd, draft.cwd, cx);
        let env = field(strings.shell_env, draft.env, cx);
        // Enter in any field saves, as in every other form of the window; the keyboard
        // goes back to the list once the form is closed.
        let view = cx.entity().downgrade();
        for entity in [&name, &program, &args, &cwd, &env] {
            let view = view.clone();
            entity.update(cx, |field, _cx| {
                field.on_submit(move |_text, window, app| {
                    // The field is still being updated here, and saving reads it:
                    // the save runs once this key is over.
                    let view = view.clone();
                    window.defer(app, move |window, app| {
                        let _ = view.update(app, |view, cx| {
                            view.save_shell_profile_from_keys(window, cx);
                        });
                    });
                    false
                });
            });
        }
        // Tab walks the fields and then the form's buttons, and back round (R6).
        let ring = [&name, &program, &args, &cwd, &env].map(|entity| entity.clone());
        let stops_view = cx.entity().downgrade();
        TextField::wire_dynamic_tab_stops(
            &ring,
            move |app| {
                stops_view
                    .upgrade()
                    .map(|view| view.read(app).shell_profile_tab_stops())
                    .unwrap_or_default()
            },
            cx,
        );
        self.shell_profile_actions_cursor = None;
        window.focus(name.read(cx).focus_handle());
        self.shell_profile = Some(ShellProfileEditor {
            index,
            name,
            program,
            args,
            cwd,
            env,
            error: None,
            reveal: Rc::new(Cell::new(true)),
        });
        cx.notify();
    }

    /// Closes the profile form without changing anything.
    pub(super) fn cancel_shell_profile(&mut self, cx: &mut Context<Self>) {
        self.shell_profile = None;
        cx.notify();
    }

    /// Saves the form from the keyboard: a form that closed hands the keyboard back
    /// to the profile list, one that was refused keeps it.
    fn save_shell_profile_from_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_shell_profile(cx);
        if self.shell_profile.is_none() {
            window.focus(&self.shell_profiles_focus);
        }
    }

    /// The Tab ring of the open profile form: its five fields, then its buttons.
    fn shell_profile_tab_stops(&self) -> Vec<TabStop> {
        let Some(editor) = self.shell_profile.as_ref() else {
            return Vec::new();
        };
        let mut stops: Vec<TabStop> = editor
            .fields()
            .into_iter()
            .map(|field| TabStop::Field(field.clone()))
            .collect();
        stops.push(TabStop::Control(self.shell_profile_actions_focus.clone()));
        stops
    }

    /// Whether the keyboard is in the open profile form.
    pub(super) fn shell_profile_form_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.shell_profile_actions_focus.is_focused(window)
            || self.shell_profile.as_ref().is_some_and(|editor| {
                editor
                    .fields()
                    .iter()
                    .any(|field| field.read(cx).focus_handle().is_focused(window))
            })
    }

    /// The buttons of the profile list, in the order the arrows walk them.
    fn shell_profile_actions(&self) -> Vec<ProfileAction> {
        let mut actions = Vec::new();
        for index in 0..self.workspace.custom_shells().len() {
            actions.push(ProfileAction::Edit(index));
            actions.push(ProfileAction::Remove(index));
        }
        if self.shell_profile.is_none() {
            actions.push(ProfileAction::Add);
        }
        actions
    }

    /// The list button the arrows point at, when the list has the keyboard.
    fn pointed_profile_action(&self) -> Option<ProfileAction> {
        let actions = self.shell_profile_actions();
        let at = self.shell_profiles_cursor?;
        actions
            .get(at.min(actions.len().saturating_sub(1)))
            .copied()
    }

    /// Keys of the shell profiles that the settings page reads before its own (R6):
    /// Tab from the default shell choice reaches the profile list, and Escape in the
    /// open profile form closes it. Returns whether the key was used.
    pub(super) fn shell_profiles_page_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return false;
        }
        match event.keystroke.key.as_str() {
            "escape" if self.shell_profile_form_focused(window, cx) => {
                self.cancel_shell_profile(cx);
                window.focus(&self.shell_profiles_focus);
                true
            }
            "tab"
                if !modifiers.shift
                    && self
                        .settings_target_focus("settings.shell")
                        .is_some_and(|handle| handle.is_focused(window)) =>
            {
                self.shell_profiles_cursor = Some(0);
                window.focus(&self.shell_profiles_focus);
                cx.notify();
                true
            }
            _ => false,
        }
    }

    /// A key on the profile list: the arrows point at an Edit, Remove or Add button,
    /// Enter or Space presses it, Tab moves to the open form or back to the default
    /// shell choice (R6).
    fn shell_profiles_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        let actions = self.shell_profile_actions();
        let at = self
            .shell_profiles_cursor
            .unwrap_or(0)
            .min(actions.len().saturating_sub(1));
        match key {
            StopKey::Tab { back } => {
                self.shell_profiles_cursor = None;
                match self.shell_profile.as_ref() {
                    Some(editor) if !back => {
                        let first = editor.name.read(cx).focus_handle().clone();
                        window.focus(&first);
                    }
                    _ => self.focus_settings_control("settings.shell", window, cx),
                }
                cx.notify();
            }
            StopKey::Choose => match actions.get(at).copied() {
                Some(ProfileAction::Edit(index)) => {
                    self.shell_profiles_cursor = None;
                    self.open_shell_profile(Some(index), window, cx);
                }
                Some(ProfileAction::Remove(index)) => {
                    self.remove_shell_profile(index, cx);
                    let left = self.shell_profile_actions().len();
                    self.shell_profiles_cursor = Some(at.min(left.saturating_sub(1)));
                    cx.notify();
                }
                Some(ProfileAction::Add) => {
                    self.shell_profiles_cursor = None;
                    self.open_shell_profile(None, window, cx);
                }
                None => cx.notify(),
            },
            moving => {
                self.shell_profiles_cursor = Some(moving.moved(at, actions.len()));
                cx.notify();
            }
        }
    }

    /// A key on the open form's buttons: the arrows point at Cancel or Save, Enter or
    /// Space presses it, Tab goes on round the form (R6).
    fn shell_profile_actions_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        // Save is the default: the pointer starts on it.
        let at = self
            .shell_profile_actions_cursor
            .unwrap_or(FORM_ACTIONS - 1)
            .min(FORM_ACTIONS - 1);
        match key {
            StopKey::Tab { back } => {
                let stops = self.shell_profile_tab_stops();
                let handle = self.shell_profile_actions_focus.clone();
                if let Some(index) = stops.iter().position(|stop| stop.is_control(&handle)) {
                    TabStop::step(&stops, index, back, window, cx);
                }
                self.shell_profile_actions_cursor = None;
                cx.notify();
            }
            StopKey::Choose => {
                self.shell_profile_actions_cursor = None;
                if at == 0 {
                    self.cancel_shell_profile(cx);
                    window.focus(&self.shell_profiles_focus);
                } else {
                    self.save_shell_profile_from_keys(window, cx);
                }
            }
            moving => {
                self.shell_profile_actions_cursor = Some(moving.moved(at, FORM_ACTIONS));
                cx.notify();
            }
        }
    }

    /// Whether the profile form is open, for the tests.
    #[cfg(test)]
    pub(crate) fn shell_profile_form_open_for_test(&self) -> bool {
        self.shell_profile.is_some()
    }

    /// Which stop of the shell profiles holds the keyboard - the list `list`, the
    /// form's buttons `actions` or one of its fields `field` - for the tests.
    #[cfg(test)]
    pub(crate) fn focused_shell_profile_stop_for_test(
        &self,
        window: &Window,
        cx: &gpui::App,
    ) -> Option<&'static str> {
        if self.shell_profiles_focus.is_focused(window) {
            Some("list")
        } else if self.shell_profile_actions_focus.is_focused(window) {
            Some("actions")
        } else if self.shell_profile_form_focused(window, cx) {
            Some("field")
        } else {
            None
        }
    }

    /// Saves the profile form, or keeps it open with the reason it was refused.
    pub(super) fn save_shell_profile(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.shell_profile.as_ref() else {
            return;
        };
        let locale = self.workspace.locale();
        let draft = editor.draft(cx);
        let index = editor.index;
        let replaced = index
            .and_then(|index| self.workspace.custom_shells().get(index))
            .map(|shell| shell.name().to_owned());
        let others: Vec<String> = self
            .workspace
            .shells()
            .iter()
            .map(|shell| shell.name().to_owned())
            .filter(|name| Some(name) != replaced.as_ref())
            .collect();
        let others: Vec<&str> = others.iter().map(String::as_str).collect();
        let shell = match draft.build(&others, locale) {
            Ok(shell) => shell,
            Err(reason) => {
                if let Some(editor) = self.shell_profile.as_mut() {
                    editor.error = Some(reason);
                }
                cx.notify();
                return;
            }
        };
        let mut custom = self.workspace.custom_shells().to_vec();
        let name = shell.name().to_owned();
        match index.filter(|index| *index < custom.len()) {
            Some(index) => custom[index] = shell,
            None => custom.push(shell),
        }
        let renamed_default = replaced.is_some()
            && self.workspace.default_shell_name() == replaced.as_deref()
            && replaced.as_deref() != Some(name.as_str());
        self.workspace.set_custom_shells(custom);
        if renamed_default {
            self.workspace.restore_default_shell(Some(name));
        }
        self.shell_profile = None;
        self.persist_preferences();
        cx.notify();
    }

    /// Removes one configured shell. A default that named it falls back to the
    /// platform's own.
    pub(super) fn remove_shell_profile(&mut self, index: usize, cx: &mut Context<Self>) {
        let mut custom = self.workspace.custom_shells().to_vec();
        if index >= custom.len() {
            return;
        }
        let removed = custom.remove(index);
        let was_default = self.workspace.default_shell_name() == Some(removed.name());
        self.workspace.set_custom_shells(custom);
        if was_default {
            self.workspace.restore_default_shell(None);
        }
        if self
            .shell_profile
            .as_ref()
            .is_some_and(|editor| editor.index == Some(index))
        {
            self.shell_profile = None;
        }
        self.persist_preferences();
        cx.notify();
    }

    /// The list of configured shells and the form that adds or edits one.
    pub(super) fn shell_profiles_block(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::telnet_for(self.workspace.locale());
        let mut column = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "settings.shell_profiles".to_owned())
            .child(
                div()
                    .text_size(metrics.body_size())
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(strings.shells_title),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.shells_hint),
            );
        // The list's buttons are one keyboard stop: the arrows point at Edit, Remove
        // or Add, and Enter or Space presses the one pointed at (R6).
        let pointed = self.pointed_profile_action();
        let ring = |button: Div, action: ProfileAction| {
            button.when(pointed == Some(action), |button| {
                button.border_color(theme::swatch(palette::ACCENT))
            })
        };
        let mut list = div()
            .id("settings.shell_profiles.list")
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .debug_selector(|| "settings.shell_profiles.list".to_owned())
            .track_focus(&self.shell_profiles_focus)
            .focus(super::files_focus_ring)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.shell_profiles_key(event, window, cx);
            }));
        let custom = self.workspace.custom_shells();
        if custom.is_empty() {
            list = list.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "settings.shell_profiles.empty".to_owned())
                    .child(strings.shells_empty),
            );
        }
        for (index, shell) in custom.iter().enumerate() {
            let command = std::iter::once(shell.program().to_owned())
                .chain(std::iter::once(crate::app::shells::join_args(shell.args())))
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            list = list.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(move || format!("settings.shell_profile.{index}"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(metrics.label_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(SharedString::from(shell.name().to_owned())),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family(crate::app::terminal::monospace_family())
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(SharedString::from(command)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .child(
                                ring(
                                    components::compact_button(
                                        strings.shells_edit,
                                        Variant::Secondary,
                                        metrics,
                                    ),
                                    ProfileAction::Edit(index),
                                )
                                .id(SharedString::from(format!(
                                    "settings.shell_profile.edit.{index}"
                                )))
                                .debug_selector(move || {
                                    format!("settings.shell_profile.edit.{index}")
                                })
                                .on_click(cx.listener(
                                    move |view, _event, window, cx| {
                                        view.open_shell_profile(Some(index), window, cx);
                                    },
                                )),
                            )
                            .child(
                                ring(
                                    components::compact_button(
                                        strings.shells_remove,
                                        Variant::Ghost,
                                        metrics,
                                    ),
                                    ProfileAction::Remove(index),
                                )
                                .id(SharedString::from(format!(
                                    "settings.shell_profile.remove.{index}"
                                )))
                                .debug_selector(move || {
                                    format!("settings.shell_profile.remove.{index}")
                                })
                                .on_click(cx.listener(
                                    move |view, _event, _window, cx| {
                                        view.remove_shell_profile(index, cx);
                                    },
                                )),
                            ),
                    ),
            );
        }
        if let Some(editor) = self.shell_profile.as_ref() {
            let field =
                |selector: &'static str, label: &'static str, entity: &Entity<TextField>| {
                    components::form_cell(1.0, components::FORM_FIELD_MIN_WIDTH, metrics)
                        .child(components::form_label(label, metrics))
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .min_w_0()
                                .debug_selector(move || selector.to_owned())
                                .child(entity.clone()),
                        )
                };
            // The form opens where the list ends, which can be the bottom of the page:
            // once it is laid out, the page scrolls just far enough to show it whole.
            let reveal = editor.reveal.clone();
            let scroll = self.settings_scroll.clone();
            let margin = metrics.scale(spacing::TIGHT);
            let mut form = div()
                .relative()
                .flex()
                .flex_col()
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(|| "settings.shell_profile.form".to_owned())
                .child(
                    gpui::canvas(
                        move |bounds, window, _cx| {
                            if !reveal.get() || scroll.bounds().size.height <= px(0.0) {
                                return;
                            }
                            reveal.set(false);
                            if let Some(offset) = revealed_form_offset(&scroll, bounds, margin) {
                                scroll.set_offset(gpui::point(scroll.offset().x, offset));
                                window.refresh();
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(
                    components::form_row(metrics)
                        .child(field(
                            "settings.shell_profile.field.name",
                            strings.shell_name,
                            &editor.name,
                        ))
                        .child(field(
                            "settings.shell_profile.field.program",
                            strings.shell_program,
                            &editor.program,
                        )),
                )
                .child(field(
                    "settings.shell_profile.field.args",
                    strings.shell_args,
                    &editor.args,
                ))
                .child(field(
                    "settings.shell_profile.field.cwd",
                    strings.shell_cwd,
                    &editor.cwd,
                ))
                .child(field(
                    "settings.shell_profile.field.env",
                    strings.shell_env,
                    &editor.env,
                ));
            if let Some(error) = editor.error.clone() {
                form = form.child(
                    div()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Danger.text())
                        .debug_selector(|| "settings.shell_profile.error".to_owned())
                        .child(SharedString::from(error)),
                );
            }
            // Cancel and Save are one keyboard stop after the fields: the arrows
            // point at one, Enter or Space presses it, and Save is pointed at first.
            let pointed_button = self
                .shell_profile_actions_cursor
                .unwrap_or(FORM_ACTIONS - 1)
                .min(FORM_ACTIONS - 1);
            let keyed = self.shell_profile_actions_cursor.is_some();
            form = form.child(
                div()
                    .id("settings.shell_profile.actions")
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::MEDIUM))
                    .debug_selector(|| "settings.shell_profile.actions".to_owned())
                    .track_focus(&self.shell_profile_actions_focus)
                    .focus(super::files_focus_ring)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        this.shell_profile_actions_key(event, window, cx);
                    }))
                    .child(
                        self.text_button(
                            SharedString::from("settings.shell_profile.cancel"),
                            strings.shell_cancel,
                            Variant::Ghost,
                            cx,
                            |view, cx| view.cancel_shell_profile(cx),
                        )
                        .h(metrics.control_height())
                        .when(keyed && pointed_button == 0, |button| {
                            button.border_color(theme::swatch(palette::ACCENT))
                        }),
                    )
                    .child(
                        self.text_button(
                            SharedString::from("settings.shell_profile.save"),
                            strings.shell_save,
                            Variant::Primary,
                            cx,
                            |view, cx| view.save_shell_profile(cx),
                        )
                        .h(metrics.control_height())
                        .when(keyed && pointed_button == 1, |button| {
                            button.border_color(theme::swatch(palette::ACCENT))
                        }),
                    ),
            );
            column = column.child(list).child(form);
        } else {
            list = list.child(
                div().flex().child(
                    ring(
                        components::compact_button(strings.shells_add, Variant::Secondary, metrics),
                        ProfileAction::Add,
                    )
                    .id("settings.shell_profile.add")
                    .debug_selector(|| "settings.shell_profile.add".to_owned())
                    .on_click(cx.listener(|view, _event, window, cx| {
                        view.shell_profiles_cursor = None;
                        view.open_shell_profile(None, window, cx);
                    })),
                ),
            );
            column = column.child(list);
        }
        column
    }
}

/// The settings scroll offset that shows the whole profile form, moving the page as
/// little as it can, or `None` when the form is already in view (R6).
///
/// The form's bottom - its Save button - is brought up to the bottom of the visible
/// area with a margin, but never so far that the form's first field leaves the top: a
/// form taller than the area shows its fields first.
fn revealed_form_offset(
    scroll: &ScrollHandle,
    form: Bounds<Pixels>,
    margin: Pixels,
) -> Option<Pixels> {
    let area = scroll.bounds();
    let overflow = form.bottom() + margin - area.bottom();
    let room_above = form.top() - area.top();
    let shift = overflow.min(room_above);
    if shift <= px(0.0) {
        return None;
    }
    let offset = scroll.offset().y - shift;
    Some(offset.max(-scroll.max_offset().height))
}
