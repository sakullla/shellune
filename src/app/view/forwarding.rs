//! The forwarding page: saved rules, their real runtime, and the form (R11).

mod editor;
mod review;
mod rules;
pub(super) use review::{DeleteRequest, StartReview, StopRequest};
pub(super) use rules::Rules;

use gpui::prelude::*;
use gpui::{
    App, ClipboardItem, Context, Entity, FontWeight, KeyDownEvent, ScrollStrategy, SharedString,
    UniformListScrollHandle, Window, div, px,
};
use shellune_core::{
    BindExposure, ForwardId, ForwardKind, ForwardRule, HostConfig, HostId, SessionId,
};
use shellune_ssh::{ForwardCommand, ForwardFailure};
use shellune_storage::ForwardStore;

use super::ShelluneView;
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy::{self, Strings};
use crate::app::forwarding::{
    ForwardConfirm, ForwardEditor, ForwardPhase, ForwardScope, ForwardStart, ForwardStatusFilter,
};
use crate::app::hosts::ssh_address;
use crate::app::icons::{self, Icon};
use crate::app::text_field::TextField;
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// The width of a port field beside its address, before text scale: five digits and
/// the field's own padding.
const FORWARD_PORT_WIDTH: f32 = 120.0;

/// The narrowest a tunnel row's words get before its commands wrap under them, before
/// text scale.
const FORWARD_ROW_WORDS_MIN: f32 = 200.0;

/// How many hosts the through-host picker lists before its list scrolls.
const FORWARD_HOST_ROWS: usize = 6;

/// The widest a host's name gets in the through-host control and its picker, before
/// text scale; its address takes the rest.
const FORWARD_HOST_NAME_MAX: f32 = 200.0;

/// The least width of the forwards search field before toolbar controls wrap.
const FORWARD_SEARCH_MIN_WIDTH: f32 = 180.0;

/// The through-host picker of the tunnel form, while it is open (ADR-7).
///
/// A search field over the saved hosts with one candidate marked for the keyboard: a
/// book of any size is one short list to narrow instead of a row of segments that runs
/// out of the form.
pub(super) struct ForwardHostPicker {
    search: Entity<TextField>,
    /// The search the candidates were last narrowed by: a new phrase moves the mark
    /// back to the first candidate.
    phrase: String,
    /// The candidate Enter picks, as an index into the narrowed list.
    highlight: usize,
    scroll: UniformListScrollHandle,
}

impl ShelluneView {
    pub(super) fn reload_forwards(&mut self) {
        let store = ForwardStore::at(self.store.root());
        let read = store.load().map_err(|error| error.to_string());
        self.adopt_forwards(read);
    }

    /// Takes the saved tunnels as they were read: now, or behind the splash (R7).
    pub(super) fn adopt_forwards(&mut self, read: Result<shellune_core::ForwardBook, String>) {
        match read {
            Ok(book) => {
                self.forwards.replace_book(book);
                self.forwards.clear_load_error();
                self.sync_forward_section();
            }
            Err(error) => self.forwards.note_load_error(error),
        }
    }

    pub(super) fn sync_forward_section(&mut self) {
        let rules = self.forwards.book().rules().to_vec();
        self.workspace.replace_forwards(rules);
    }

    /// Discard questions about the old surface, keeping any in-progress form.
    pub(super) fn dismiss_forward_actions(&mut self) {
        self.forward_host_picker = None;
        self.forward_confirm = None;
        self.forward_stop_all_confirm = None;
        self.pending_exposure = None;
        self.forwards.cancel_exposure();
        self.forward_rules.leave_list();
    }

    pub(super) fn open_global_forwards(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.show_forwards_scope(ForwardScope::All, cx);
    }

    /// Opens the rules of one host or session in the port-forwarding dialog.
    /// Nothing listens.
    pub(super) fn show_forwards_scope(&mut self, scope: ForwardScope, cx: &mut Context<Self>) {
        self.forwards.set_scope(scope);
        self.sync_forward_section();
        self.open_tool(super::shell::Tool::Forwards, cx);
    }

    /// Shows the dialog after a pure-forward connection is up. Nothing new is bound here.
    ///
    /// The scope the user was looking at stays: a tunnel started from one host's list
    /// keeps that list on screen instead of jumping to every host. Only an explicit
    /// scope or filter action — the global entry, a host chip, the clear-filters
    /// button — changes which hosts are listed.
    pub(super) fn present_forwards(&mut self, cx: &mut Context<Self>) {
        self.show_forwards_scope(self.forwards.scope(), cx);
    }

    pub(super) fn open_forward_editor(&mut self, cx: &mut Context<Self>) {
        // A tunnel opened from one host's tools goes through that host.
        let host = match self.forwards.scope() {
            ForwardScope::Host(id) if self.book.host(id).is_some() => Some(id),
            _ => self.book.hosts().first().map(HostConfig::id),
        };
        self.forwards.begin_new(host);
        self.forward_host_picker = None;
        self.fill_forward_fields("", "127.0.0.1", "", "", "", cx);
        cx.notify();
    }

    /// Opens the Forwards bottom drawer with a new Local forward prefilled for an SSH
    /// session's remote listening port or container port mapping (R10).
    ///
    /// Never saves or starts the rule automatically: defaults listen address to safe
    /// loopback (`127.0.0.1`), preserves `ForwardStart::Exposure` warnings if changed to
    /// a non-loopback address, and requires explicit user confirmation.
    pub(super) fn open_forward_prefilled(
        &mut self,
        session_id: SessionId,
        remote_host: &str,
        remote_port: u16,
        label_hint: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let host = match self.workspace.session(session_id).map(|s| s.kind()) {
            Some(shellune_core::SessionKind::Remote { host })
                if self.book.host(*host).is_some() =>
            {
                self.forwards.set_scope(ForwardScope::Host(*host));
                Some(*host)
            }
            Some(shellune_core::SessionKind::Remote { .. }) => {
                self.book.hosts().first().map(HostConfig::id)
            }
            _ => return,
        };

        let target_host = match remote_host.trim() {
            "" | "*" | "0.0.0.0" | "::" | "[::]" => "127.0.0.1",
            other => other,
        };
        let local_port = self.suggest_local_forward_port(remote_port);
        let label = match label_hint.map(str::trim).filter(|s| !s.is_empty()) {
            Some(hint) => format!("{hint} :{remote_port}"),
            None => format!("{target_host}:{remote_port}"),
        };

        self.monitor_exit_fullscreen_to_terminal(cx);
        self.forwards.begin_new(host);
        self.forward_host_picker = None;
        self.fill_forward_fields(
            &label,
            "127.0.0.1",
            &local_port.to_string(),
            target_host,
            &remote_port.to_string(),
            cx,
        );
        self.open_bottom_drawer_tab(crate::app::workbench::BottomDrawerTab::Forwards, cx);
    }

    /// Picks a non-privileged local loopback port for a prefilled forward, avoiding ports
    /// already configured in saved local forwarding rules.
    fn suggest_local_forward_port(&self, remote_port: u16) -> u16 {
        let used: std::collections::HashSet<u16> = self
            .forwards
            .book()
            .rules()
            .iter()
            .filter(|rule| rule.kind() == ForwardKind::Local)
            .map(|rule| rule.listen().port().get())
            .collect();
        let initial = if remote_port >= 1024 {
            remote_port
        } else {
            remote_port.saturating_add(8000)
        };
        if !used.contains(&initial) {
            return initial;
        }
        for offset in 1u16..=1000 {
            let candidate = initial.saturating_add(offset);
            if candidate >= 1024 && !used.contains(&candidate) {
                return candidate;
            }
        }
        initial
    }

    /// The editor and host filter share a single picker.
    pub(super) fn forward_host_picker_shown(&self) -> bool {
        self.forward_host_picker.is_some()
            && (self.tool == Some(super::shell::Tool::Forwards)
                || self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::Forwards))
    }

    /// Opens the through-host picker with an empty search that has the keyboard and the
    /// chosen host marked, or closes it when it is already open.
    pub(super) fn toggle_forward_host_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.forward_host_picker.is_some() {
            self.close_forward_host_picker(window, cx);
            return;
        }
        let placeholder = copy::ux_for(self.workspace.locale()).fwd_host_search;
        let search = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_clearable(true, cx);
            field
        });
        cx.observe(&search, |this, search, cx| {
            let field = search.read(cx);
            if field.is_composing() {
                return;
            }
            let text = field.text().to_owned();
            if let Some(picker) = this.forward_host_picker.as_mut()
                && picker.search == search
                && picker.phrase != text
            {
                picker.phrase = text;
                picker.highlight = 0;
                picker.scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
            }
            cx.notify();
        })
        .detach();
        window.focus(search.read(cx).focus_handle());
        let chosen = if let Some(editor) = self.forwards.editor() {
            editor.host
        } else {
            match self.forwards.scope() {
                ForwardScope::All => None,
                ForwardScope::Host(id) => Some(id),
            }
        };
        let highlight = self
            .forward_host_candidates()
            .iter()
            .position(|id| Some(*id) == chosen)
            .unwrap_or(0);
        let scroll = UniformListScrollHandle::new();
        scroll.scroll_to_item(highlight, ScrollStrategy::Center);
        self.forward_host_picker = Some(ForwardHostPicker {
            search,
            phrase: String::new(),
            highlight,
            scroll,
        });
        cx.notify();
    }

    /// Closes the through-host picker and gives the keyboard back to its control.
    pub(super) fn close_forward_host_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.forward_host_picker.take().is_some() {
            if self.forwards.editor().is_some() {
                window.focus(&self.forward_host_focus);
            } else {
                window.focus(&self.bottom_drawer_focus);
            }
            cx.notify();
        }
    }

    fn forward_host_candidates(&self) -> Vec<HostId> {
        let phrase = self
            .forward_host_picker
            .as_ref()
            .map(|picker| picker.phrase.trim().to_lowercase())
            .unwrap_or_default();
        let terms: Vec<_> = phrase.split_whitespace().collect();
        let scoped = self.forwards.editor().is_none().then(|| {
            self.forwards
                .book()
                .rules()
                .iter()
                .map(ForwardRule::host)
                .collect::<std::collections::HashSet<_>>()
        });
        self.book
            .hosts()
            .iter()
            .filter(|host| {
                if scoped.as_ref().is_some_and(|ids| !ids.contains(&host.id())) {
                    return false;
                }
                if terms.is_empty() {
                    return true;
                }
                let haystack =
                    format!("{} {}", self.saved_ssh_name(host), ssh_address(host)).to_lowercase();
                terms.iter().all(|term| haystack.contains(term))
            })
            .map(HostConfig::id)
            .collect()
    }

    /// Takes `id` as the host the tunnel goes through and closes the picker.
    fn pick_forward_host(&mut self, id: HostId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.forwards.editor_mut()
            && self.book.host(id).is_some()
        {
            editor.host = Some(id);
            editor.error = None;
        } else if self.forwards.editor().is_none()
            && self.forwards.book().rules().iter().any(|r| r.host() == id)
        {
            self.forwards.set_scope(ForwardScope::Host(id));
            self.forward_rules.reset();
        }
        self.close_forward_host_picker(window, cx);
        cx.notify();
    }

    /// Up and Down move the mark through the candidates, Enter picks the marked one and
    /// Escape closes the list. They are taken before the search field sees them: the
    /// field would read Enter as a submit of its own.
    fn forward_host_picker_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.number_of_modifiers() != 0 {
            return;
        }
        if self
            .forward_host_picker
            .as_ref()
            .is_none_or(|picker| picker.search.read(cx).is_composing())
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        if !matches!(
            key,
            "up" | "down" | "pageup" | "pagedown" | "enter" | "escape" | "tab"
        ) {
            return;
        }
        let candidates = self.forward_host_candidates();
        let Some(picker) = self.forward_host_picker.as_mut() else {
            return;
        };
        let last = candidates.len().saturating_sub(1);
        match key {
            "up" | "down" | "pageup" | "pagedown" => {
                let delta = if matches!(key, "up" | "down") {
                    1
                } else {
                    FORWARD_HOST_ROWS
                };
                picker.highlight = if matches!(key, "down" | "pagedown") {
                    picker.highlight.saturating_add(delta).min(last)
                } else {
                    picker.highlight.saturating_sub(delta).min(last)
                };
                picker
                    .scroll
                    .scroll_to_item(picker.highlight, ScrollStrategy::Center);
            }
            "enter" if !event.is_held => {
                if let Some(id) = candidates.get(picker.highlight.min(last)).copied() {
                    self.pick_forward_host(id, window, cx);
                }
            }
            "escape" | "tab" => self.close_forward_host_picker(window, cx),
            _ => {}
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The keys of the closed through-host control: Enter, Space or Down opens the
    /// picker, and Tab walks on to the form's fields.
    fn forward_host_control_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" | "space" | "down" if !modifiers.shift => {
                self.toggle_forward_host_picker(window, cx);
            }
            "tab" => {
                let fields = self.forward_tab_fields();
                let field = if modifiers.shift {
                    fields.last()
                } else {
                    fields.first()
                };
                if let Some(field) = field {
                    window.focus(field.read(cx).focus_handle());
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The search, the marked candidate and how many candidates the open through-host
    /// picker shows, for the tests.
    #[cfg(test)]
    pub(crate) fn forward_host_picker_for_test(&self, cx: &App) -> Option<(String, usize, usize)> {
        let picker = self.forward_host_picker.as_ref()?;
        Some((
            picker.search.read(cx).text().to_owned(),
            picker.highlight,
            self.forward_host_candidates().len(),
        ))
    }

    /// The host the tunnel form goes through, for the tests.
    #[cfg(test)]
    pub(crate) fn forward_editor_host_for_test(&self) -> Option<HostId> {
        self.forwards.editor().and_then(|editor| editor.host)
    }

    /// Whether the through-host control holds the keyboard, for the tests.
    #[cfg(test)]
    pub(crate) fn forward_host_control_focused_for_test(&self, window: &Window) -> bool {
        self.forward_host_focus.is_focused(window)
    }

    /// The current forward editor's `(label, listen_host, listen_port, target_host, target_port)`,
    /// for tests verifying cross-module Monitor -> Forward Port prefilling (R10).
    #[cfg(test)]
    pub(crate) fn forward_editor_fields_for_test(
        &self,
        cx: &App,
    ) -> Option<(String, String, String, String, String)> {
        self.forwards.editor()?;
        Some((
            self.forward_label.read(cx).text().to_owned(),
            self.forward_listen_host.read(cx).text().to_owned(),
            self.forward_listen_port.read(cx).text().to_owned(),
            self.forward_target_host.read(cx).text().to_owned(),
            self.forward_target_port.read(cx).text().to_owned(),
        ))
    }

    /// The through-host control: the chosen host as a field that opens a searchable
    /// list, with the list under it while it is open (ADR-7).
    fn forward_host_control(&self, editor: &ForwardEditor, cx: &mut Context<Self>) -> gpui::Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let chosen = editor.host.and_then(|id| self.book.host(id));
        let ring = theme::swatch(palette::FOCUS_RING);
        let open = self.forward_host_picker.is_some();
        let trigger = components::field_frame(
            if open {
                ControlState::Focused
            } else {
                ControlState::Resting
            },
            metrics,
        )
        .id("forwards.host")
        .debug_selector(|| "forwards.host".to_owned())
        .track_focus(&self.forward_host_focus)
        .focus(move |style| style.border_color(ring))
        .cursor_pointer()
        .when_some(chosen, |field, host| {
            field.tooltip(components::tooltip(self.saved_ssh_target(host)))
        })
        .child(icons::icon(
            Icon::Server,
            metrics.small_icon_size(),
            theme::swatch(palette::TEXT_MUTED),
        ))
        .child(
            div()
                .flex_none()
                .max_w(metrics.scale(FORWARD_HOST_NAME_MAX))
                .truncate()
                .text_size(metrics.label_size())
                .text_color(theme::swatch(if chosen.is_some() {
                    palette::TEXT_PRIMARY
                } else {
                    palette::TEXT_MUTED
                }))
                .debug_selector(|| "forwards.host.name".to_owned())
                .child(SharedString::from(chosen.map_or_else(
                    || ux.fwd_host_choose.to_owned(),
                    |host| self.saved_ssh_name(host),
                ))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(crate::app::terminal::monospace_family())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "forwards.host.endpoint".to_owned())
                .children(chosen.map(|host| SharedString::from(ssh_address(host)))),
        )
        .child(icons::icon(
            if open {
                Icon::ChevronUp
            } else {
                Icon::ChevronDown
            },
            metrics.small_icon_size(),
            theme::swatch(palette::TEXT_MUTED),
        ))
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            view.forward_host_control_key(event, window, cx);
        }))
        .on_click(cx.listener(|view, _event, window, cx| {
            view.toggle_forward_host_picker(window, cx);
        }));
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            // A press anywhere else closes the list; the control itself toggles it.
            .when(open, |control| {
                control.on_mouse_down_out(cx.listener(|view, _event, window, cx| {
                    view.close_forward_host_picker(window, cx);
                }))
            })
            .child(trigger)
            .children(self.forward_host_picker_card(editor.host, cx))
    }

    /// The open through-host picker: its search field over the hosts it narrows.
    fn forward_host_picker_card(
        &self,
        selected: Option<HostId>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let picker = self.forward_host_picker.as_ref()?;
        let metrics = self.metrics();
        let ux = copy::ux();
        let candidates = self.forward_host_candidates();
        let marked = picker.highlight.min(candidates.len().saturating_sub(1));
        let row_height = metrics.control_height();
        let weak = cx.entity().downgrade();
        let route = candidates
            .get(marked)
            .and_then(|id| self.book.host(*id))
            .map(|host| self.forward_route_detail(host, "forwards.host.route"));
        let count = candidates.len();
        let list = div()
            .relative()
            .flex_none()
            .w_full()
            .min_w_0()
            .h(row_height * count.min(FORWARD_HOST_ROWS))
            .debug_selector(|| "forwards.host.options".to_owned())
            .when(count != 0, |el| {
                el.child(
                    gpui::uniform_list("forwards.host.list", count, move |range, _, cx| {
                        weak.update(cx, |view, cx| {
                            range
                                .filter_map(|index| {
                                    let id = *candidates.get(index)?;
                                    let host = view.book.host(id)?;
                                    let marked_row = index == marked;
                                    let chosen = selected == Some(id);
                                    let hover = theme::swatch(palette::SURFACE_HOVER);
                                    Some(
                                        div()
                                            .id(SharedString::from(format!(
                                                "forwards.host.option.{index}"
                                            )))
                                            .debug_selector(move || {
                                                format!("forwards.host.option.{index}")
                                            })
                                            .flex()
                                            .flex_none()
                                            .items_center()
                                            .gap(metrics.scale(spacing::TIGHT))
                                            .w_full()
                                            .h(row_height)
                                            .px(metrics.scale(spacing::TIGHT))
                                            .rounded(px(radius::SMALL))
                                            .cursor_pointer()
                                            .tooltip(components::tooltip(
                                                view.saved_ssh_target(host),
                                            ))
                                            .when(marked_row, |row| {
                                                row.bg(theme::swatch(palette::SURFACE_SELECTED))
                                            })
                                            .when(!marked_row, |row| {
                                                row.hover(move |style| style.bg(hover))
                                            })
                                            .child(icons::icon(
                                                if chosen { Icon::Check } else { Icon::Server },
                                                metrics.small_icon_size(),
                                                theme::swatch(if chosen || marked_row {
                                                    palette::ACCENT
                                                } else {
                                                    palette::TEXT_MUTED
                                                }),
                                            ))
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .max_w(metrics.scale(FORWARD_HOST_NAME_MAX))
                                                    .truncate()
                                                    .text_size(metrics.label_size())
                                                    .text_color(theme::swatch(
                                                        palette::TEXT_PRIMARY,
                                                    ))
                                                    .child(SharedString::from(
                                                        view.saved_ssh_name(host),
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(
                                                        crate::app::terminal::monospace_family(),
                                                    )
                                                    .text_size(metrics.caption_size())
                                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                                    .debug_selector(move || {
                                                        format!("forwards.host.endpoint.{index}")
                                                    })
                                                    .child(SharedString::from(ssh_address(host))),
                                            )
                                            .on_click(cx.listener(
                                                move |view, _event, window, cx| {
                                                    view.pick_forward_host(id, window, cx);
                                                },
                                            )),
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                    })
                    .track_scroll(picker.scroll.clone())
                    .size_full(),
                )
                .child(crate::app::scrollbar::for_list(
                    "forwards.host.scrollbar",
                    &picker.scroll,
                ))
            });
        let none = (count == 0).then(|| {
            div()
                .debug_selector(|| "forwards.host.none".to_owned())
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::TIGHT))
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(ux.fwd_host_no_match)
        });
        Some(
            components::menu_card("forwards.host.picker", metrics)
                .w_full()
                .min_w_0()
                .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    view.forward_host_picker_key(event, window, cx);
                }))
                .child(
                    div()
                        .flex_none()
                        .debug_selector(|| "forwards.host.search".to_owned())
                        .child(picker.search.clone()),
                )
                .child(list)
                .children(route)
                .children(none),
        )
    }

    /// Keep the endpoint visible in each single-line field, with the complete
    /// public route available to keyboard users before picking and saving.
    fn forward_route_detail(&self, host: &HostConfig, selector: &'static str) -> gpui::Div {
        let metrics = self.metrics();
        div()
            .debug_selector(move || selector.to_owned())
            .flex_none()
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .font_family(crate::app::terminal::monospace_family())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .child(SharedString::from(self.saved_ssh_target(host)))
    }

    fn fill_forward_fields(
        &mut self,
        label: &str,
        listen_host: &str,
        listen_port: &str,
        target_host: &str,
        target_port: &str,
        cx: &mut Context<Self>,
    ) {
        self.mark_forward_issue(None, cx);
        self.forward_label.update(cx, |field, cx| {
            field.set_text(label, cx);
        });
        self.forward_listen_host.update(cx, |field, cx| {
            field.set_text(listen_host, cx);
        });
        self.forward_listen_port.update(cx, |field, cx| {
            field.set_text(listen_port, cx);
        });
        self.forward_target_host.update(cx, |field, cx| {
            field.set_text(target_host, cx);
        });
        self.forward_target_port
            .update(cx, |field, cx| field.set_text(target_port, cx));
    }

    pub(super) fn edit_forward(&mut self, id: ForwardId, cx: &mut Context<Self>) {
        let Some(rule) = self.forwards.book().rule(id).cloned() else {
            return;
        };
        self.forwards.begin_edit(id);
        self.forward_host_picker = None;
        let target = rule.target();
        self.fill_forward_fields(
            rule.label().unwrap_or(""),
            rule.listen().host(),
            &rule.listen().port().get().to_string(),
            target.map(shellune_core::Endpoint::host).unwrap_or(""),
            &target
                .map(|endpoint| endpoint.port().get().to_string())
                .unwrap_or_default(),
            cx,
        );
        cx.notify();
    }

    #[cfg(feature = "ui-capture")]
    pub fn capture_rule_list(&mut self, deleting: bool, cx: &mut Context<Self>) {
        let mut book = self.forwards.book().clone();
        for i in 0..60 {
            let host = &self.book.hosts()[i % self.book.hosts().len()];
            let rule = ForwardRule::local(
                host.id(),
                shellune_core::Endpoint::loopback(12500 + i as u16).expect("fixture port"),
                shellune_core::Endpoint::new("db.primary.internal", 5432)
                    .expect("fixture destination"),
            )
            .with_label(Some(format!("Analytics {:02}", i + 1)))
            .with_auto_start(i % 2 == 0);
            book.insert(rule).expect("fixture rule");
        }
        self.forwards.replace_book(book);
        self.forwards.set_scope(ForwardScope::All);
        self.sync_forward_section();
        if deleting && let Some(rule) = self.forwards.book().rules().first() {
            self.ask_forward(rule.id(), ForwardConfirm::Delete, cx);
        }
        cx.notify();
    }

    #[cfg(feature = "ui-capture")]
    pub fn capture_forward_draft(&mut self, invalid: bool, cx: &mut Context<Self>) {
        self.fill_forward_fields(
            "Analytics · Postgres",
            "127.0.0.1",
            if invalid { "65536" } else { "15432" },
            "analytics.internal",
            "5432",
            cx,
        );
        if invalid
            && let Some(editor) = self.forwards.editor()
            && let Err(issue) = self.forward_route(editor, cx)
        {
            self.mark_forward_issue(Some(issue), cx);
            self.forwards
                .fail_editor(issue.message(self.workspace.locale()).to_owned());
        }
        cx.notify();
    }

    fn report_forward_action_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.forwards.note_action_error(error.clone());
        let message = copy::fill(copy::ux().fwd_action_failed, &[("reason", &error)]);
        self.toast(Tone::Danger, message, None, cx);
    }

    fn save_forward_inner(&mut self, cx: &mut Context<Self>) -> Option<ForwardId> {
        let editor = self.forwards.editor()?;
        if let Err(issue) = self.forward_route(editor, cx) {
            let message = issue.message(self.workspace.locale());
            self.mark_forward_issue(Some(issue), cx);
            self.forwards.fail_editor(message.to_owned());
            cx.notify();
            return None;
        }
        let label = self.forward_label.read(cx).text().to_owned();
        let listen_host = self.forward_listen_host.read(cx).text().to_owned();
        let listen_port = self.forward_listen_port.read(cx).text().to_owned();
        let target_host = self.forward_target_host.read(cx).text().to_owned();
        let target_port = self.forward_target_port.read(cx).text().to_owned();
        let (book, id) = match self.forwards.preview_with_label(
            &label,
            &listen_host,
            &listen_port,
            &target_host,
            &target_port,
        ) {
            Ok(result) => result,
            Err(error) => {
                self.forwards.fail_editor(error);
                cx.notify();
                return None;
            }
        };
        if let Err(error) = self.write_forwards_file(&book) {
            self.forwards.fail_editor(error.to_string());
            cx.notify();
            return None;
        }
        self.forwards.adopt(book);
        self.sync_forward_section();
        self.note_data_changed(cx);
        cx.notify();
        Some(id)
    }

    pub(super) fn save_forward(&mut self, cx: &mut Context<Self>) {
        let _ = self.save_forward_inner(cx);
    }

    pub(super) fn save_and_start_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.save_forward_inner(cx) {
            self.start_forward(id, cx);
        }
    }

    pub(super) fn copy_forward(&mut self, id: ForwardId, cx: &mut Context<Self>) {
        let Some(rule) = self.forwards.copy_of(id) else {
            self.report_forward_action_error("that forward is not saved".to_owned(), cx);
            cx.notify();
            return;
        };
        let mut book = self.forwards.book().clone();
        if let Err(error) = book.insert(rule) {
            self.report_forward_action_error(error.to_string(), cx);
            cx.notify();
            return;
        }
        if let Err(error) = self.write_forwards_file(&book) {
            self.report_forward_action_error(error.to_string(), cx);
            cx.notify();
            return;
        }
        self.forwards.adopt(book);
        self.sync_forward_section();
        self.note_data_changed(cx);
        cx.notify();
    }

    pub(super) fn delete_forward(&mut self, id: ForwardId, cx: &mut Context<Self>) {
        // The rules without this one are written first, and only a saved delete stops
        // the tunnel: a delete that cannot be written - refused while a data file
        // could not be read, or failing on disk - leaves the rule in the file and its
        // tunnel running, and says why (R7).
        let book = match self.forwards.without(id) {
            Ok(book) => book,
            Err(error) => {
                self.report_forward_action_error(error, cx);
                cx.notify();
                return;
            }
        };
        let running = self.forwards.phase_for(id).is_active();
        if let Err(error) = self.write_forwards_file(&book) {
            // Only a tunnel that is listening or starting keeps running; a rule that
            // was idle is just still saved.
            let strings = copy::ux_for(self.workspace.locale());
            let template = if running {
                strings.fwd_delete_unsaved
            } else {
                strings.fwd_delete_unsaved_idle
            };
            let reason = copy::fill(template, &[("reason", &error.to_string())]);
            self.report_forward_action_error(reason, cx);
            cx.notify();
            return;
        }
        self.forwards.adopt(book);
        self.sync_forward_section();
        self.note_data_changed(cx);
        cx.notify();
    }

    pub(super) fn stop_forward(&mut self, id: ForwardId, cx: &mut Context<Self>) {
        let _ = self.forwards.stop_one(id);
        self.sync_forward_section();
        self.watch_forwards(cx);
        cx.notify();
    }

    /// Stops only the rules this session carries.
    pub(super) fn stop_session_forwards(&mut self, id: SessionId) {
        let _ = self.forwards.stop_session(id);
    }

    pub(super) fn carrier_for_host(&self, host: HostId) -> Option<SessionId> {
        self.workspace
            .sessions()
            .items()
            .iter()
            .find_map(|session| {
                if self.reusable_ssh(host, session)
                    // A forwarding listener is an SSH capability; asking the set keeps a
                    // protocol without one from ever being offered as its carrier (R18).
                    && self
                        .workspace
                        .capabilities(session.id())
                        .allows(shellune_core::Capability::Forwarding)
                    && self.forwards.has_carrier(session.id())
                {
                    Some(session.id())
                } else {
                    None
                }
            })
    }

    pub(super) fn watch_forwards(&mut self, cx: &mut Context<Self>) {
        if self.forwards_polling {
            return;
        }
        self.forwards_polling = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(40))
                    .await;
                match this.update(cx, |view, cx| view.pump_forwards(cx)) {
                    Ok(true) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }

    fn pump_forwards(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = self.note_dead_forward_carriers();
        let before = self.forwards.carrier_sessions();
        if self.forwards.pump() {
            changed = true;
        }
        for id in before {
            if !self.forwards.has_carrier(id) && self.forward_carriers.contains_key(&id) {
                self.forward_carriers.remove(&id);
                let _ = self
                    .workspace
                    .session_failed(id, shellune_core::SessionFailure::ConnectionLost);
                changed = true;
            }
        }
        if changed {
            self.sync_forward_section();
            cx.notify();
        }
        if !self.forwards.has_carriers() && self.forward_carriers.is_empty() {
            self.forwards_polling = false;
            return false;
        }
        true
    }

    /// A pure-forward connection that ended is no longer a carrier.
    fn note_dead_forward_carriers(&mut self) -> bool {
        let ids: Vec<SessionId> = self.forward_carriers.keys().copied().collect();
        let mut changed = false;
        for id in ids {
            let dead = self.forward_carriers.get_mut(&id).is_some_and(|carrier| {
                carrier.link.drain().iter().any(|event| {
                    matches!(
                        event,
                        crate::app::remote::LinkEvent::Exited { .. }
                            | crate::app::remote::LinkEvent::FailedRemote(_)
                            | crate::app::remote::LinkEvent::FailedChain(_)
                    )
                })
            });
            if dead {
                self.forwards.detach(id);
                self.forward_carriers.remove(&id);
                let _ = self
                    .workspace
                    .session_failed(id, shellune_core::SessionFailure::ConnectionLost);
                changed = true;
            }
        }
        changed
    }

    /// Start opted-in loopback rules on a new SSH session. Public listeners
    /// always require a separate, interactive review.
    pub(super) fn auto_start_forwards_for_session(
        &mut self,
        session: SessionId,
        host_id: HostId,
        cx: &mut Context<Self>,
    ) {
        let ids = self.forwards.auto_start_ids_for_host(host_id);
        if ids.is_empty() || !self.forwards.has_carrier(session) {
            return;
        }
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let mut skipped_exposed = false;
        let mut started_any = false;
        for id in ids {
            let Some(rule) = self.forwards.book().rule(id).cloned() else {
                continue;
            };
            if rule.needs_exposure_confirmation() {
                skipped_exposed = true;
                continue;
            }
            match self.forwards.prepare_start(id, Some(session)) {
                Ok(ForwardStart::Ready { session, spec }) => {
                    if self.forwards.send(session, ForwardCommand::Start(spec)) {
                        started_any = true;
                    }
                }
                Ok(ForwardStart::Exposure { .. }) => {
                    skipped_exposed = true;
                }
                Ok(ForwardStart::Connection { .. }) | Err(_) => {}
            }
        }
        if skipped_exposed {
            self.toast(
                Tone::Warning,
                ops.forward_auto_start_exposed_notice,
                None,
                cx,
            );
        }
        if started_any {
            self.watch_forwards(cx);
        }
        self.sync_forward_section();
        cx.notify();
    }

    fn open_local_forward_in_browser(&mut self, url: &str, cx: &mut Context<Self>) {
        // Double-check the URL scheme/host so only validated local http:// URLs are opened.
        if !(url.starts_with("http://127.") || url.starts_with("http://[::1]:")) {
            return;
        }
        #[cfg(test)]
        {
            self.last_opened_forward_url = Some(url.to_owned());
            cx.notify();
        }
        #[cfg(not(test))]
        cx.open_url(url);
    }

    #[cfg(test)]
    pub fn last_opened_forward_url_for_test(&self) -> Option<String> {
        self.last_opened_forward_url.clone()
    }

    #[cfg(test)]
    pub fn forward_stop_all_confirm_for_test(&self) -> Option<HostId> {
        self.forward_stop_all_confirm
            .as_ref()
            .map(|request| request.host)
    }

    #[cfg(test)]
    pub fn install_listening_forward_for_test(
        &mut self,
        session: SessionId,
        rule: ForwardRule,
        host: &str,
        port: u16,
    ) -> shellune_ssh::forwarding::ObservedForwards {
        let id = rule.id();
        if self.forwards.book().rule(id).is_none() {
            let mut book = self.forwards.book().clone();
            book.insert(rule).expect("the test rule is new");
            self.forwards.replace_book(book);
        }
        self.forwards
            .note_listening_for_test(id, session, host, port);
        self.forwards.attach_observed_for_test(session)
    }

    /// Whether the rule's phase is listening.
    #[cfg(test)]
    pub fn forward_listening_for_test(&self, id: ForwardId) -> bool {
        self.forwards.is_listening_for_test(id)
    }

    /// Status and listen text the row draws for one saved rule.
    #[cfg(test)]
    pub fn forward_row_summary_for_test(&self, index: usize) -> Option<String> {
        let row = self.forwards.rows().into_iter().nth(index)?;
        let (status, _, _) = phase_text(&row.phase, row.attempt.as_ref(), self.strings());
        let listen = displayed_listen(&row.rule, &row.phase);
        Some(format!("{status} {listen}"))
    }

    /// Opens the editor on one rule, for a test.
    #[cfg(test)]
    pub fn edit_forward_for_test(&mut self, id: ForwardId, cx: &mut Context<Self>) {
        self.edit_forward(id, cx);
    }

    /// Replaces the listen fields, for a test.
    #[cfg(test)]
    pub fn set_forward_listen_for_test(&mut self, host: &str, port: &str, cx: &mut Context<Self>) {
        self.forward_listen_host
            .update(cx, |field, cx| field.set_text(host, cx));
        self.forward_listen_port
            .update(cx, |field, cx| field.set_text(port, cx));
    }

    /// The stop or delete the user is being asked about, for a test.
    #[cfg(test)]
    pub fn forward_confirm_for_test(&self) -> Option<(ForwardId, ForwardConfirm)> {
        self.forward_confirm
            .as_ref()
            .map(|request| (request.rule.id(), request.action))
    }

    /// The kind the open tunnel form has chosen, for a test.
    #[cfg(test)]
    pub fn forward_editor_kind_for_test(&self) -> Option<ForwardKind> {
        self.forwards.editor().map(|editor| editor.kind)
    }

    /// Saves the open forward form, for a test.
    #[cfg(test)]
    pub fn save_forward_for_test(&mut self, cx: &mut Context<Self>) {
        self.save_forward(cx);
    }

    /// Sets the label field on the forward form, for a test.
    #[cfg(test)]
    pub fn set_forward_label_for_test(&mut self, label: &str, cx: &mut Context<Self>) {
        self.forward_label
            .update(cx, |field, cx| field.set_text(label, cx));
    }

    /// Sets the target fields on the forward form, for a test.
    #[cfg(test)]
    pub fn set_forward_target_for_test(&mut self, host: &str, port: &str, cx: &mut Context<Self>) {
        self.forward_target_host
            .update(cx, |field, cx| field.set_text(host, cx));
        self.forward_target_port
            .update(cx, |field, cx| field.set_text(port, cx));
    }

    /// Sets the forwards search box text, for a test.
    #[cfg(test)]
    pub fn set_forward_search_for_test(&mut self, query: &str, cx: &mut Context<Self>) {
        self.forward_search
            .update(cx, |field, cx| field.set_text(query, cx));
        cx.notify();
    }

    /// The current list-level action error on the forwards page, for a test.
    #[cfg(test)]
    pub fn forward_action_error_for_test(&self) -> Option<String> {
        self.forwards.action_error().map(str::to_owned)
    }

    /// Marks one saved rule as carrier-lost, for a test.
    #[cfg(test)]
    pub fn note_forward_carrier_lost_for_test(&mut self, id: ForwardId, cx: &mut Context<Self>) {
        self.forwards.note_carrier_lost_for_test(id);
        cx.notify();
    }

    /// Sets the `auto_start` toggle on the open forward form, for tests.
    #[cfg(test)]
    pub fn set_forward_auto_start_for_test(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.forwards.editor_mut() {
            editor.auto_start = enabled;
            cx.notify();
        }
    }

    /// Reads whether a saved forward rule currently has `auto_start` enabled, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn forward_auto_start_for_test(&self, id: ForwardId) -> Option<bool> {
        self.forwards.book().rule(id).map(ForwardRule::auto_start)
    }

    /// Records live traffic stats on one listening forward rule, for tests.
    #[cfg(test)]
    pub fn note_forward_stats_for_test(
        &mut self,
        id: ForwardId,
        active_connections: usize,
        tx_bytes: u64,
        rx_bytes: u64,
        cx: &mut Context<Self>,
    ) {
        self.forwards
            .note_stats_for_test(id, active_connections, tx_bytes, rx_bytes);
        cx.notify();
    }

    /// Triggers auto-start forwarding rules on a connected session, for tests.
    #[cfg(test)]
    pub fn auto_start_forwards_for_session_for_test(
        &mut self,
        session: SessionId,
        host_id: HostId,
        cx: &mut Context<Self>,
    ) {
        self.auto_start_forwards_for_session(session, host_id, cx);
    }

    /// Which hosts the forward dialog is listing, for a test.
    #[cfg(test)]
    pub fn forward_scope_for_test(&self) -> ForwardScope {
        self.forwards.scope()
    }

    fn forward_question(
        &self,
        id: ForwardId,
        question: ForwardConfirm,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let Some(rule) = self.forwards.book().rule(id) else {
            // The rule was removed while the question was on screen; the answer has
            // nothing left to name.
            return div();
        };
        let phase = self.forwards.phase_for(id);
        let listen = displayed_listen(rule, phase);
        let host_name = self
            .book
            .host(rule.host())
            .map_or_else(|| "?".to_owned(), |host| self.saved_ssh_name(host));
        let endpoint = match rule.kind() {
            ForwardKind::Local => format!("{} {}", ux.fwd_here, listen),
            ForwardKind::Remote => format!("{} {}", ux.fwd_there, listen),
            ForwardKind::Dynamic => format!("{} {} (SOCKS)", ux.fwd_here, listen),
        };
        let (title, body, confirm_label, confirm_variant) = match question {
            ForwardConfirm::Delete => {
                let rule_text = format!(
                    "{} · {} · {endpoint}",
                    kind_label(rule.kind(), strings),
                    host_name
                );
                let running = if phase.is_active() {
                    ux.fwd_delete_running
                } else {
                    ux.fwd_delete_saved
                };
                (
                    ux.fwd_delete_title,
                    copy::fill(
                        ux.fwd_delete_body,
                        &[("rule", &rule_text), ("running", running)],
                    ),
                    ux.fwd_delete_action,
                    Variant::Danger,
                )
            }
        };
        // The question is an inline form above the rows it is about (ADR-7).
        let (tone, icon) = match question {
            ForwardConfirm::Delete => (Tone::Danger, Icon::Trash),
        };
        components::inline_form(tone, metrics)
            .debug_selector(|| "forwards.confirm".to_owned())
            .child(components::form_heading(tone, icon, title, metrics))
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "forwards.confirm.body".to_owned())
                    .child(SharedString::from(body)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(self.text_button(
                        SharedString::from("forwards.confirm.no"),
                        strings.files_cancel,
                        Variant::Secondary,
                        cx,
                        |view, cx| view.cancel_forward_confirm(cx),
                    ))
                    .child(self.text_button(
                        SharedString::from("forwards.confirm.yes"),
                        confirm_label,
                        confirm_variant,
                        cx,
                        move |view, cx| view.confirm_forward(id, cx),
                    )),
            )
    }
    fn exposure_question(&self, review: &StartReview, cx: &mut Context<Self>) -> gpui::Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let rule = review.rule();
        let id = rule.id();
        let listen = rule.listen();
        let body = match listen.bind_exposure() {
            BindExposure::AllInterfaces => strings.forward_exposure_all,
            _ => strings.forward_exposure_named,
        };
        let (n, total, batch_size) = review.progress();
        let progress = copy::fill(
            wb.fwd_exposure_progress,
            &[
                ("step", &n.to_string()),
                ("steps", &total.to_string()),
                ("count", &batch_size.to_string()),
            ],
        );
        let confirm = if n < total {
            wb.fwd_continue_review
        } else if batch_size > 1 {
            wb.fwd_confirm_batch
        } else {
            strings.forward_exposure_confirm
        };
        components::inline_form(Tone::Warning, metrics)
            .debug_selector(|| "forwards.exposure".to_owned())
            .when(batch_size > 1, |el| {
                el.child(
                    div()
                        .debug_selector(|| "forwards.exposure.progress".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(progress),
                )
            })
            .child(components::form_heading(
                Tone::Warning,
                Icon::Globe,
                strings.forward_exposure_title,
                metrics,
            ))
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(SharedString::from(format!("{listen} · {body}"))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(self.text_button(
                        SharedString::from("forwards.exposure.cancel"),
                        strings.forward_exposure_cancel,
                        Variant::Secondary,
                        cx,
                        |view, cx| view.cancel_forward_exposure(cx),
                    ))
                    .child(self.text_button(
                        SharedString::from("forwards.exposure.confirm"),
                        confirm,
                        Variant::Danger,
                        cx,
                        move |view, cx| view.confirm_forward_exposure(id, cx),
                    )),
            )
    }
}

pub(super) fn displayed_listen(rule: &ForwardRule, phase: &ForwardPhase) -> String {
    match phase {
        ForwardPhase::Listening { host, port, .. } => {
            if host.contains(':') {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            }
        }
        _ => rule.listen().to_string(),
    }
}

fn format_forward_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.1} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub(super) fn kind_label(kind: ForwardKind, _strings: &Strings) -> &'static str {
    let ux = copy::ux();
    match kind {
        ForwardKind::Local => ux.fwd_kind_local,
        ForwardKind::Remote => ux.fwd_kind_remote,
        ForwardKind::Dynamic => ux.fwd_kind_dynamic,
    }
}

fn phase_text(
    phase: &ForwardPhase,
    attempt: Option<&ForwardFailure>,
    strings: &Strings,
) -> (&'static str, Tone, Option<String>) {
    let (label, tone) = match phase {
        ForwardPhase::Saved => (strings.forward_saved, Tone::Neutral),
        ForwardPhase::Starting { .. } => (strings.forward_starting, Tone::Warning),
        ForwardPhase::Listening { .. } => (strings.forward_listening, Tone::Positive),
        ForwardPhase::Stopped => (strings.forward_stopped, Tone::Neutral),
        ForwardPhase::Failed { .. } => (strings.forward_failed, Tone::Danger),
    };
    let detail = match phase {
        ForwardPhase::Failed { failure, .. } => Some(failure_text(failure, strings)),
        _ => attempt.map(|failure| failure_text(failure, strings)),
    };
    (label, tone, detail)
}

/// Why a tunnel is not listening, in the interface language.
///
/// The transport words its own failures in English and has no idea which language the
/// window is drawn in. The reasons a user meets most - a port another program holds, a
/// port this account may not bind, a server that refused, a target that is not there -
/// are said here, with the endpoint filled in. A reason this table does not know is
/// printed as it came, so a new failure is never hidden (R6).
fn failure_text(failure: &ForwardFailure, strings: &Strings) -> String {
    let ux = copy::ux();
    match failure {
        ForwardFailure::CarrierLost => strings.forward_carrier_lost.to_owned(),
        ForwardFailure::PortInUse { host, port } => copy::fill(
            ux.fwd_failure_in_use,
            &[("host", host), ("port", &port.to_string())],
        ),
        ForwardFailure::PermissionDenied { host, port } => copy::fill(
            ux.fwd_failure_denied,
            &[("host", host), ("port", &port.to_string())],
        ),
        ForwardFailure::ServerRefused { detail } => {
            copy::fill(ux.fwd_failure_server, &[("detail", detail)])
        }
        ForwardFailure::TargetUnreachable { host, port, detail } => copy::fill(
            ux.fwd_failure_target,
            &[
                ("host", host),
                ("port", &port.to_string()),
                ("detail", detail),
            ],
        ),
        other => other.to_string(),
    }
}

/// Builds a ready-to-paste `ssh -L ...` command for an active local port forward (R8).
pub(super) fn ssh_local_forward_command(
    rule: &ForwardRule,
    host: Option<&HostConfig>,
    bound_host: &str,
    bound_port: u16,
) -> Option<String> {
    if rule.kind() != ForwardKind::Local || bound_port == 0 {
        return None;
    }
    let target = rule.target()?;
    let trimmed_bind = bound_host.trim().trim_matches(|c| c == '[' || c == ']');
    let listen_spec = if trimmed_bind.is_empty()
        || trimmed_bind == "127.0.0.1"
        || trimmed_bind.eq_ignore_ascii_case("localhost")
    {
        bound_port.to_string()
    } else if trimmed_bind.contains(':') {
        format!("[{trimmed_bind}]:{bound_port}")
    } else {
        format!("{trimmed_bind}:{bound_port}")
    };
    let target_host = target.host();
    let target_spec = if target_host.contains(':') {
        format!("[{target_host}]:{}", target.port())
    } else {
        format!("{target_host}:{}", target.port())
    };
    let mut parts = vec![
        "ssh".to_owned(),
        "-L".to_owned(),
        format!("{listen_spec}:{target_spec}"),
    ];
    if let Some(host) = host {
        if host.port().get() != 22 {
            parts.push("-p".to_owned());
            parts.push(host.port().get().to_string());
        }
        let user = host.user().trim();
        let addr = host.address().trim();
        if user.is_empty() {
            parts.push(addr.to_owned());
        } else {
            parts.push(format!("{user}@{addr}"));
        }
    } else {
        parts.push("<host>".to_owned());
    }
    Some(parts.join(" "))
}

#[cfg(test)]
mod forwarding_quick_action_tests {
    use super::*;
    use shellune_core::Endpoint;

    #[test]
    fn ssh_local_forward_command_formats_default_and_custom_binds() {
        let host = HostConfig::new("prod", "10.0.0.5", 2222, "deploy").expect("host");
        let rule = ForwardRule::local(
            host.id(),
            Endpoint::new("127.0.0.1", 8080).expect("listen"),
            Endpoint::new("127.0.0.1", 80).expect("target"),
        );
        assert_eq!(
            ssh_local_forward_command(&rule, Some(&host), "127.0.0.1", 8080).as_deref(),
            Some("ssh -L 8080:127.0.0.1:80 -p 2222 deploy@10.0.0.5")
        );
        assert_eq!(
            ssh_local_forward_command(&rule, Some(&host), "::1", 8080).as_deref(),
            Some("ssh -L [::1]:8080:127.0.0.1:80 -p 2222 deploy@10.0.0.5")
        );
    }
}
