//! Settings → Terminal → Shell profiles (R6): the shells a user adds beside the ones
//! found on this computer - a name, a program, its arguments, a working directory and
//! extra environment variables. They are kept in this device's preferences and never
//! synced, and the default shell is remembered by its name.

use gpui::prelude::*;
use gpui::{Context, Div, Entity, SharedString, Window, div};

use super::ShelluneView;
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::shells::ProfileDraft;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Tone, palette, spacing};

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
}

impl ShellProfileEditor {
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
        // Enter in any field saves, as in every other form of the window.
        let view = cx.entity().downgrade();
        for entity in [&name, &program, &args, &cwd, &env] {
            let view = view.clone();
            entity.update(cx, |field, _cx| {
                field.on_submit(move |_text, _window, cx| {
                    view.update(cx, |view, cx| view.save_shell_profile(cx))
                        .is_ok()
                });
            });
        }
        window.focus(name.read(cx).focus_handle());
        self.shell_profile = Some(ShellProfileEditor {
            index,
            name,
            program,
            args,
            cwd,
            env,
            error: None,
        });
        cx.notify();
    }

    /// Closes the profile form without changing anything.
    pub(super) fn cancel_shell_profile(&mut self, cx: &mut Context<Self>) {
        self.shell_profile = None;
        cx.notify();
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
        let custom = self.workspace.custom_shells();
        if custom.is_empty() {
            column = column.child(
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
            column = column.child(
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
                                components::compact_button(
                                    strings.shells_edit,
                                    Variant::Secondary,
                                    metrics,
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
                                components::compact_button(
                                    strings.shells_remove,
                                    Variant::Ghost,
                                    metrics,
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
            let mut form = div()
                .flex()
                .flex_col()
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(|| "settings.shell_profile.form".to_owned())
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
            form = form.child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        self.text_button(
                            SharedString::from("settings.shell_profile.cancel"),
                            strings.shell_cancel,
                            Variant::Ghost,
                            cx,
                            |view, cx| view.cancel_shell_profile(cx),
                        )
                        .h(metrics.control_height()),
                    )
                    .child(
                        self.text_button(
                            SharedString::from("settings.shell_profile.save"),
                            strings.shell_save,
                            Variant::Primary,
                            cx,
                            |view, cx| view.save_shell_profile(cx),
                        )
                        .h(metrics.control_height()),
                    ),
            );
            column = column.child(form);
        } else {
            column = column.child(
                div().flex().child(
                    components::compact_button(strings.shells_add, Variant::Secondary, metrics)
                        .id("settings.shell_profile.add")
                        .debug_selector(|| "settings.shell_profile.add".to_owned())
                        .on_click(cx.listener(|view, _event, window, cx| {
                            view.open_shell_profile(None, window, cx);
                        })),
                ),
            );
        }
        column
    }
}
