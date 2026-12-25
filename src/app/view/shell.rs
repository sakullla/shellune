//! The window's frame: one top bar that is the title bar and the tab strip, the
//! hosts home (local shells and saved servers in one place), the shortcut capture layer,
//! and the dialogs that replaced inline forms and side pages: connecting to a host,
//! quick connect, port forwarding and transfers. The settings page itself is
//! ["settings"](super::settings), one category and one item at a time.
//!
//! Primary workspaces (Hosts, AI Assistant, Runbook Notes, Settings) live on a slender
//! 48px left activity rail (`nav.rail`) that hides automatically in terminal sessions so
//! terminals keep 100% of the window's width. The top bar is a pure terminal tab strip
//! with window drag regions, ambient status indicators, command search, and platform
//! window buttons.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Div, FontWeight, KeyDownEvent, Pixels, SharedString, Stateful,
    Window, div, px,
};

use shellune_core::{SessionId, SessionState, SnippetId};
use shellune_ssh::{AgentForwardStatus, X11Status};

use super::proxy_form::StopKey;
use super::{ShelluneView, SnippetNote, brand_mark, files_focus_ring, host_avatar, may_reconnect};
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::files::FileSource;
use crate::app::icons::{self, Icon};
use crate::app::nav::{Destination, Platform};
mod commands;
use crate::app::snippets::{FilterKind as SnippetFilter, SnippetEditor, SnippetSaveError};
use crate::app::terminal;
use crate::app::terminal::SnippetOffer;
use crate::app::text_area::TextArea;
use crate::app::text_field::{TabStop, TextField};
use crate::app::theme::{self, ThemeChoice, Tone, palette, radius, spacing};
use crate::app::workspace::{AttentionKind, NotifyKind, SectionState};

#[cfg(test)]
thread_local! {
    /// The width the Markdown probe is drawn at with the labelled code toolbar of an
    /// AI reply, when a test asks for it.
    static LABELED_MARKDOWN_PROBE: std::cell::Cell<Option<f32>> =
        const { std::cell::Cell::new(None) };
}

/// Maximum height of the multi-line command editor before it scrolls, before zoom.
const SNIPPET_BODY_MAX_HEIGHT: f32 = 160.0;

/// The ring of the bar's colour around a notice badge, so the dot stands off the
/// control it marks; unscaled, like a border.
const NOTICE_BADGE_RIM: f32 = 1.5;

/// The edge of the app's mark at the start of the top bar, before zoom.
const BRAND_MARK_SIZE: f32 = 22.0;

/// The edge of a square icon button of the top bar, before zoom.
const BAR_ICON_SIZE: f32 = 30.0;

/// The height of the short rule between the pinned hosts tab and the session tabs, and
/// between two session tabs that are neither current.
pub(super) const TAB_RULE_HEIGHT: f32 = 16.0;

/// The padding a segmented control's floor reserves on each side: the track's own
/// padding and a pixel of rounding room.
const SEGMENTED_FLOOR_PADDING: f32 = 3.0;

/// The edge of the dot of a connection step still to come, before zoom.
const STEP_DOT_SIZE: f32 = 6.0;

/// The edge of the dot that pulses beside the connection step that is running.
const PULSE_DOT_SIZE: f32 = 8.0;

/// The widest the card of a connection in flight grows.
const CONNECTION_CARD_MAX_WIDTH: f32 = 600.0;

/// A tool of a host or session that opens over the page instead of being a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// Saved tunnels, for every host or one.
    Forwards,
    /// Uploads and downloads of every connection.
    Transfers,
    /// The saved shortcut commands, with the editor for one of them (R6).
    Snippets,
    /// Standalone Runbook notes manager (R1, R2, R3).
    Notes,
    /// Standalone Built-in AI Assistant dialog when no session is active (R1, R5).
    Ai,
}

/// One of the session's controls on the bar under its terminal, besides its menu (R3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarControl {
    /// Start the ended session again.
    Reconnect,
    /// Save a quick connection as a host.
    SaveHost,
    /// Close a session that ended for good.
    Close,
    /// The terminal/files switch.
    Files,
    /// The shared AI and notes panel.
    Sidebar,
    /// The monitor panel of an SSH session or a local terminal.
    Monitor,
}

/// The session's half of the bar, before it is handed to the bar that draws it.
pub(super) struct SessionBarParts {
    /// Where the session is.
    pub left: Div,
    /// One control for each [`BarControl`] of
    /// [`ShelluneView::session_bar_controls`], in that order.
    pub controls: Vec<AnyElement>,
    /// The session's menu and what follows it, which always stay on the bar.
    pub pinned: Vec<AnyElement>,
}

/// The logical width the top row needs, less the window buttons it draws, for every
/// part at its full size (R2, R9): the brand (or terminal workspace button), one session
/// tab at [`theme::Metrics::tab_min_width`], the list of every tab, the new-tab control,
/// a caption gap and the trailing tools. A narrower window draws the compact row
/// ([`ShelluneView::header_compact`]).
const HEADER_FULL_ROW: f32 = 380.0;

/// The logical blank lead of a compact top row before its first control, on platforms
/// whose window buttons do not sit there (R2, R9).
///
/// On Windows at 115% text the compact row's fixed parts - this lead, the hosts tab,
/// the list of every tab, the new-tab control, a pointer's width of caption, the page
/// tools and the three window buttons - have to leave a 430-wide window room for one
/// tab at [`theme::Metrics::tab_compact_min_width`]; the full row's
/// [`spacing::SNUG`] lead did not.
const COMPACT_ROW_LEAD: f32 = spacing::HAIRLINE;

/// The room the full top row needs on `platform` beyond [`HEADER_FULL_ROW`] (R2).
///
/// [`HEADER_FULL_ROW`] budgets the brand mark with its lead and trailing gap at the
/// row's left end. Windows adds the window buttons it draws at the right end; macOS
/// draws no brand mark there but keeps [`super::titlebar::traffic_light_room`] for the
/// system's buttons, which are wider than the mark and do not scale, so the difference
/// is added. Without it a macOS window just past the threshold drew the full row with
/// a strip narrower than one tab.
pub(super) fn platform_header_room(platform: Platform, metrics: theme::Metrics) -> Pixels {
    let buttons = super::titlebar::window_controls_width(platform);
    if platform != Platform::MacOs {
        return buttons;
    }
    let brand = metrics.scale(BRAND_MARK_SIZE) + metrics.space(spacing::SNUG + spacing::TIGHT);
    let lights = super::titlebar::traffic_light_room(metrics);
    buttons + (lights - brand).max(px(0.0))
}

/// Subtle right hairline opacity separating the left global activity rail from the
/// workspace secondary Chrome sidebar or inset sheet.
const RAIL_BORDER_ALPHA: f32 = 0.55;

/// The logical room one notice of the top row takes as an icon: a newer release, a
/// failed or conflicting sync, a run this window drives (R2, R9).
const NOTICE_ICON_ROOM: f32 = 30.0;

/// The logical room one notice of the top row takes at most as words, its gap
/// included: longer words end in an ellipsis, the whole sentence is in its tooltip.
const NOTICE_WORDS_ROOM: f32 = 200.0;

/// How the top row draws its notices (R2, R9).
///
/// The row's width is decided from the window's width, the text size and which notices
/// there are, never from a measured layout, so every form has a known width and the
/// current tab is never what gives way to a notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeForm {
    /// As words in a chip of at most [`NOTICE_WORDS_ROOM`].
    Words,
    /// As an icon of [`NOTICE_ICON_ROOM`] in the notice's tone, the words in its tooltip.
    Icon,
    /// Folded into a control the row already has - the settings button for a release
    /// or the sync, the task centre's entry for a run - as a mark in the notice's tone.
    /// A compact row has no room for anything more.
    Folded,
}

/// A notice of the top row drawn as an icon in its tone, the words in its tooltip.
pub(super) fn notice_icon(
    selector: &'static str,
    icon: Icon,
    tone: Tone,
    tooltip: String,
    metrics: theme::Metrics,
) -> Stateful<Div> {
    div()
        .id(selector)
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.scale(NOTICE_ICON_ROOM))
        .rounded(metrics.radius_medium())
        .bg(tone.chip_background())
        .cursor_pointer()
        .tooltip(components::tooltip(SharedString::from(tooltip)))
        .child(icons::icon(icon, metrics.icon_size(), tone.text()))
}

/// A notice of the top row drawn as words, never wider than [`NOTICE_WORDS_ROOM`].
pub(super) fn notice_words(
    selector: &'static str,
    label: impl Into<SharedString>,
    tone: Tone,
    metrics: theme::Metrics,
) -> Stateful<Div> {
    div()
        .id(selector)
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_none()
        .items_center()
        .max_w(metrics.scale(NOTICE_WORDS_ROOM - spacing::HAIRLINE))
        .mr(metrics.space(spacing::HAIRLINE))
        .cursor_pointer()
        .child(components::chip_within(label, tone, metrics))
}

/// The mark a control carries for a notice folded into it, in the notice's tone and
/// shape, with the notice's own selector over the whole control so a press on it is a
/// press on the control.
pub(super) fn notice_badge(tone: Tone, selector: &'static str, metrics: theme::Metrics) -> Div {
    div()
        .absolute()
        .inset_0()
        .debug_selector(move || selector.to_owned())
        .child(
            div()
                .absolute()
                .top(metrics.space(spacing::HALF))
                .right(metrics.space(spacing::HALF))
                .p(px(NOTICE_BADGE_RIM))
                .rounded_full()
                .bg(theme::swatch(palette::CHROME))
                .child(components::status_dot(tone, metrics)),
        )
}

/// The pieces of one centred dialog; the dialog itself is the shared
/// [`components::modal`].
pub(super) use crate::app::components::{ModalBehaviour, ModalContent};

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Top bar
    // -----------------------------------------------------------------------

    /// Whether the hosts home is what the content area shows.
    pub(super) fn home_is_shown(&self) -> bool {
        match self.workspace.destination() {
            Destination::Settings
            | Destination::Ai
            | Destination::Notes
            | Destination::Monitor
            | Destination::Batch
            | Destination::Logs => false,
            Destination::LocalShells => !self.shows_terminal(Destination::LocalShells),
            _ => true,
        }
    }

    /// Whether the page under the head is the hosts home itself - the page
    /// [`Self::destination_panel`] falls back to - rather than the settings, full-screen
    /// AI/Notes/Batch/Logs workspaces, or a terminal.
    pub(super) fn home_page_shown(&self) -> bool {
        let destination = self.workspace.destination();
        !matches!(
            destination,
            Destination::Settings
                | Destination::Ai
                | Destination::Notes
                | Destination::Monitor
                | Destination::Batch
                | Destination::Logs
        ) && !self.shows_terminal(destination)
    }

    /// The window's head: the tab strip and, in the same surface under it, what the
    /// current session is doing (R12).
    ///
    /// One band, not two. The tab carries the name, its own colour and its state dot;
    /// this row carries what changes while that tab stays the same - the target, a
    /// state that is not "connected", a bridge or a save that needs an answer - and the
    /// session's actions. Drawing the name again under the tabs is what made the old
    /// window spend two rows on one object.
    pub(super) fn session_header(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        // One hairline closes the head along its whole width; the current tab is a
        // raised pill inside the head and no longer reaches it (ADR-7). Over the hosts
        // home there is none: the head, the sidebar and the frame around the page's
        // card are one chrome surface there, and the card's own edge is the line.
        let destination = self.workspace.destination();
        let open_below = self.home_page_shown()
            || matches!(
                destination,
                Destination::Settings
                    | Destination::Ai
                    | Destination::Notes
                    | Destination::Monitor
                    | Destination::Batch
                    | Destination::Logs
            );
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .bg(theme::swatch(palette::CHROME))
            .debug_selector(|| "session.header".to_owned())
            .when(!open_below, |head| {
                head.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(px(components::HAIRLINE_WIDTH))
                        .bg(theme::swatch(palette::BORDER)),
                )
            })
            .child(self.top_bar(window, cx))
    }

    /// Whether the left global activity rail is shown in the current frame (R1, R2).
    pub(super) fn shows_activity_rail(&self) -> bool {
        self.workbench_left_effective_mode() == crate::app::workbench::WorkbenchLeftMode::Rail
    }

    /// The slender 48px left global activity rail rendered on `CHROME` in non-terminal
    /// workspaces (R1, R2).
    ///
    /// Top group holds global workspaces (`nav.hosts`, conditional `nav.local`,
    /// conditional `nav.ai`, conditional `nav.notes`, `topbar.batch`, `nav.logs`),
    /// separated by a subtle 1px divider from Home contextual sub-items (`Vault`,
    /// `Groups`, `Local shell`); bottom-pinned group holds conditional `topbar.vault`,
    /// `nav.settings`, and `workbench.sidebar.collapse` (expand toggle).
    pub(super) fn activity_rail(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let locale = self.workspace.locale();
        let ux = copy::ux();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let destination = self.workspace.destination();

        // Compact vertical rhythm on short viewports (such as 720x480 at 115% zoom)
        // so every rail control stays inside the window while honoring >=24px hit targets.
        let tight_rail = self.viewport_height < metrics.scale(560.0);
        let tight_size = metrics.scale(26.0).max(metrics.hit_target());
        let rail_gap = metrics.space(if tight_rail {
            spacing::HALF
        } else {
            spacing::HAIRLINE
        });
        let rail_btn = |icon: Icon, selected: bool| {
            components::activity_rail_button(icon, selected, metrics)
                .when(tight_rail, |btn| btn.size(tight_size))
        };

        let home_sub_active = self.home_is_shown()
            && matches!(
                self.hosts.section(),
                crate::app::hosts::HomeSection::Vault | crate::app::hosts::HomeSection::Group(_)
            );
        let hosts_selected = self.home_is_shown() && !home_sub_active;
        let hosts_count = self.book.hosts().len() + self.book.connections().len();
        let hosts_name = if hosts_count > 0 {
            format!("{} ({hosts_count})", strings.nav_hosts)
        } else {
            strings.nav_hosts.to_owned()
        };
        let hosts_tip = match crate::app::keymap::page_action(Destination::Hosts)
            .and_then(|spec| self.keymap.label(spec.id))
        {
            Some(shortcut) => format!("{hosts_name} \u{b7} {shortcut}"),
            None => hosts_name,
        };
        let hosts_slot = components::activity_rail_slot(
            hosts_selected,
            rail_btn(Icon::Server, hosts_selected)
                .id("nav.hosts")
                .debug_selector(|| "nav.hosts".to_owned())
                .tooltip(components::tooltip(SharedString::from(hosts_tip)))
                .on_click(cx.listener(|this, _event, window, cx| {
                    if matches!(
                        this.hosts.section(),
                        crate::app::hosts::HomeSection::Vault
                            | crate::app::hosts::HomeSection::Group(_)
                    ) {
                        this.show_home_section(crate::app::hosts::HomeSection::All, cx);
                    }
                    this.select(Destination::Hosts, window, cx);
                })),
            metrics,
        );

        let workspace_slot = (!self.workspace.layout().tabs().is_empty()).then(|| {
            let selected = self.shows_terminal(destination);
            let tip = match crate::app::keymap::page_action(Destination::LocalShells)
                .and_then(|spec| self.keymap.label(spec.id))
            {
                Some(shortcut) => format!("{} \u{b7} {shortcut}", wb.nav_workspace_label),
                None => wb.nav_workspace_label.to_owned(),
            };
            components::activity_rail_slot(
                selected,
                rail_btn(Icon::Terminal, selected)
                    .id("nav.local")
                    .debug_selector(|| "nav.local".to_owned())
                    .tooltip(components::tooltip(SharedString::from(tip)))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.select(Destination::LocalShells, window, cx);
                    })),
                metrics,
            )
        });

        let ai_slot = self.ai_enabled.then(|| {
            let ai_strings = copy::ai_for(locale);
            let selected = destination == Destination::Ai;
            let tip = match crate::app::keymap::page_action(Destination::Ai)
                .and_then(|spec| self.keymap.label(spec.id))
            {
                Some(shortcut) => format!("{} \u{b7} {shortcut}", ai_strings.panel_title),
                None => ai_strings.panel_title.to_owned(),
            };
            components::activity_rail_slot(
                selected,
                rail_btn(Icon::Sparkle, selected)
                    .id("nav.ai")
                    .debug_selector(|| "nav.ai".to_owned())
                    .tooltip(components::tooltip(SharedString::from(tip)))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.select(Destination::Ai, window, cx);
                    })),
                metrics,
            )
        });

        let notes_slot = self.notes_enabled.then(|| {
            let notes_strings = copy::notes_for(locale);
            let selected = destination == Destination::Notes;
            let count = self.notes.notes().len();
            let name = if count > 0 {
                format!("{} ({count})", notes_strings.title)
            } else {
                notes_strings.title.to_owned()
            };
            let tip = match crate::app::keymap::page_action(Destination::Notes)
                .and_then(|spec| self.keymap.label(spec.id))
            {
                Some(shortcut) => format!("{name} \u{b7} {shortcut}"),
                None => name,
            };
            components::activity_rail_slot(
                selected,
                rail_btn(Icon::File, selected)
                    .id("nav.notes")
                    .debug_selector(|| "nav.notes".to_owned())
                    .tooltip(components::tooltip(SharedString::from(tip)))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.select(Destination::Notes, window, cx);
                    })),
                metrics,
            )
        });

        let batch_selected = destination == Destination::Batch;
        let batch_folded = self
            .batch_notice()
            .filter(|_| self.topbar_notice_form() == NoticeForm::Folded);
        let batch_tip = match &batch_folded {
            Some((label, _)) => format!("{label} \u{b7} {}", ux.batch_run_background_hint),
            None => format!(
                "{} \u{b7} {}",
                ux.batch_center_open, ux.batch_center_open_hint
            ),
        };
        let batch_slot = components::activity_rail_slot(
            batch_selected,
            rail_btn(Icon::Layers, batch_selected)
                .id("topbar.batch")
                .debug_selector(|| "topbar.batch".to_owned())
                .tooltip(components::tooltip(SharedString::from(batch_tip)))
                .when_some(batch_folded.clone(), |btn, (_, tone)| {
                    btn.child(notice_badge(tone, "topbar.batch.active", metrics))
                })
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if batch_folded.is_some() && this.batch.show_active_run() {
                        this.enter_batch_destination(cx);
                    } else {
                        this.open_batch_library(cx);
                    }
                })),
            metrics,
        );

        let logs_selected = destination == Destination::Logs;
        let logs_slot = components::activity_rail_slot(
            logs_selected,
            rail_btn(Icon::TabList, logs_selected)
                .id("nav.logs")
                .debug_selector(|| "nav.logs".to_owned())
                .tooltip(components::tooltip(SharedString::from(wb.nav_logs_label)))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.open_session_logs(None, cx);
                })),
            metrics,
        );

        let vault_slot = self.security_topbar_lock_shown().then(|| {
            let (icon, tip, locked) = self.vault_control_parts();
            components::activity_rail_slot(
                false,
                rail_btn(icon, locked)
                    .id("topbar.vault")
                    .debug_selector(|| "topbar.vault".to_owned())
                    .tooltip(components::tooltip(SharedString::from(tip)))
                    .when(locked, |btn| {
                        btn.child(notice_badge(Tone::Warning, "topbar.vault.locked", metrics))
                    })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_vault_lock_control(cx);
                    })),
                metrics,
            )
        });

        let settings_selected = destination == Destination::Settings;
        let (settings_tip, sync, leads_to_update) = self.settings_control_parts();
        let leads_to_sync = sync.is_some();
        let settings_slot = components::activity_rail_slot(
            settings_selected,
            rail_btn(Icon::Settings, settings_selected)
                .id("nav.settings")
                .debug_selector(|| "nav.settings".to_owned())
                .tooltip(components::tooltip(SharedString::from(settings_tip)))
                .when_some(sync, |btn, (_, tone)| {
                    btn.child(notice_badge(tone, "topbar.sync", metrics))
                })
                .when(leads_to_update, |btn| {
                    let tone = sync.map_or(Tone::Accent, |(_, tone)| tone);
                    btn.child(notice_badge(tone, "topbar.update", metrics))
                })
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.activate_settings_control(leads_to_sync, leads_to_update, window, cx);
                })),
            metrics,
        );

        let expand_slot = (!self.is_fullscreen_tool_destination()).then(|| {
            let tip = match self.keymap.label("sidebar.toggle") {
                Some(shortcut) => format!("{} ({shortcut})", wb.sidebar_expand),
                None => wb.sidebar_expand.to_owned(),
            };
            components::activity_rail_slot(
                false,
                rail_btn(Icon::ChevronRight, false)
                    .id("workbench.sidebar.collapse")
                    .debug_selector(|| "workbench.sidebar.collapse".to_owned())
                    .tooltip(components::tooltip(SharedString::from(tip)))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_workbench_left(cx);
                    })),
                metrics,
            )
        });

        let home_divider = self.home_is_shown().then(|| {
            div()
                .flex_none()
                .w(metrics.scale(components::RAIL_DIVIDER_WIDTH))
                .h(px(components::HAIRLINE_WIDTH))
                .my(metrics.space(spacing::HALF))
                .bg(theme::swatch(palette::BORDER))
                .debug_selector(|| "nav.rail.home_divider".to_owned())
        });

        let home_vault_slot = self.home_is_shown().then(|| {
            let security = copy::security_for(locale);
            let vault_chosen = self.hosts.section() == crate::app::hosts::HomeSection::Vault;
            let vault_locked = self.vault_locked();
            let vault_icon = if vault_locked { Icon::Lock } else { Icon::Key };
            let vault_focus = self.sidebar_place_focus[3].clone();
            let vault_focus_click = vault_focus.clone();
            let vault_tip = if vault_locked {
                format!(
                    "{} · {}",
                    security.vault_nav_title, security.vault_locked_badge
                )
            } else {
                format!(
                    "{} ({})",
                    security.vault_nav_title,
                    self.security_record_count()
                )
            };
            components::activity_rail_slot(
                vault_chosen,
                rail_btn(vault_icon, vault_chosen)
                    .id("hosts.view.vault")
                    .debug_selector(|| "hosts.view.vault".to_owned())
                    .track_focus(&vault_focus)
                    .tooltip(components::tooltip(SharedString::from(vault_tip)))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.sidebar_keyboard_focus = false;
                        window.focus(&vault_focus_click);
                        this.show_home_section(crate::app::hosts::HomeSection::Vault, cx);
                    })),
                metrics,
            )
        });

        let home_groups_slot = self.home_is_shown().then(|| {
            let chosen = matches!(
                self.hosts.section(),
                crate::app::hosts::HomeSection::Group(_)
            );
            let groups_focus = self.sidebar_groups_focus.clone();
            let groups_focus_click = groups_focus.clone();
            components::activity_rail_slot(
                chosen,
                rail_btn(Icon::Folder, chosen)
                    .id("home.sidebar.groups")
                    .debug_selector(|| "home.sidebar.groups".to_owned())
                    .track_focus(&groups_focus)
                    .tooltip(components::tooltip(ux.hosts_groups_title))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.sidebar_keyboard_focus = false;
                        window.focus(&groups_focus_click);
                        this.set_workbench_left_mode(
                            crate::app::workbench::WorkbenchLeftMode::Expanded,
                            cx,
                        );
                    })),
                metrics,
            )
        });

        let home_local_slot = self.home_is_shown().then(|| {
            let local_open = self.shell_menu_open && self.shell_menu_home;
            let anchor = self.home_local_anchor.clone();
            let local_focus = self.sidebar_place_focus[4].clone();
            let local_focus_click = local_focus.clone();
            components::activity_rail_slot(
                local_open,
                rail_btn(Icon::Terminal, local_open)
                    .id("home.local")
                    .debug_selector(|| "home.local".to_owned())
                    .track_focus(&local_focus)
                    .when(!local_open, |btn| {
                        btn.tooltip(components::tooltip(ux.home_local_button))
                    })
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.sidebar_keyboard_focus = false;
                        window.focus(&local_focus_click);
                        this.home_menu = None;
                        this.toggle_home_local_menu(cx);
                    }))
                    .child(
                        gpui::canvas(
                            move |bounds, _window, _cx| anchor.set(bounds),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    ),
                metrics,
            )
        });

        let top_group = div()
            .flex()
            .flex_col()
            .items_center()
            .w_full()
            .gap(rail_gap)
            .child(hosts_slot)
            .children(workspace_slot)
            .children(ai_slot)
            .children(notes_slot)
            .child(batch_slot)
            .child(logs_slot)
            .children(home_divider)
            .children(home_vault_slot)
            .children(home_groups_slot)
            .children(home_local_slot);

        let bottom_group = div()
            .mt_auto()
            .flex()
            .flex_col()
            .items_center()
            .w_full()
            .gap(rail_gap)
            .child(
                div()
                    .flex_none()
                    .w(metrics.scale(components::RAIL_DIVIDER_WIDTH))
                    .h(px(components::HAIRLINE_WIDTH))
                    .mb(metrics.space(spacing::HALF))
                    .bg(theme::swatch(palette::BORDER)),
            )
            .children(vault_slot)
            .child(settings_slot)
            .children(expand_slot);

        div()
            .flex()
            .flex_col()
            .flex_1()
            .w(metrics.scale(components::ACTIVITY_RAIL_WIDTH))
            .h_full()
            .min_h_0()
            .py(metrics.space(if tight_rail {
                spacing::HALF
            } else {
                spacing::TIGHT
            }))
            .bg(theme::swatch(palette::CHROME))
            .border_r_1()
            .border_color(theme::faded(
                theme::swatch(palette::BORDER),
                RAIL_BORDER_ALPHA,
            ))
            .debug_selector(|| "nav.rail".to_owned())
            .child(top_group)
            .child(bottom_group)
    }

    /// The top row: brand (aligned to the left activity rail in workspace views), a single
    /// workspace-return button in terminal views, the terminal tabs, an explicit empty-state
    /// `+ New terminal` trigger (or `+` beside open tabs), the blank caption that drags the
    /// window, active status notices, trailing tools and (on Windows) the window buttons.
    ///
    /// It draws no surface of its own: it is the first row of the session header, which
    /// owns the band's background and its one bottom edge (R2, R12).
    pub(super) fn top_bar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let platform = Platform::current();
        let height = metrics.header_height();
        let compact = self.header_compact();
        let shows_rail = self.shows_activity_rail();

        let brand = if platform == Platform::MacOs {
            self.drag_area("brand.drag")
                .flex()
                .flex_none()
                .items_center()
                .h(height)
                .pl(super::titlebar::traffic_light_room(metrics))
        } else if shows_rail {
            self.drag_area("brand.drag")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(height)
                .w(metrics.scale(components::ACTIVITY_RAIL_WIDTH))
                .when(!compact, |row| {
                    row.child(brand_mark(metrics.scale(BRAND_MARK_SIZE), metrics))
                })
        } else {
            self.drag_area("brand.drag")
                .flex()
                .flex_none()
                .items_center()
                .h(height)
                // A compact row keeps a narrow blank lead, which still drags the window,
                // and gives the mark's room and the rest of the lead to the current tab
                // (R2, R9): see [`COMPACT_ROW_LEAD`].
                .pl(metrics.space(if compact {
                    COMPACT_ROW_LEAD
                } else {
                    spacing::SNUG
                }))
                .when(!compact, |row| {
                    row.pr(metrics.space(spacing::TIGHT))
                        .child(brand_mark(metrics.scale(BRAND_MARK_SIZE), metrics))
                })
        };

        // In workspace views on Windows/Linux, align the first tab / "+ New terminal"
        // trigger cleanly with the secondary sidebar's 8px left margin right of the rail.
        let rail_lead_spacer = (shows_rail && platform != Platform::MacOs && !compact)
            .then(|| div().flex_none().w(metrics.space(spacing::TIGHT)));

        let sidebar_hosts_nav = matches!(
            self.workbench_left_effective_mode(),
            crate::app::workbench::WorkbenchLeftMode::Expanded
                | crate::app::workbench::WorkbenchLeftMode::Rail
        );
        let sidebar_shows_nav = sidebar_hosts_nav || self.workbench_left_overlay_drawn();

        // In terminal views offer a quick toggle for the unified left workbench sidebar
        // (Quick Host Tree) plus a concise workspace-return button when the sidebar is
        // not already rendering `nav.hosts` (avoiding duplicate `nav.hosts` IDs, R2).
        let is_terminal_view = self.shows_terminal(self.workspace.destination());
        let has_tabs = !self.workspace.layout().tabs().is_empty();
        let workspace_return = is_terminal_view.then(|| {
            let shortcut = crate::app::keymap::page_action(Destination::Hosts)
                .and_then(|spec| self.keymap.label(spec.id));
            let tooltip = match shortcut {
                Some(shortcut) => format!("{} \u{b7} {shortcut}", ux.workspace_return),
                None => ux.workspace_return.to_owned(),
            };
            div()
                .flex()
                .items_center()
                .flex_none()
                .gap(metrics.space(spacing::HALF))
                .h(height)
                .child(self.workbench_sidebar_topbar_button(cx))
                .when(!sidebar_shows_nav, |row| {
                    row.child(
                        self.bar_icon("nav.hosts", Icon::Server, tooltip, false)
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.select(Destination::Hosts, window, cx);
                            })),
                    )
                })
                .when(has_tabs && !compact, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .mx(metrics.space(spacing::HALF))
                            .w(px(components::HAIRLINE_WIDTH))
                            .h(metrics.scale(TAB_RULE_HEIGHT))
                            .bg(theme::swatch(palette::BORDER))
                            .debug_selector(|| "nav.hosts.rule".to_owned()),
                    )
                })
        });

        let tabs = div()
            .flex()
            .items_center()
            .flex_initial()
            .min_w_0()
            .h(height)
            .overflow_hidden()
            .when(has_tabs, |row| row.child(self.tab_strip(window, cx)));

        let controls = self.window_controls(window, cx);
        // The page tools keep a margin from the window's edge; the window buttons that
        // follow them on Windows are their own margin, and a compact row gives that
        // room to the current tab instead (R2, R9).
        let trailing_margin = !(compact && controls.is_some());
        let trailing = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .when(trailing_margin, |row| {
                row.pr(metrics.space(spacing::HAIRLINE))
            })
            .when(
                !sidebar_hosts_nav && !compact && self.can_focus_mode(),
                |row| {
                    let tooltip = match self.keymap.label("view.focus") {
                        Some(shortcut) => format!("{} ({shortcut})", ux.focus_mode_enter),
                        None => ux.focus_mode_enter.to_owned(),
                    };
                    row.child(
                        self.bar_icon("view.focus", Icon::Focus, tooltip, self.focus_mode)
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.toggle_focus_mode(window, cx);
                            })),
                    )
                },
            )
            .child(self.palette_control(cx))
            .when(!sidebar_shows_nav, |row| {
                row.child(self.settings_button(cx))
            });

        div()
            .flex()
            .flex_none()
            .items_center()
            .h(height)
            .w_full()
            .debug_selector(|| "topbar".to_owned())
            .child(brand)
            .children(rail_lead_spacer)
            .children(workspace_return)
            .child(tabs)
            // Beside the strip rather than inside it: the strip clips what does not
            // fit, and the list of every tab has to stay reachable when it does (R2).
            .children(self.tab_list_control(cx))
            .child(self.new_tab_control(cx))
            .child(
                self.drag_area("header.drag")
                    .flex_1()
                    .h_full()
                    // A compact row keeps a pointer's width of caption, unscaled: the
                    // pointer does not grow with the text (R9).
                    .min_w(if compact {
                        px(theme::HIT_TARGET)
                    } else {
                        metrics.scale(theme::HIT_TARGET)
                    }),
            )
            // Active SFTP/SCP transfer progress, overwrite prompt, paused or failure pill (R9).
            .children(self.transfer_topbar_pill(cx))
            // Active background batch run indicator (saved library entry lives in nav.rail).
            .children(self.batch_topbar_control(cx))
            // A failed sync or a conflict waiting for an answer is said here, on every
            // page, and a press opens the sync settings (R8, R10).
            .children(self.sync_topbar_marker(cx))
            // A newer release is said here on every page, and a press opens its card
            // in the settings (R2).
            .children(self.update_topbar_chip(cx))
            // Ambient local MCP Server status pill (hidden when stopped & healthy, R7).
            .children(self.mcp_topbar_indicator(cx))
            .child(trailing)
            .children(controls)
    }

    /// What the session in front says about itself and what can be done to it, as the
    /// two halves of the bar under the terminal (R12).
    ///
    /// The head above is the tabs and the application's own buttons, the same for a
    /// local shell and a server; the session lives at the bottom, beside the terminal
    /// tools, as in an editor's status line. The left half is where it is - the
    /// target, and the state when it is news; the right half is what it does - the
    /// reconnect, the save or the close that is waiting, files, the AI/Notes sidebar
    /// toggle, the monitor toggle, and the menu (ADR-1). A Close shows here
    /// only once the session ended for good; otherwise the tab closes the session.
    pub(super) fn session_bar_parts(&self, cx: &mut Context<Self>) -> Option<SessionBarParts> {
        let id = self.bar_session()?;
        let session = self.workspace.session(id)?;
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        // One projection answers what this session is doing; the bar draws it and does
        // not decide any of it again (R17).
        let status = crate::app::workspace::SessionStatus::of(session);
        let live = status.phase().is_live();
        let target = self.target_of(session);
        let state_label = status.headline(self.workspace.locale());
        let tone = status.tone();
        let can_reconnect = may_reconnect(session);
        // Files are an SSH capability: the entry exists only for a session whose
        // protocol has one, so a desktop or serial session has nothing to hide (R18).
        let browsable =
            self.allows(id, shellune_core::Capability::Files) && self.files.can_browse(id);
        let files_open = self.files.is_open(id);
        let unsaved = self.unsaved.iter().any(|(session, _)| *session == id);
        // While the connection card or an active failure/reconnecting banner is on screen,
        // that surface is the single place stating the status and next action; the bar
        // avoids duplicating the status chip or repeating Reconnect/Close until dismissed (R5).
        let card = self.connection_inline();
        let banner_shown = self.banner_shown(id, cx);
        // "The session is over" is the projection's answer, not a second match on the
        // state here: a fresh variant must not turn into a silently different page.
        let ended = status.phase().is_over();
        let can_reconnect = can_reconnect && !card && !banner_shown;

        let left = div()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .min_w_0()
            .overflow_hidden()
            .debug_selector(|| "session.context".to_owned())
            .child({
                let (label, _, word) =
                    super::overlays::kind_badge_parts(super::PaneKind::of(session.kind()), strings);
                let tip = format!("{label} · {state_label} · {target}");
                div()
                    .id("session.status")
                    .debug_selector(|| "session.status".to_owned())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::HALF))
                    .cursor_pointer()
                    // The same height and corner as every other control on the bar (R5).
                    .rounded(metrics.radius_medium())
                    .px(metrics.space(spacing::HALF))
                    .h(metrics.hit_target())
                    .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                    .tooltip(components::tooltip(SharedString::from(tip)))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.security_popover_open = !view.security_popover_open;
                        cx.notify();
                    }))
                    .child(components::status_dot(tone, metrics))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .debug_selector(move || format!("session.kind.{word}"))
                            .child(label),
                    )
                    .child(icons::icon(
                        Icon::ChevronUp,
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_MUTED),
                    ))
            })
            .child(
                self.copyable_text(
                    "session.target",
                    target,
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY)),
                    cx,
                ),
            )
            // A Telnet session that is not carried through SSH says so for as long as
            // it is on screen, whatever its state (R6).
            .children(self.telnet_unencrypted_chip(session))
            .when(!live && !banner_shown, |row| {
                if self.security_verifying_for_desktop(id) {
                    let security = copy::security_for(self.workspace.locale());
                    row.child(
                        components::chip(
                            SharedString::from(security.lock_state_verifying),
                            Tone::Warning,
                            metrics,
                        )
                        .debug_selector(|| "session.verifying".to_owned()),
                    )
                } else {
                    row.child(components::chip(state_label, tone, metrics))
                }
            })
            // "X11 off" is the default and says nothing; only a bridge that is up,
            // coming up or failed is worth a chip.
            .when_some(
                self.x11
                    .get(&id)
                    .filter(|status| !matches!(status, X11Status::Off))
                    .cloned(),
                |row, status| row.child(self.x11_chip(&status, metrics)),
            )
            .when_some(
                self.agent_forward
                    .get(&id)
                    .filter(|status| !matches!(status, AgentForwardStatus::Off))
                    .cloned(),
                |row, status| row.child(self.agent_forward_chip(&status, metrics)),
            )
            .when_some(
                self.negotiated_security_chip(id, metrics, cx),
                |row, chip| row.child(chip),
            )
            .when(unsaved, |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(strings.quick_unsaved_note),
                )
            });

        let files_button = browsable.then(|| {
            let back = files_open && !self.files_docked();
            let key = if files_open {
                "files.close"
            } else {
                "session.files"
            };
            let label = if back {
                ux.settings_terminal
            } else {
                strings.files_open
            };
            let tip = if files_open {
                ux.settings_terminal
            } else {
                strings.files_open
            };
            let icon = if back { Icon::Terminal } else { Icon::Folder };
            components::icon_label_button_sized(
                icon,
                label,
                Variant::Ghost,
                components::ButtonSize::Compact,
                metrics,
            )
            .id(key)
            .debug_selector(move || key.to_owned())
            .h(metrics.hit_target())
            .flex_none()
            .when(files_open, |button| {
                button.bg(theme::swatch(palette::SURFACE_SELECTED))
            })
            .tooltip(components::tooltip(tip))
            .track_focus(&self.files_close_focus)
            .focus(files_focus_ring)
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if view.files.is_open(id)
                    && view.files_key(id, FileSource::Remote, event, window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(move |view, _, window, cx| {
                view.toggle_files(id, cx);
                if files_open {
                    view.reclaim_focus(window, cx);
                }
            }))
        });

        // The right half is a list of separate controls rather than one row: the bar
        // under a terminal lays them out itself, so in a pane too narrow for all of them a
        // control that does not fit is left out whole instead of being cut through (R3).
        // The menu is apart from them and always stays: it offers what was left out.
        let kinds = self.session_bar_controls(id, cx);
        debug_assert_eq!(
            kinds.contains(&BarControl::Reconnect),
            can_reconnect,
            "the bar's controls and its reconnect agree"
        );
        let mut right: Vec<AnyElement> = Vec::new();
        if can_reconnect {
            // The card over the terminal names the step in words; the bar's entry is the
            // icon and its tooltip, a control the size of its neighbours, so it is still
            // whole in a split pane at 200% where a labelled button was cut through.
            let tooltip = match self.keymap.label("session.reconnect") {
                Some(shortcut) => format!("{} ({shortcut})", strings.session_reconnect),
                None => strings.session_reconnect.to_owned(),
            };
            right.push(
                self.bar_icon("session.reconnect", Icon::Refresh, tooltip, false)
                    .size(metrics.hit_target())
                    .flex_none()
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.reconnect_session(id, cx);
                    }))
                    .into_any_element(),
            );
        }
        if unsaved {
            right.push(
                self.icon_text_button(
                    SharedString::from("session.save_host"),
                    Icon::Server,
                    strings.quick_save_host,
                    Variant::Primary,
                    cx,
                    move |view, cx| view.save_quick_host(id, cx),
                )
                .h(metrics.hit_target())
                .text_size(metrics.caption_size())
                .into_any_element(),
            );
        }
        // A session that ended for good has one thing left to do; when the banner already
        // presents Close, avoid duplicating it in the bar until the banner is dismissed.
        if ended && !can_reconnect && !unsaved && !card && !banner_shown {
            right.push(
                self.icon_text_button(
                    SharedString::from("session.close"),
                    Icon::Close,
                    strings.session_close,
                    Variant::Secondary,
                    cx,
                    move |view, cx| view.request_close_session(id, cx),
                )
                .h(metrics.hit_target())
                .text_size(metrics.caption_size())
                .into_any_element(),
            );
        }
        if let Some(button) = files_button {
            right.push(button.into_any_element());
        }
        if kinds.contains(&BarControl::Sidebar) {
            let (label, icon) = self.session_sidebar_label();
            let pending = self.sidebar_approval().is_some();
            let active = self.right_dock_tool_drawn(crate::app::workbench::DockTool::Ai)
                || self.right_dock_tool_drawn(crate::app::workbench::DockTool::Notes);
            right.push(
                self.bar_icon("session.sidebar", icon, label.to_owned(), active)
                    .size(metrics.hit_target())
                    .flex_none()
                    .relative()
                    .when(pending, |button| {
                        button.child(notice_badge(
                            Tone::Warning,
                            "session.sidebar.pending",
                            metrics,
                        ))
                    })
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_session_sidebar(cx)))
                    .into_any_element(),
            );
        }
        if kinds.contains(&BarControl::Monitor) {
            let monitor = copy::monitor_ux::monitor_ux_for(self.workspace.locale());
            let tooltip = match self.keymap.label("monitor.toggle_panel") {
                Some(shortcut) => format!("{} ({shortcut})", monitor.panel_title),
                None => monitor.panel_title.to_owned(),
            };
            right.push(
                self.bar_icon(
                    "session.monitor",
                    Icon::Monitor,
                    tooltip,
                    self.monitor_side_panel_drawn(),
                )
                .size(metrics.hit_target())
                .flex_none()
                .on_click(cx.listener(move |view, _event, window, cx| {
                    view.toggle_session_monitor(id, window, cx);
                }))
                .into_any_element(),
            );
        }
        debug_assert_eq!(
            right.len(),
            kinds.len(),
            "one control is drawn for each the session's menu may stand in for"
        );
        let hidden = self.session_bar_hidden(id, cx).len();
        let more_tooltip = if hidden > 0 {
            format!("{} (+{hidden})", strings.session_more)
        } else {
            strings.session_more.to_owned()
        };
        let mut pinned: Vec<AnyElement> = Vec::new();
        pinned.push(
            self.bar_icon(
                "session.more",
                Icon::More,
                more_tooltip,
                self.session_more.is_some(),
            )
            .size(metrics.hit_target())
            .flex_none()
            // Opened on the press, like the tab menu, so the terminal keeps the
            // keyboard and Escape is still answered (R5).
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.open_session_more(id, event.position, window, cx);
                }),
            )
            .into_any_element(),
        );
        Some(SessionBarParts {
            left,
            controls: right,
            pinned,
        })
    }

    /// The name and icon of the bar's sidebar toggle, which opens AI and Notes only;
    /// Monitor has its own toggle beside it (ADR-1).
    pub(super) fn session_sidebar_label(&self) -> (&'static str, Icon) {
        let locale = self.workspace.locale();
        match (self.ai_enabled, self.notes_enabled) {
            (true, true) => (
                copy::shared_for(locale).side_panel_ai_and_notes,
                Icon::Sidebar,
            ),
            (true, false) => (copy::ai_for(locale).panel_title, Icon::Sparkle),
            (false, _) => (copy::notes_for(locale).title, Icon::File),
        }
    }

    fn sidebar_approval(&self) -> Option<String> {
        if !self.ai_enabled || self.ai_panel.streams.is_empty() {
            return None;
        }
        let scope = self.ai_scope_key();
        let current = self.ai_conversation_id();
        self.ai_panel
            .streams
            .iter()
            .filter(|(_, stream)| stream.scope == scope && stream.current_approval.is_some())
            .map(|(id, _)| id)
            .min_by_key(|id| (*id != &current, *id))
            .cloned()
    }

    /// The bar's sidebar toggle: closes AI or Notes when one is shown, otherwise opens
    /// the one last used without displacing Monitor or SFTP (R3).
    pub(super) fn toggle_session_sidebar(&mut self, cx: &mut Context<Self>) {
        use super::SessionSidePanel::{Ai, Notes};
        use crate::app::workbench::DockTool;
        if let Some(id) = self.sidebar_approval()
            && (!self.side_panel_tab_drawn(Ai) || id != self.ai_conversation_id())
        {
            self.ai_select_thread(id, cx);
            self.open_ai_panel(cx);
            return;
        }
        if self.right_dock.contains(DockTool::Ai) && self.side_panel_tab_drawn(Ai) {
            self.last_side_panel = Ai;
            self.close_right_dock_tool(DockTool::Ai, cx);
        } else if self.right_dock.contains(DockTool::Notes) && self.side_panel_tab_drawn(Notes) {
            self.last_side_panel = Notes;
            self.close_right_dock_tool(DockTool::Notes, cx);
        } else if self.notes_enabled && (!self.ai_enabled || self.last_side_panel == Notes) {
            self.toggle_notes_side_panel(cx);
        } else if self.ai_enabled {
            self.toggle_ai_side_panel(cx);
        }
    }

    /// Opens or closes the monitor of session `id`, from the bar or, when the bar has no
    /// room for it, from the session's menu.
    pub(super) fn toggle_session_monitor(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active == Some(id) {
            self.toggle_side_panel_tab(super::SessionSidePanel::Monitor, cx);
        } else {
            let _ = self.workspace.layout_mut().focus_session(id);
            self.activate_in(id, window, cx);
            if self.active == Some(id) {
                self.open_monitor_panel(cx);
            }
        }
    }

    /// The session the bar under the terminal speaks for.
    pub(super) fn bar_session(&self) -> Option<SessionId> {
        if self.workspace.layout().active_tab().is_some() {
            self.workspace.layout().active_session()
        } else {
            self.active
        }
    }

    /// Which controls the bar draws for session `id`, in the order it draws them,
    /// besides its menu (R3).
    ///
    /// The bar and the session's menu both read this list: a control that a narrow bar
    /// has no room for is offered in the menu instead (R9).
    pub(super) fn session_bar_controls(&self, id: SessionId, cx: &App) -> Vec<BarControl> {
        let Some(session) = self.workspace.session(id) else {
            return Vec::new();
        };
        let status = crate::app::workspace::SessionStatus::of(session);
        let card = self.connection_inline();
        let banner_shown = self.banner_shown(id, cx);
        let can_reconnect = may_reconnect(session) && !card && !banner_shown;
        let unsaved = self.unsaved.iter().any(|(session, _)| *session == id);
        let ended = status.phase().is_over();
        let browsable =
            self.allows(id, shellune_core::Capability::Files) && self.files.can_browse(id);
        let mut controls = Vec::new();
        if can_reconnect {
            controls.push(BarControl::Reconnect);
        }
        if unsaved {
            controls.push(BarControl::SaveHost);
        }
        if ended && !can_reconnect && !unsaved && !card && !banner_shown {
            controls.push(BarControl::Close);
        }
        if browsable {
            controls.push(BarControl::Files);
        }
        // The last ones give way first on a narrow bar: Monitor, AI/Notes, then files.
        if self.ai_enabled || self.notes_enabled {
            controls.push(BarControl::Sidebar);
        }
        if self.monitor_available_for(id) {
            controls.push(BarControl::Monitor);
        }
        controls
    }

    /// The controls of session `id` that the bar under its terminal had no room for at
    /// its last layout, which the session's menu offers instead (R3, R9).
    pub(super) fn session_bar_hidden(&self, id: SessionId, cx: &App) -> Vec<BarControl> {
        if self.bar_session() != Some(id) {
            return Vec::new();
        }
        let hidden = self.unified_bar_hidden.get();
        if hidden == 0 {
            return Vec::new();
        }
        let controls = self.session_bar_controls(id, cx);
        let first = controls.len().saturating_sub(hidden);
        controls[first..].to_vec()
    }

    /// The selectors of the bar controls of session `id` that its bar had no room for,
    /// for a test.
    #[cfg(test)]
    pub fn session_bar_hidden_for_test(&self, id: SessionId, cx: &App) -> Vec<&'static str> {
        self.session_bar_hidden(id, cx)
            .into_iter()
            .map(|control| match control {
                BarControl::Reconnect => "session.reconnect",
                BarControl::SaveHost => "session.save_host",
                BarControl::Close => "session.close",
                BarControl::Files => "session.files",
                BarControl::Sidebar => "session.sidebar",
                BarControl::Monitor => "session.monitor",
            })
            .collect()
    }

    /// The session bar on its own, for when no terminal is on screen to carry it: the
    /// file view, or a session that has no terminal (yet).
    pub(super) fn standalone_session_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.focus_mode {
            return None;
        }
        let SessionBarParts {
            left,
            controls,
            pinned,
        } = self.session_bar_parts(cx)?;
        let metrics = self.metrics();
        Some(
            // The same frame as the bar under a terminal (R5).
            terminal::session_bar_style(div(), metrics)
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(metrics.space(spacing::TIGHT))
                .debug_selector(|| "session.bar".to_owned())
                .child(left.flex_1())
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.space(spacing::HALF))
                        .children(controls)
                        .children(pinned),
                ),
        )
    }

    /// Whether the top row is too narrow for every part at its full size, so it draws
    /// the compact form (R2, R9).
    ///
    /// That is 200% text in a small window: the brand, the hosts tab's word and count,
    /// a session tab of the strip's minimum width, the strip's controls, a caption gap,
    /// the page tools and the window buttons need more than the window has. The
    /// compact row drops the brand mark and the new-tab chevron (its shells are in the
    /// palette and on the hosts home's own menu), shows the hosts tab as its icon, the
    /// page tools at the pointer target's size, and only the current session tab; the
    /// list of every tab beside the strip reaches the rest; the notices the full row
    /// would draw beside the page tools are folded into its controls
    /// ([`NoticeForm::Folded`]). It is decided from the window's width, the text size
    /// and which notices there are, never from a measured layout, so the row cannot flip
    /// between its two forms from one frame to the next.
    pub(super) fn header_compact(&self) -> bool {
        let metrics = self.metrics();
        // Each notice the full row would draw takes at least an icon's room beside the
        // parts above; without that room the row folds them into its controls instead
        // of letting the current tab give way (R2).
        let notices = (self.topbar_notice_count() + usize::from(self.mcp_topbar_visible())) as f32;
        self.viewport_width
            < metrics.scale(HEADER_FULL_ROW + NOTICE_ICON_ROOM * notices)
                + platform_header_room(Platform::current(), metrics)
    }

    /// How many notices the top row has to show: active/pending transfers, a newer release,
    /// a failed or conflicting sync, a run this window drives (R2, R9).
    fn topbar_notice_count(&self) -> usize {
        usize::from(self.transfer_notice().is_some())
            + usize::from(self.update_notice().is_some())
            + usize::from(self.sync_notice().is_some())
            + usize::from(self.batch_notice().is_some())
    }

    /// Ambient SFTP transfer summary for the topbar pill, aggregated across all open windows (R5, R9).
    pub(super) fn transfer_notice(&self) -> Option<(String, Tone)> {
        let summary = crate::app::hub::AppHub::aggregated_transfer_summary(
            &self.hub_transfers,
            self.window_id,
            self.transfers.summary(),
        );
        if !summary.visible() {
            return None;
        }
        let zh = self.workspace.locale() == copy::Locale::Chinese;
        if summary.awaiting_overwrite > 0 {
            let label = if zh {
                format!("待确认覆盖 ({})", summary.awaiting_overwrite)
            } else {
                format!("Overwrite ({})", summary.awaiting_overwrite)
            };
            return Some((label, Tone::Warning));
        }
        if summary.running > 0 {
            let label = match summary.percent() {
                Some(pct) => {
                    if zh {
                        format!("传输 {} · {pct}%", summary.running)
                    } else {
                        format!("Transfers {} · {pct}%", summary.running)
                    }
                }
                None => {
                    if zh {
                        format!("传输 {}", summary.running)
                    } else {
                        format!("Transfers {}", summary.running)
                    }
                }
            };
            return Some((label, Tone::Accent));
        }
        if summary.paused > 0 {
            let label = if zh {
                format!("已暂停 ({})", summary.paused)
            } else {
                format!("Paused ({})", summary.paused)
            };
            return Some((label, Tone::Warning));
        }
        let label = if zh {
            format!("传输失败 ({})", summary.failed)
        } else {
            format!("Transfer failed ({})", summary.failed)
        };
        Some((label, Tone::Danger))
    }

    /// Responsive topbar pill surfacing active/paused/prompted/failed transfers (R2, R9).
    ///
    /// In `NoticeForm::Folded` keeps a compact hit-target indicator carrying a folded
    /// `notice_badge` so active or failed transfers never disappear silently on narrow windows.
    pub(super) fn transfer_topbar_pill(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let (label, tone) = self.transfer_notice()?;
        let form = self.topbar_notice_form();
        let metrics = self.metrics();
        let pill = match form {
            NoticeForm::Words => div()
                .id("topbar.transfers")
                .debug_selector(|| "topbar.transfers".to_owned())
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .h(metrics.compact_control_height())
                .px(metrics.space(spacing::TIGHT))
                .mr(metrics.space(spacing::HAIRLINE))
                .rounded_full()
                .bg(theme::swatch(tone.tint()))
                .border_1()
                .border_color(theme::faded(tone.text(), 0.3))
                .text_size(metrics.caption_size())
                .text_color(tone.text())
                .cursor_pointer()
                .tooltip(components::tooltip(SharedString::from(label.clone())))
                .child(icons::icon(
                    Icon::Upload,
                    metrics.small_icon_size(),
                    tone.text(),
                ))
                .child(SharedString::from(label)),
            NoticeForm::Icon | NoticeForm::Folded => {
                let badge_selector = if form == NoticeForm::Folded {
                    "topbar.transfers.folded"
                } else {
                    "topbar.transfers.dot"
                };
                div()
                    .id("topbar.transfers")
                    .debug_selector(|| "topbar.transfers".to_owned())
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(metrics.hit_target())
                    .mr(metrics.space(spacing::HAIRLINE))
                    .rounded(metrics.radius_medium())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                    .tooltip(components::tooltip(SharedString::from(label)))
                    .child(icons::icon(
                        Icon::Upload,
                        metrics.small_icon_size(),
                        tone.text(),
                    ))
                    .child(notice_badge(tone, badge_selector, metrics))
            }
        };
        Some(pill.on_click(cx.listener(|this, _event, _window, cx| {
            this.open_transfers_from_topbar_pill(cx);
        })))
    }

    /// Opens the Transfers center when the topbar transfer pill is clicked (R5, R9).
    ///
    /// Compares this window's transfer priority against the highest-priority open sibling
    /// (`awaiting_overwrite > running > paused > failed`, deterministic tie-break by
    /// `WindowId`). If an open sibling has a strictly higher priority than this window
    /// (including when this window has no visible transfers, or only a lingering failed
    /// transfer while a sibling awaits overwrite), activates/unminimizes that sibling and
    /// opens `Tool::Transfers` there; otherwise opens `Tool::Transfers` locally.
    fn open_transfers_from_topbar_pill(&mut self, cx: &mut Context<Self>) {
        let local_priority =
            crate::app::hub::AppHub::transfer_summary_priority(self.transfers.summary())
                .unwrap_or(0);
        let open_ids: Vec<gpui::WindowId> =
            cx.windows().into_iter().map(|w| w.window_id()).collect();
        if let Some((target_id, sibling_priority)) =
            crate::app::hub::AppHub::select_transfer_target_window_with_priority(
                &self.hub_transfers,
                self.window_id,
                &open_ids,
            )
            && sibling_priority > local_priority
            && let Some(handle) = crate::app::hub::AppHub::handle_of(target_id, cx)
        {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |view, window, cx| {
                    if view.hidden_for_reopen {
                        view.reveal_after_reopen(window, cx);
                    } else {
                        if window.is_minimized_window() {
                            window.deminiaturize_window();
                        }
                        window.activate_window();
                    }
                    view.open_tool(Tool::Transfers, cx);
                });
                crate::app::hub::AppHub::note_window_active(target_id, cx);
                cx.activate(true);
            });
            return;
        }
        self.open_tool(Tool::Transfers, cx);
    }

    /// How the top row draws its notices (R2, R9).
    ///
    /// A compact row folds them into its controls. A full row draws each as words when
    /// the row has [`NOTICE_WORDS_ROOM`] for every one of them beside its own parts, and
    /// as an icon otherwise; [`Self::header_compact`] already counts that icon's room,
    /// so neither form takes the room of the current tab.
    pub(super) fn topbar_notice_form(&self) -> NoticeForm {
        if self.header_compact() {
            return NoticeForm::Folded;
        }
        let metrics = self.metrics();
        let notices = self.topbar_notice_count() as f32;
        let words = metrics.scale(HEADER_FULL_ROW + NOTICE_WORDS_ROOM * notices)
            + platform_header_room(Platform::current(), metrics);
        if self.viewport_width >= words.max(metrics.scale(super::update::TOPBAR_FULL_CHIP_WIDTH)) {
            NoticeForm::Words
        } else {
            NoticeForm::Icon
        }
    }

    /// Icon, tooltip and locked state shared by the rail and terminal top-bar vault buttons.
    pub(super) fn vault_control_parts(&self) -> (Icon, String, bool) {
        let security = copy::security_for(self.workspace.locale());
        let locked = self.vault_locked();
        let verifying = self.security_verifying();
        let tip = if verifying {
            security.lock_state_verifying.to_owned()
        } else if locked {
            security.topbar_unlock_tip.to_owned()
        } else {
            security.topbar_lock_tip.to_owned()
        };
        (if locked { Icon::Lock } else { Icon::Unlock }, tip, locked)
    }

    /// Toggles the vault lock/unlock flow from either the left rail or terminal top bar.
    pub(super) fn toggle_vault_lock_control(&mut self, cx: &mut Context<Self>) {
        if self.vault_locked() {
            self.security_begin(Vec::new(), cx);
        } else {
            self.security_lock_now(cx);
        }
    }

    /// Tooltip and folded sync/update notice state shared by the rail and terminal top-bar
    /// settings controls.
    pub(super) fn settings_control_parts(&self) -> (String, Option<(&'static str, Tone)>, bool) {
        let ux = copy::ux();
        let folded = self.topbar_notice_form() == NoticeForm::Folded;
        let sync = self.sync_notice().filter(|_| folded);
        let update = self.update_notice().filter(|_| folded);
        let mut tooltip = match crate::app::keymap::page_action(Destination::Settings)
            .and_then(|spec| self.keymap.label(spec.id))
        {
            Some(shortcut) => format!("{} ({shortcut})", ux.settings_title),
            None => ux.settings_title.to_owned(),
        };
        for label in sync
            .map(|(label, _)| label.to_owned())
            .into_iter()
            .chain(update.clone())
        {
            tooltip.push_str(" \u{b7} ");
            tooltip.push_str(&label);
        }
        (tooltip, sync, update.is_some())
    }

    /// Routes a click on the settings button directly to sync/update settings when those
    /// notices are folded onto it, otherwise to Settings.
    pub(super) fn activate_settings_control(
        &mut self,
        leads_to_sync: bool,
        leads_to_update: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if leads_to_sync {
            self.open_sync_settings(window, cx);
        } else if leads_to_update {
            self.open_update_settings(window, cx);
        } else {
            self.select(Destination::Settings, window, cx);
        }
    }

    /// The top row's settings button, shown in terminal views while the left activity rail
    /// is auto-hidden (R2, R9).
    fn settings_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let (tooltip, sync, leads_to_update) = self.settings_control_parts();
        let leads_to_sync = sync.is_some();
        self.bar_icon(
            "nav.settings",
            Icon::Settings,
            tooltip,
            self.workspace.destination() == Destination::Settings,
        )
        .relative()
        .when_some(sync, |button, (_, tone)| {
            button.child(notice_badge(tone, "topbar.sync", metrics))
        })
        .when(leads_to_update, |button| {
            // One mark is enough: a second one would sit on the first.
            let tone = sync.map_or(Tone::Accent, |(_, tone)| tone);
            button.child(notice_badge(tone, "topbar.update", metrics))
        })
        .on_click(cx.listener(move |this, _event, window, cx| {
            this.activate_settings_control(leads_to_sync, leads_to_update, window, cx);
        }))
    }

    /// Whether the top row draws its compact form, for a test.
    #[cfg(test)]
    pub fn header_compact_for_test(&self) -> bool {
        self.header_compact()
    }

    /// The narrowest a session tab becomes in the row as it is drawn now (R2).
    pub(super) fn tab_min_width(&self) -> Pixels {
        if self.header_compact() {
            self.metrics().tab_compact_min_width()
        } else {
            self.metrics().tab_min_width()
        }
    }

    /// The narrowest a session tab becomes in the row as it is drawn now, for a test.
    #[cfg(test)]
    pub fn tab_min_width_for_test(&self) -> Pixels {
        self.tab_min_width()
    }

    /// A square icon button of the top bar.
    pub(super) fn bar_icon(
        &self,
        id: &'static str,
        icon: Icon,
        tooltip: String,
        selected: bool,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let size = if self.header_compact() {
            metrics.hit_target()
        } else {
            metrics.scale(BAR_ICON_SIZE)
        };
        components::icon_only_button(icon, metrics)
            .size(size)
            .rounded(metrics.radius_medium())
            .when(selected, |button| {
                button.bg(theme::swatch(palette::SURFACE_SELECTED))
            })
            .id(id)
            .debug_selector(move || id.to_owned())
            .tooltip(components::tooltip(SharedString::from(tooltip)))
    }

    /// The top bar's command palette trigger.
    ///
    /// Keeps one clean, consistent search icon button across every workspace view (the
    /// shortcut is shown in its tooltip) so the header never shifts or cramps a nested
    /// keycap pill next to the window controls.
    fn palette_control(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let ux = copy::ux();
        let shortcut = self.keymap.label("palette.open");
        let tooltip = match &shortcut {
            Some(shortcut) => format!("{} ({shortcut})", ux.search),
            None => ux.search.to_owned(),
        };
        self.bar_icon("palette.open", Icon::Search, tooltip, false)
            .on_click(cx.listener(|this, _event, window, cx| {
                this.toggle_palette(window, cx);
            }))
    }

    /// Opens the new-terminal launcher (local shells, quick connect, and saved hosts).
    ///
    /// When no terminal tabs are open in a full top bar, renders as an explicit
    /// `+ New terminal` lightweight pill so the trigger is immediately unambiguous (R2).
    /// Once tabs are open — or in compact mode — renders as a compact `+` icon button.
    fn new_tab_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let compact = self.header_compact();
        let has_tabs = !self.workspace.layout().tabs().is_empty();
        let open = self.shell_menu_open && !self.shell_menu_home;
        let size = if compact {
            metrics.hit_target()
        } else {
            metrics.compact_control_height()
        };
        let new_shell = self.keymap.label("shell.new");
        let tooltip = match new_shell {
            Some(shortcut) => format!("{} \u{b7} {} {shortcut}", ux.new_tab_menu, ux.new_tab),
            None => ux.new_tab_menu.to_owned(),
        };
        let on_click = cx.listener(|this, _event, window, cx| {
            if this.shell_menu_open && !this.shell_menu_home {
                this.close_shell_menu(cx);
            } else {
                this.open_launcher(window, cx);
            }
        });
        let button = if !has_tabs && !compact {
            let resting_ink = theme::swatch(if open {
                palette::TEXT_PRIMARY
            } else {
                palette::TEXT_SECONDARY
            });
            let hover_ink = theme::swatch(palette::TEXT_PRIMARY);
            let hover_fill = theme::swatch(palette::SURFACE_HOVER);
            let hover_border = theme::swatch(palette::BORDER_STRONG);
            div()
                .group(components::ICON_GROUP)
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::NARROW))
                .h(metrics.compact_control_height())
                .px(metrics.space(spacing::SNUG))
                .rounded_full()
                .bg(theme::swatch(if open {
                    palette::SURFACE_SELECTED
                } else {
                    palette::SURFACE
                }))
                .border_1()
                .border_color(theme::swatch(if open {
                    palette::BORDER_STRONG
                } else {
                    palette::BORDER
                }))
                .text_size(metrics.label_size())
                .font_weight(FontWeight::MEDIUM)
                .text_color(resting_ink)
                .cursor_pointer()
                .when(!open, |pill| {
                    pill.hover(move |style| {
                        style
                            .bg(hover_fill)
                            .border_color(hover_border)
                            .text_color(hover_ink)
                    })
                })
                .child(
                    icons::icon(Icon::Plus, metrics.small_icon_size(), resting_ink).when(
                        !open,
                        |svg| {
                            svg.group_hover(components::ICON_GROUP, move |style| {
                                style.text_color(hover_ink)
                            })
                        },
                    ),
                )
                .child(components::line_text(ux.new_terminal))
                .id("header.primary")
                .debug_selector(|| "header.primary".to_owned())
                .when(!open, |pill| {
                    pill.tooltip(components::tooltip(SharedString::from(tooltip)))
                })
                .on_click(on_click)
        } else {
            components::icon_only_button(Icon::Plus, metrics)
                .size(size)
                .rounded(metrics.radius_medium())
                .when(open, |button| {
                    button.bg(theme::swatch(palette::SURFACE_SELECTED))
                })
                .id("header.primary")
                .debug_selector(|| "header.primary".to_owned())
                .when(!open, |button| {
                    button.tooltip(components::tooltip(SharedString::from(tooltip)))
                })
                .on_click(on_click)
        };
        let control = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            // Apart from the list of every tab beside it; a compact row keeps the
            // two pointer targets only just apart, for the current tab's room (R2).
            .when(has_tabs, |row| {
                row.ml(metrics.space(if compact {
                    spacing::HALF
                } else {
                    spacing::HAIRLINE
                }))
            })
            .child(button);
        // Records where the control is drawn, for the menu that hangs from it.
        let anchor = self.shell_menu_anchor.clone();
        control.child(
            gpui::canvas(
                move |bounds, _window, _cx| anchor.set(bounds),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
    }

    /// The capture layer: what the next combination pressed will be bound to.
    ///
    /// It sits over the window and reads the keyboard through an interceptor, so the
    /// combination is seen before any action it is already bound to runs.
    pub(super) fn key_capture_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let capture = self.key_capture.as_ref()?;
        let spec = crate::app::keymap::action(capture.action)?;
        let metrics = self.metrics();
        let ux = copy::ux();
        let locale = self.workspace.locale();
        let platform = self.keymap.platform();
        let current = self.keymap.label(spec.id);
        let (header, subtitle) = self.modal_header(
            Some(Icon::Key),
            ux.keys_capture_title.to_owned(),
            None,
            "keys.capture.close",
            cx,
            |this, cx| this.keys_capture_cancel(cx),
        );
        // The action being bound and the combination in force now, then the refusal of
        // the last combination pressed, if any, and how to leave.
        let body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::LOOSE))
            .pt(metrics.space(spacing::TIGHT))
            .pb(metrics.space(spacing::BASE))
            .debug_selector(|| "keys.capture".to_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::TIGHT))
                    .px(metrics.space(spacing::BASE))
                    .py(metrics.space(spacing::SNUG))
                    .rounded(metrics.radius_medium())
                    .bg(theme::swatch(palette::CHROME))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(metrics.body_size())
                            .font_weight(metrics.medium_weight())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(spec.name(locale))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(match current {
                                Some(current) => {
                                    components::kbd(current, metrics).into_any_element()
                                }
                                None => div()
                                    .child(SharedString::from(ux.keys_unbound))
                                    .into_any_element(),
                            }),
                    ),
            )
            .when_some(capture.problem.as_ref(), |card, problem| {
                card.child(
                    components::banner(Tone::Danger, metrics)
                        .debug_selector(|| "keys.capture.error".to_owned())
                        .child(SharedString::from(problem.text(locale, platform))),
                )
            })
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.keys_capture_hint),
            )
            .into_any_element();
        let footer = components::modal_footer(metrics).child(
            components::compact_button(ux.keys_capture_cancel, Variant::Ghost, metrics)
                .h(metrics.control_height())
                .id("keys.capture.cancel")
                .debug_selector(|| "keys.capture.cancel".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.keys_capture_cancel(cx);
                })),
        );
        // Nothing typed can be lost here, so a press outside the dialog is a way out,
        // as it was when the capture was a card.
        let dismiss: components::ModalDismiss = Box::new(cx.listener(
            |this, _event: &gpui::MouseDownEvent, _window, cx| {
                this.keys_capture_cancel(cx);
            },
        ));
        Some(self.modal_with(
            window,
            "keys.capture.dialog",
            460.0,
            ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
            ModalBehaviour {
                scroll: None,
                dismiss: Some(dismiss),
                ..Default::default()
            },
        ))
    }

    /// A segmented control whose segments call `pick` with their index.
    pub(super) fn segments(
        &self,
        id: &'static str,
        options: Vec<(String, bool)>,
        cx: &mut Context<Self>,
        pick: impl Fn(&mut Self, usize, &mut Context<Self>) + Clone + 'static,
    ) -> Div {
        let metrics = self.metrics();
        // The track's own floor is the sum of its segments' floors, capped at what a
        // settings row has at the minimum window. Without it the track measured its
        // labels' natural widths, which are narrower than the floors of short labels
        // ("Full"), and the last segment wrapped under the others in a wide window.
        let floor = options
            .iter()
            .map(|(label, _)| components::segment_reserved_width(label, metrics))
            .fold(px(0.0), |sum, width| sum + width)
            + metrics.space(spacing::HALF) * options.len().saturating_sub(1) as f32
            + metrics.scale(SEGMENTED_FLOOR_PADDING) * 2.0
            + px(components::HAIRLINE_WIDTH * 2.0);
        let mut control = components::segmented(metrics)
            .min_w(floor.min(components::settings_row_content_cap(metrics)))
            .debug_selector(move || id.to_owned());
        let count = options.len();
        for (index, (label, selected)) in options.into_iter().enumerate() {
            let pick = pick.clone();
            let reserved = components::segment_reserved_width(&label, metrics);
            control = control.child(
                components::segment(label, selected, metrics)
                    .min_w(reserved)
                    .max_w_full()
                    .flex_shrink()
                    .whitespace_normal()
                    .h(gpui::auto())
                    .min_h(metrics.compact_control_height())
                    .id(SharedString::from(format!("{id}.{index}")))
                    .debug_selector(move || format!("{id}.{index}"))
                    .when_some(
                        self.settings_target_focus(id).filter(|_| selected),
                        |button, focus| {
                            let pick = pick.clone();
                            button
                                .track_focus(&focus)
                                .focus(files_focus_ring)
                                .on_key_down(cx.listener(
                                    move |view, event: &KeyDownEvent, _, cx| {
                                        if event.keystroke.modifiers.modified() {
                                            return;
                                        }
                                        let next = match event.keystroke.key.as_str() {
                                            "left" => index.saturating_sub(1),
                                            "right" => (index + 1).min(count - 1),
                                            _ => return,
                                        };
                                        pick(view, next, cx);
                                        cx.stop_propagation();
                                    },
                                ))
                        },
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        pick(this, index, cx);
                    })),
            );
        }
        control
    }

    /// A setting that is on or off, as a switch with its state word beside it (R5).
    ///
    /// The whole of it is the pointer target - at least a finger high - and a press
    /// flips the state and calls `set` with the new one. The word says the state in
    /// text as well, so it is not told by the knob's side and colour alone.
    pub(super) fn switch_control(
        &self,
        id: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        set: impl Fn(&mut Self, bool, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let ux = copy::ux();
        components::labelled_switch(
            on,
            if on { ux.notice_on } else { ux.notice_off },
            id,
            metrics,
        )
        .id(id)
        .debug_selector(move || id.to_owned())
        .when_some(self.settings_target_focus(id), |button, focus| {
            button.track_focus(&focus).focus(files_focus_ring)
        })
        .on_click(cx.listener(move |this, _event, _window, cx| {
            set(this, !on, cx);
        }))
    }

    /// Sets the theme and repaints the terminals in it.
    pub(super) fn set_theme(&mut self, choice: ThemeChoice, cx: &mut Context<Self>) {
        self.theme_choice = choice;
        if self.ui_theme_preset.fixed_appearance().is_some() {
            self.ui_theme_preset = theme::UiThemePreset::Default;
            self.ui_theme_preset_pref = None;
            self.theme_preset_fallback_notice = None;
            theme::set_ui_theme_preset(self.ui_theme_preset);
        }
        self.repaint_terminals(cx);
        cx.notify();
    }

    /// Sets the terminal font size for new terminals and every open one.
    pub(super) fn set_terminal_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        self.workspace.set_local_font_size(size);
        let size = self.workspace.local_font_size();
        let panes: Vec<_> = self
            .panes
            .iter()
            .filter_map(|open| open.content.terminal().cloned())
            .collect();
        for pane in panes {
            pane.update(cx, |pane, cx| pane.set_base_font_size(size, cx));
        }
        cx.notify();
    }

    /// Switches one background reminder on or off (R7).
    ///
    /// The choice is written with the other preferences on the next draw, so it
    /// survives a restart. Turning a reminder off drops the marks it already made and
    /// touches nothing else: no bell byte is eaten, no block is rewritten and no reason
    /// for a disconnect is hidden.
    pub(super) fn set_attention_notice(
        &mut self,
        kind: AttentionKind,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.set_attention(kind, on) && self.persist_preferences() {
            self.note_data_changed(cx);
        }
        cx.notify();
    }

    /// Switches one kind of desktop notification on or off (R2). Saved with the
    /// other preferences, on this computer only.
    pub(super) fn set_desktop_notify(
        &mut self,
        kind: NotifyKind,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.set_notify(kind, on) && self.persist_preferences() {
            self.note_data_changed(cx);
        }
        cx.notify();
    }

    /// Sets how long a command must run for its end to be a desktop notification
    /// (R2), within the allowed range.
    pub(super) fn set_long_command_secs(&mut self, secs: u32, cx: &mut Context<Self>) {
        if self.workspace.set_long_command_secs(secs) && self.persist_preferences() {
            self.note_data_changed(cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Dialogs
    // -----------------------------------------------------------------------

    /// A centred dialog over a dimmed window, laid in the window's overlay layer.
    ///
    /// The dialog is [`components::modal`]; a press on the dimmed part does not close
    /// it, so what was typed is kept until the user closes it on purpose.
    pub(super) fn modal(
        &self,
        window: &Window,
        id: &'static str,
        width: f32,
        content: ModalContent,
    ) -> Div {
        self.modal_drawn.set(true);
        super::overlay_layer().child(components::modal(
            window.viewport_size(),
            id,
            width,
            content,
            self.metrics(),
        ))
    }

    /// [`Self::modal`] with its own scroll handle or its own answer to a press outside.
    pub(super) fn modal_with(
        &self,
        window: &Window,
        id: &'static str,
        width: f32,
        content: ModalContent,
        behaviour: ModalBehaviour,
    ) -> Div {
        self.modal_drawn.set(true);
        super::overlay_layer().child(components::modal_with(
            window.viewport_size(),
            id,
            width,
            content,
            behaviour,
            self.metrics(),
        ))
    }

    /// The header of a dialog: an optional icon tile, a title, a subtitle and a
    /// close button.
    pub(super) fn modal_header(
        &self,
        icon: Option<Icon>,
        title: String,
        subtitle: Option<String>,
        close_id: &'static str,
        cx: &mut Context<Self>,
        close: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> (Div, Option<Div>) {
        self.modal_header_with(icon, title, subtitle, None, close_id, cx, close)
    }

    /// [`Self::modal_header`] with an optional trailing action placed before Close.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn modal_header_with_trailing(
        &self,
        icon: Option<Icon>,
        title: String,
        subtitle: Option<String>,
        trailing: Option<AnyElement>,
        close_id: &'static str,
        cx: &mut Context<Self>,
        close: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> (Div, Option<Div>) {
        let metrics = self.metrics();
        let lead = icon.map(|icon| components::modal_icon(icon, None, metrics));
        self.modal_header_lead_with_trailing(
            lead, title, subtitle, None, trailing, close_id, cx, close,
        )
    }

    /// [`Self::modal_header`] with a badge under the title.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn modal_header_with(
        &self,
        icon: Option<Icon>,
        title: String,
        subtitle: Option<String>,
        badge: Option<Div>,
        close_id: &'static str,
        cx: &mut Context<Self>,
        close: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> (Div, Option<Div>) {
        let metrics = self.metrics();
        let lead = icon.map(|icon| components::modal_icon(icon, None, metrics));
        self.modal_header_lead(lead, title, subtitle, badge, close_id, cx, close)
    }

    /// The header of a dialog with any leading tile: a host's avatar, or an icon.
    ///
    /// The title and the badge share one column beside the tile. The subtitle is
    /// returned separately and drawn at the top of the scrolling body: beside the
    /// icon it wrapped one glyph per line, and in the fixed header a full sentence
    /// at 200% text left the body 24px tall, so the editor could not be scrolled
    /// into view (R4). A title with a badge wraps on spaces: at 720×480 and 200% the
    /// column is narrower than one word, and truncate would cut a glyph with no
    /// ellipsis.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn modal_header_lead(
        &self,
        lead: Option<Div>,
        title: String,
        subtitle: Option<String>,
        badge: Option<Div>,
        close_id: &'static str,
        cx: &mut Context<Self>,
        close: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> (Div, Option<Div>) {
        self.modal_header_lead_with_trailing(
            lead, title, subtitle, badge, None, close_id, cx, close,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn modal_header_lead_with_trailing(
        &self,
        lead: Option<Div>,
        title: String,
        subtitle: Option<String>,
        badge: Option<Div>,
        trailing: Option<AnyElement>,
        close_id: &'static str,
        cx: &mut Context<Self>,
        close: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> (Div, Option<Div>) {
        let metrics = self.metrics();
        let wrapping = badge.is_some();
        // A dialog's title is the title size (16), not a page heading: the dialog is
        // a question over the page, and its words are what matter (ADR-1, ADR-7).
        let title = div()
            .min_w_0()
            .text_size(metrics.title_size())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            // Whole words, wrapped: a one-line truncate inside the flexible column
            // could collapse a short title to a bare ellipsis.
            .w_full()
            .whitespace_normal()
            .child(SharedString::from(title));
        let column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .child(title)
            .children(badge.map(|badge| div().flex().min_w_0().child(badge)));
        let has_subtitle = subtitle.is_some();
        let bar = div()
            .flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .when(wrapping, |bar| bar.items_start())
            .when(!wrapping, |bar| bar.items_center())
            .gap(metrics.space(spacing::SNUG))
            .pl(metrics.space(spacing::LOOSE))
            .pr(metrics.space(spacing::BASE))
            .pt(metrics.space(spacing::BASE))
            .pb(metrics.space(if has_subtitle {
                spacing::HAIRLINE
            } else {
                spacing::TIGHT
            }))
            .children(lead)
            .child(column)
            .children(trailing)
            .child(
                components::icon_only_button(Icon::Close, metrics)
                    .id(close_id)
                    .debug_selector(move || close_id.to_owned())
                    .tooltip(components::tooltip(copy::ux().tool_close))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        close(this, cx);
                    })),
            );
        let subtitle = subtitle.map(|subtitle| {
            div()
                // Whole words across the dialog. A single-line truncate cut the
                // sentence through a glyph and drew no ellipsis (R4).
                .flex_none()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .px(metrics.space(spacing::LOOSE))
                .pb(metrics.space(spacing::SNUG))
                .text_size(metrics.label_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .debug_selector(|| "modal.subtitle".to_owned())
                .child(SharedString::from(subtitle))
        });
        (bar, subtitle)
    }

    /// Where a running attempt is: four steps, the one in flight marked, and the way
    /// it signs in written once underneath (R17).
    ///
    /// It replaces a stage line, a target line, a status chip and a form that all said
    /// "connecting" at once. Nothing here is editable: an attempt in flight cannot change
    /// how it signs in, and fields that looked editable only invited a change that would
    /// not take effect. When the server or the shell asks something, the step that
    /// asks is marked as waiting for the user and the question follows below.
    fn connection_progress(&self) -> Div {
        use crate::app::remote::RemoteStatus;
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let Some(panel) = self.remote.as_ref() else {
            return div();
        };
        let host = panel.host();
        let status = panel.status();
        let session_state = self
            .form_session
            .and_then(|id| self.workspace.session(id))
            .map(|session| session.state().clone());
        let (current, waiting) = match status {
            RemoteStatus::VerifyingHost(_) => (1, Some(strings.remote_wait_identity)),
            RemoteStatus::ConfirmingProxy { .. } => (0, Some(strings.remote_proxy_title)),
            RemoteStatus::ConfirmingX11 { .. } => (0, Some(strings.x11_trusted_title)),
            RemoteStatus::ChallengingAuth { .. } => (2, Some(strings.remote_challenge_waiting)),
            _ => match session_state {
                Some(SessionState::VerifyingHost) => (1, None),
                Some(SessionState::Authenticating) => (2, None),
                _ => (0, None),
            },
        };
        let steps = [
            ux.connect_step_dial,
            ux.connect_step_identity,
            ux.connect_step_login,
            ux.connect_step_terminal,
        ];
        let mut list = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT + 2.0))
            .py(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::BASE))
            .rounded(metrics.radius_medium())
            .bg(theme::swatch(palette::CHROME))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "remote.stage".to_owned());
        for (index, label) in steps.iter().enumerate() {
            let done = index < current;
            let now = index == current;
            let mark = if done {
                icons::icon(
                    Icon::Check,
                    metrics.small_icon_size(),
                    theme::swatch(palette::POSITIVE),
                )
                .into_any_element()
            } else if now && waiting.is_some() {
                components::status_mark(
                    Tone::Warning,
                    metrics.scale(components::ATTENTION_MARK_SIZE),
                )
                .into_any_element()
            } else if now {
                progress_pulse(metrics)
            } else {
                div()
                    .size(metrics.scale(STEP_DOT_SIZE))
                    .rounded_full()
                    .bg(theme::swatch(palette::BORDER_STRONG))
                    .into_any_element()
            };
            let mut line = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(metrics.space(spacing::TIGHT))
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(metrics.icon_size())
                        .child(mark),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(metrics.label_size())
                        .when(now, |text| text.font_weight(FontWeight::MEDIUM))
                        .text_color(theme::swatch(if now {
                            palette::TEXT_PRIMARY
                        } else if done {
                            palette::TEXT_SECONDARY
                        } else {
                            palette::TEXT_MUTED
                        }))
                        .when(now, |text| {
                            text.debug_selector(|| "remote.stage.value".to_owned())
                        })
                        .child(*label),
                );
            // The first step says where it is going, the third with what it signs in:
            // the two facts a person checks when a connection takes long.
            if index == 0 {
                line = line.child(
                    components::copy_on_click(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(|| "remote.target".to_owned()),
                        host.target(),
                    )
                    .child(SharedString::from(host.target())),
                );
            }
            if index == 2 {
                let method = panel.method();
                let detail = if method.needs_key_path() && !panel.key_path().is_empty() {
                    format!("{} · {}", method.label(strings), panel.key_path())
                } else {
                    method.label(strings).to_owned()
                };
                line = line.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "remote.method.summary".to_owned())
                        .child(SharedString::from(detail)),
                );
            }
            if now && let Some(detail) = waiting {
                line = line
                    .child(
                        components::chip(strings.remote_waiting, Tone::Warning, metrics)
                            .debug_selector(|| "remote.waiting".to_owned()),
                    )
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .debug_selector(|| "remote.waiting.detail".to_owned())
                            .child(SharedString::from(detail)),
                    );
            }
            list = list.child(line);
        }
        list
    }

    /// The connection being set up, or the quick-connect form, as a dialog.
    pub(super) fn connection_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        if self.quick_open {
            let (header, subtitle) = self.modal_header(
                Some(Icon::Plug),
                strings.quick_connect_title.to_owned(),
                Some(ux.quick_hint.to_owned()),
                "quick.close",
                cx,
                |this, cx| {
                    this.cancel_quick_connect(cx);
                },
            );
            let body = div()
                .px(metrics.space(spacing::LOOSE))
                .pb(metrics.space(spacing::LOOSE))
                .child(self.quick_panel(cx))
                .into_any_element();
            return Some(self.modal(
                window,
                "quick.dialog",
                520.0,
                ModalContent {
                    header,
                    subtitle,
                    body,
                    footer: None,
                },
            ));
        }
        if !(self.showing_connection_form && self.remote.is_some()) {
            return None;
        }
        // An attempt that has its own tab is shown in that tab, not over the page.
        // A reconnect that asks nothing runs under the banner over the last screen it
        // keeps (ADR-6); its dialog comes back when it asks a question or fails.
        if self.connection_inline() || self.connection_behind_screen() {
            return None;
        }
        let content = self.connection_content(cx)?;
        let entrance = self
            .remote
            .as_ref()
            .filter(|panel| matches!(panel.status(), crate::app::remote::RemoteStatus::Connecting))
            .map(|_| theme::Enter::Rise);
        Some(self.modal_with(
            window,
            "remote.dialog",
            600.0,
            content,
            ModalBehaviour {
                entrance,
                ..Default::default()
            },
        ))
    }

    /// Whether the connection being set up is drawn in its own tab rather than as a
    /// dialog: it has a session, and that session's tab is the one on screen.
    ///
    /// Pressing Connect is going to that server, so the window goes there: the tab
    /// opens at once and the steps, a question or a failure are where the terminal is
    /// about to be, instead of a dialog over the list that was just left.
    pub(super) fn connection_inline(&self) -> bool {
        self.showing_connection_form
            && !self.quick_open
            && self.remote.is_some()
            && self.workspace.destination() == Destination::LocalShells
            && self
                .form_session
                .is_some_and(|id| self.active == Some(id) && self.workspace.session(id).is_some())
    }

    /// The connection being set up, drawn in the terminal area of its tab.
    pub(super) fn connection_page(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let metrics = self.metrics();
        let ModalContent {
            header,
            subtitle,
            body,
            footer,
        } = self.connection_content(cx)?;
        Some(
            div()
                .id("remote.page")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .items_center()
                .overflow_y_scroll()
                .bg(theme::swatch(palette::CANVAS))
                .px(metrics.space(spacing::LOOSE))
                .py(metrics.space(spacing::LOOSE * 2.0))
                .debug_selector(|| "remote.dialog".to_owned())
                // The attempt's card is the status card of a session on its way: it
                // rises into place in the tab, like the card an ended session shows (R3).
                .child(theme::enter(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        // A definite width, capped by the page: a card only as
                        // wide as "full, at most N" was measured before its footer's
                        // buttons wrapped, and they hung below its edge.
                        .w(metrics.scale(CONNECTION_CARD_MAX_WIDTH))
                        .max_w_full()
                        .rounded(metrics.radius_xlarge())
                        .bg(theme::swatch(palette::SURFACE))
                        .border_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .shadow(theme::Elevation::Overlay.shadows())
                        .debug_selector(|| "remote.page.card".to_owned())
                        .child(header)
                        .children(subtitle)
                        .child(body)
                        .children(footer),
                    "remote.page.enter",
                    theme::Enter::Rise,
                )),
        )
    }

    /// What the connection dialog holds - head, body and buttons - wherever it is drawn.
    fn connection_content(&self, cx: &mut Context<Self>) -> Option<ModalContent> {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let panel = self.remote.as_ref()?;
        if matches!(panel.status(), crate::app::remote::RemoteStatus::Connecting)
            && self
                .form_session
                .and_then(|id| self.workspace.connection_wait(id))
                .is_some_and(|wait| !wait.due(cx))
        {
            return None;
        }
        let host = panel.host();
        let (status_label, tone) = super::remote_status_label(panel.status(), strings);
        // The hint is about choosing a sign-in; while the server asks a question or
        // the connection runs, it would only be in the way.
        // A failure already says what happened and what to do next. The sign-in hint
        // on top of it pushed that next line past the window (R4).
        let choosing = matches!(panel.status(), crate::app::remote::RemoteStatus::Idle);
        let failed = matches!(panel.status(), crate::app::remote::RemoteStatus::Failed(_));
        // The head names the host and the address once. The state is the body's job:
        // a chip here said "connecting" a second time beside the progress that says it.
        let in_flight = panel.status().is_busy() || panel.status().is_asking();
        let (header, subtitle) = self.modal_header_lead(
            Some(host_avatar(
                host.name(),
                &self
                    .monograms()
                    .remove(&host.id())
                    .unwrap_or_else(|| crate::app::monogram::initials(host.name())),
                self.host_platform(host.id()),
                false,
                metrics,
            )),
            format!("{} {}", ux.connect_title, host.name()),
            // While an attempt runs, its first step names the address; saying it under
            // the title too was the same line twice.
            (!in_flight).then(|| host.target()),
            None,
            "remote.close",
            cx,
            |this, cx| this.close_remote(cx),
        );
        let asking = panel.status().is_asking();
        // The progress belongs to an attempt in flight or waiting for an answer. A form
        // that has not started and a finished failure say what they are on their own.
        let show_progress = panel.status().is_busy() || asking;
        let _ = (status_label, tone);
        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::LOOSE))
            .when(show_progress, |body| body.child(self.connection_progress()))
            .when(choosing, |body| {
                body.child(
                    div()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(ux.connect_hint),
                )
            })
            .child(self.remote_panel(cx))
            .child(self.other_attempts(cx))
            .into_any_element();
        // A connection that is already running can go on without the dialog: it keeps
        // its tab, and clicking that tab brings the dialog back. A failure is finished,
        // so that button would only take the room the reason and the next step need.
        // An attempt that is really in flight can also be ended here, which is the
        // only place it can be ended while the dialog is still what is on screen.
        let can_background = self.form_session.is_some() && in_flight && !failed;
        let can_cancel = panel.status().is_busy() || asking;
        let footer = (can_background || can_cancel).then(|| {
            components::modal_footer(metrics)
                .when(can_cancel, |row| {
                    row.child(self.text_button(
                        SharedString::from("remote.cancel"),
                        strings.remote_cancel_attempt,
                        Variant::Secondary,
                        cx,
                        |view, cx| view.close_remote(cx),
                    ))
                })
                .when(can_background, |row| {
                    row.child(self.text_button(
                        SharedString::from("remote.hide"),
                        ux.connect_background,
                        Variant::Ghost,
                        cx,
                        |view, cx| view.hide_connection(cx),
                    ))
                })
        });
        Some(ModalContent {
            header,
            subtitle,
            body,
            footer,
        })
    }

    /// Importing hosts from an SSH configuration, as a dialog: read, preview, then
    /// save only what the preview offered.
    pub(super) fn import_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        if !self.import.is_open() {
            return None;
        }
        let metrics = self.metrics();
        let strings = self.strings();
        let (title, read_only) = match self.import.source().client() {
            None => (
                strings.import_title.to_owned(),
                strings.import_read_only.to_owned(),
            ),
            Some(client) => {
                let words = copy::import_for(self.workspace.locale());
                (
                    copy::fill(words.title_client, &[("client", client.label())]),
                    words.read_only_client.to_owned(),
                )
            }
        };
        let (header, subtitle) = self.modal_header(
            Some(Icon::Import),
            title,
            Some(read_only),
            "hosts.import.dialog.close",
            cx,
            |this, cx| this.close_import(cx),
        );
        // A flex column, so the panel is stretched to the dialog's width. As a block the
        // panel's full-width rows were laid out at their own text's width, so a short
        // source path (as under /tmp) left them narrow, wrapped and taller.
        let body = div()
            .flex()
            .flex_col()
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::LOOSE))
            .child(self.import_panel(window, cx))
            .into_any_element();
        let footer = self.import_actions(window, cx);
        // The body reports to the dialog's own scroll handle, so the row the keyboard
        // moves to can be scrolled into view (R4).
        Some(self.modal_with(
            window,
            "hosts.import.dialog",
            720.0,
            ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
            ModalBehaviour {
                scroll: Some(self.import_controls.scroll()),
                dismiss: None,
                ..Default::default()
            },
        ))
    }

    /// Starting any program by its path: a field, one line on what it takes, and
    /// the reason when the last try did not start.
    pub(super) fn custom_shell_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.custom_shell_open {
            return None;
        }
        let metrics = self.metrics();
        let ux = copy::ux();
        let (header, subtitle) = self.modal_header(
            Some(Icon::FolderOpen),
            ux.custom_shell_title.to_owned(),
            None,
            "shell.custom.close",
            cx,
            |this, cx| {
                this.cancel_custom_shell(cx);
            },
        );
        let body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::LOOSE))
            .child(
                div()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(ux.custom_shell_body),
            )
            .child(
                div()
                    .debug_selector(|| "shell.path".to_owned())
                    // Escape closes the dialog; without this the field would take it
                    // to empty itself, and the path just typed would be lost.
                    .capture_key_down(cx.listener(
                        |this, event: &gpui::KeyDownEvent, window, cx| {
                            if event.keystroke.key == "escape" {
                                cx.stop_propagation();
                                this.close_custom_shell(window, cx);
                            }
                        },
                    ))
                    .child(self.shell_path.clone()),
            )
            .children(
                self.local_error
                    .as_ref()
                    .map(|reason| self.notice_line(reason.clone(), Tone::Danger)),
            )
            .into_any_element();
        let can_run = !self.shell_path.read(cx).text().trim().is_empty();
        let footer = components::modal_footer(metrics)
            .child(self.text_button(
                SharedString::from("shell.custom.cancel"),
                ux.fwd_cancel,
                Variant::Ghost,
                cx,
                |this, cx| {
                    this.cancel_custom_shell(cx);
                },
            ))
            .child(
                components::button(ux.custom_shell_run, Variant::Primary, metrics)
                    .id("shell.custom.run")
                    .debug_selector(|| "shell.custom.run".to_owned())
                    .when(!can_run, |button| button.opacity(0.5))
                    .when(can_run, |button| {
                        button.on_click(cx.listener(|this, _event, _window, cx| {
                            let text = this.shell_path.read(cx).text().to_owned();
                            this.start_custom_shell(text, cx);
                        }))
                    }),
            );
        Some(self.modal(
            window,
            "shell.custom.dialog",
            520.0,
            ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
        ))
    }

    /// Port forwarding or transfers, opened from a host or a session.
    pub(super) fn tool_overlay(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let tool = self.tool?;
        let metrics = self.metrics();
        let ux = copy::ux();
        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.tool = None;
            this.remember_tool_focus_pending = false;
            this.forwards.close_editor();
            this.pending_exposure = None;
            // A question about one rule is about a page that is no longer on screen.
            this.forward_confirm = None;
            this.snippet_panel.keep();
            this.snippet_panel.end_edit();
            this.restore_focus_pending = true;
            this.monitor_sync_polling(true, cx);
            cx.notify();
        };
        match tool {
            Tool::Forwards => {
                let subtitle = match self.forwards.scope() {
                    crate::app::forwarding::ForwardScope::All => ux.tool_forwards_all.to_owned(),
                    crate::app::forwarding::ForwardScope::Host(id) => format!(
                        "{} {}",
                        ux.tool_forwards_host,
                        self.book.host(id).map_or("?", |host| host.name())
                    ),
                };
                let (header, hint) = self.modal_header(
                    Some(Icon::Forward),
                    ux.tool_forwards_title.to_owned(),
                    Some(subtitle),
                    "forwards.dialog.close",
                    cx,
                    close,
                );
                let body = div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::SNUG))
                    .px(metrics.space(spacing::LOOSE))
                    .pb(metrics.space(spacing::LOOSE))
                    .child(self.forward_rows(
                        div().flex().flex_col().gap(metrics.space(spacing::TIGHT)),
                        cx,
                    ))
                    .into_any_element();
                Some(self.modal(
                    window,
                    "forwards.dialog",
                    680.0,
                    ModalContent {
                        header,
                        subtitle: hint,
                        body,
                        footer: None,
                    },
                ))
            }
            Tool::Transfers => {
                let (header, subtitle) = self.modal_header(
                    Some(Icon::Transfer),
                    ux.tool_transfers_title.to_owned(),
                    Some(ux.tool_transfers_subtitle.to_owned()),
                    "transfers.dialog.close",
                    cx,
                    close,
                );
                let state = self.workspace.state(Destination::Transfers);
                let list = match state {
                    SectionState::Populated => {
                        let card = self.section_card(Destination::Transfers, state);
                        self.rows_for(Destination::Transfers, card, cx)
                    }
                    // Nothing to list is a state of its own with the shared empty look:
                    // what the panel holds and where a transfer starts (ADR-7).
                    SectionState::Empty => components::empty_state(
                        Icon::Transfer,
                        self.strings().empty_transfers_title,
                        Some(SharedString::from(self.strings().empty_transfers_body)),
                        None,
                        metrics,
                    )
                    .debug_selector(|| "transfers.empty".to_owned()),
                    _ => self.section_card(Destination::Transfers, state),
                };
                let body = div()
                    .px(metrics.space(spacing::LOOSE))
                    .pb(metrics.space(spacing::LOOSE))
                    .child(list)
                    .into_any_element();
                let footer = self.transfers.has_finished().then(|| {
                    components::modal_footer(metrics)
                        .justify_end()
                        .child(self.text_button(
                            SharedString::from("transfers.center.clear_finished"),
                            ux.transfers_clear_finished,
                            Variant::Secondary,
                            cx,
                            |this, cx| this.clear_finished_transfers(None, cx),
                        ))
                });
                // Transfers is a live status viewer with no unsaved form input, so
                // clicking the dimmed scrim outside dismisses it cleanly.
                let dismiss: components::ModalDismiss = Box::new(cx.listener(
                    move |this, _event: &gpui::MouseDownEvent, _window, cx| {
                        close(this, cx);
                    },
                ));
                Some(self.modal_with(
                    window,
                    "transfers.dialog",
                    680.0,
                    ModalContent {
                        header,
                        subtitle,
                        body,
                        footer,
                    },
                    ModalBehaviour {
                        scroll: Some(self.transfer_inspection.center_scroll.clone()),
                        dismiss: Some(dismiss),
                        ..ModalBehaviour::default()
                    },
                ))
            }
            Tool::Snippets => Some(self.snippet_tool(window, cx, close)),
            Tool::Notes => self
                .notes_enabled
                .then(|| self.notes_tool(window, cx, close)),
            Tool::Ai => self.ai_enabled.then(|| self.ai_tool(window, cx, close)),
        }
    }

    /// Puts the connection dialog away while its attempt keeps running in its tab.
    pub(super) fn hide_connection(&mut self, cx: &mut Context<Self>) {
        self.security_reset_reveal();
        let hidden = self.form_session;
        self.park_focused_form();
        // The form now lives on its attempt; nothing is on screen until its tab asks
        // for it again.
        self.form_session = None;
        self.showing_connection_form = false;
        // When the attempt was started inside a multi-tab terminal workspace, step back
        // to another live workspace tab so the user stays in their terminals; otherwise
        // return to the hosts list while the attempt keeps running.
        if self.active.is_some_and(|id| {
            self.pane_for(id).is_none()
                && self.desktop_for(id).is_none()
                && self.attempt_index(id).is_some()
        }) {
            let fallback = self
                .remote_opened_from_workspace
                .then(|| {
                    self.tab_sessions().into_iter().find(|candidate| {
                        Some(*candidate) != hidden
                            && (self.pane_for(*candidate).is_some()
                                || self.desktop_for(*candidate).is_some())
                    })
                })
                .flatten();
            if let Some(other) = fallback {
                self.activate(other, cx);
                return;
            }
            self.workspace.select(Destination::Hosts);
            self.stop_inactive_line_senders(cx);
        }
        cx.notify();
    }

    /// Opens a tool over the current page, routing Transfers and Forwards consistently
    /// into the workspace-level non-blocking collapsible bottom drawer from Home, Settings,
    /// and Terminal without interrupting active tasks, tunnels, or monitoring (R2, R3).
    pub(super) fn open_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        match tool {
            Tool::Transfers | Tool::Forwards => {
                if tool == Tool::Transfers && !self.transfers.transfers().is_empty() {
                    self.sync_transfer_section();
                }
                self.close_import_for_replacement(cx);
                self.close_editors_for_replacement(cx);
                if self.tool.is_some() {
                    self.snippet_panel.keep();
                    self.snippet_panel.end_edit();
                    self.tool = None;
                    self.monitor_sync_polling(true, cx);
                }
                if self.showing_connection_form
                    && self.remote.is_some()
                    && !self.connection_inline()
                    && !self.connection_behind_screen()
                {
                    self.hide_connection(cx);
                }
                self.dismiss_open_launcher();
                let tab = if tool == Tool::Transfers {
                    crate::app::workbench::BottomDrawerTab::Transfers
                } else {
                    crate::app::workbench::BottomDrawerTab::Forwards
                };
                self.open_bottom_drawer_tab(tab, cx);
                return;
            }
            _ => {}
        }
        if self.batch.view().is_open() {
            self.retire_batch_focus(cx);
            let _ = self.batch.close() || self.batch.hide();
            self.leave_batch_destination(cx);
        }
        self.close_import_for_replacement(cx);
        self.close_editors_for_replacement(cx);
        if self.tool != Some(Tool::Snippets) || tool != Tool::Snippets {
            self.snippet_panel.keep();
            self.snippet_panel.end_edit();
        }
        if tool == Tool::Transfers && !self.transfers.transfers().is_empty() {
            self.sync_transfer_section();
        }
        self.remember_tool_focus_pending = true;
        self.tool = Some(tool);
        self.dismiss_open_launcher();
        self.monitor_sync_polling(false, cx);
        cx.notify();
    }

    /// The page shown while no terminal is open on the terminals destination.
    #[allow(dead_code)]
    pub(super) fn terminals_empty(&self) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        components::state_card_with_icon(
            Tone::Neutral,
            Some(Icon::Terminal),
            ux.terminals_empty_title,
            ux.terminals_empty_body,
            None,
            metrics,
        )
    }

    /// Whether the hosts home fills the content area, for a test.
    #[cfg(test)]
    pub fn home_is_shown_for_test(&self) -> bool {
        self.home_is_shown()
    }

    /// The tool open over the page, for a test.
    #[cfg(test)]
    pub fn tool_for_test(&self) -> Option<Tool> {
        self.tool
    }

    /// Whether the inline connection form is currently rendered in the active tab, for a test.
    #[cfg(test)]
    pub fn connection_inline_for_test(&self) -> bool {
        self.connection_inline()
    }
}

// ---------------------------------------------------------------------------
// Shortcut commands (R6)
// ---------------------------------------------------------------------------

impl ShelluneView {
    /// Opens the manager of the saved commands, on the list or on a new command.
    ///
    /// Opening it reads nothing new: the library was read when the window started, and a
    /// file that could not be read then is still reported here. Nothing is inserted into a
    /// terminal by opening the manager.
    pub(crate) fn open_snippets(&mut self, new: bool, cx: &mut Context<Self>) {
        self.open_tool(Tool::Snippets, cx);
        self.snippet_panel.keep();
        self.snippet_picker = None;
        // The list opens whole: a tag or folder chosen last time would hide commands
        // without saying why.
        self.snippet_panel.set_tag_filter(None);
        self.snippet_panel.set_folder_filter(None);
        self.snippet_panel.session = self.active;
        self.snippet_panel.expanded_filter = None;
        self.snippet_panel.favorites_only = false;
        self.snippet_panel.reset_selection();
        if self.snippet_panel.search_field().is_none() {
            let placeholder = copy::ux_for(self.workspace.locale()).snippet_search_placeholder;
            let field = cx.new(|cx| {
                let mut field = TextField::new(placeholder, cx);
                field.set_leading_icon(Icon::Search, cx);
                field.set_clearable(true, cx);
                field
            });
            cx.observe(&field, |view, field, cx| {
                let text = field.read(cx).text().to_owned();
                if view.snippet_panel.set_query(text) {
                    cx.notify();
                }
            })
            .detach();
            // Tab from the search reaches the tag and folder filters, which answer their
            // own Tab with the same ring (R2).
            let ring_view = cx.entity().downgrade();
            TextField::wire_dynamic_tab_stops(
                std::slice::from_ref(&field),
                move |app| {
                    ring_view
                        .upgrade()
                        .map(|view| view.read(app).snippet_list_tab_stops())
                        .unwrap_or_default()
                },
                cx,
            );
            self.snippet_panel.set_search_field(field);
        } else if let Some(field) = self.snippet_panel.search_field().cloned() {
            field.update(cx, |field, cx| field.set_text("", cx));
            self.snippet_panel.set_query("");
        }
        if new {
            self.open_snippet_editor(None, cx);
        } else {
            self.close_snippet_editor(cx);
            // When saved commands exist, the search field takes focus so typing filters
            // immediately while Up/Down/Enter walk and insert; when empty, the dialog
            // body takes focus so Escape and keyboard navigation still hold it.
            self.snippet_focus_pending = Some(self.preferred_snippet_list_focus(cx));
        }
        cx.notify();
    }

    pub(super) fn preferred_snippet_list_focus(&self, cx: &gpui::App) -> gpui::FocusHandle {
        if !self.snippets.snippets().is_empty()
            && let Some(field) = self.snippet_panel.search_field()
        {
            field.read(cx).focus_handle().clone()
        } else {
            self.snippet_focus.clone()
        }
    }

    /// Opens the editor on one command, or on a command that has not been written yet.
    ///
    /// The fields are made per opening, so they start from what is really saved (or are
    /// empty for a new one) and their placeholders are in the language on screen. The name
    /// field takes the keyboard on the next draw, which is where a dialog's first field
    /// belongs.
    fn open_snippet_editor(&mut self, id: Option<SnippetId>, cx: &mut Context<Self>) {
        let ux = copy::ux();
        let labels = copy::snippet_vars_for(self.workspace.locale());
        let metrics = self.metrics();
        let (name_text, body_text, tags_text, folder_text, send_mode, delay_text) =
            match id.and_then(|id| self.snippets.get(id).cloned()) {
                Some(snippet) => (
                    snippet.name().to_owned(),
                    snippet.body().to_owned(),
                    snippet.tags().join(", "),
                    snippet
                        .folder()
                        .map(shellune_core::GroupPath::to_canonical)
                        .unwrap_or_default(),
                    snippet.send_mode(),
                    snippet
                        .line_delay_ms_option()
                        .map(|ms| ms.to_string())
                        .unwrap_or_default(),
                ),
                None => (
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    shellune_core::SnippetSendMode::AllAtOnce,
                    String::new(),
                ),
            };
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let name = cx.new(|cx| TextField::with_text(ux.snippet_name_placeholder, &name_text, cx));
        let tags = cx.new(|cx| TextField::with_text(labels.tags_placeholder, &tags_text, cx));
        let folder = cx.new(|cx| TextField::with_text(labels.folder_placeholder, &folder_text, cx));
        let line_delay =
            cx.new(|cx| TextField::with_text(ops.snippet_line_delay_placeholder, &delay_text, cx));
        let body = cx.new(|cx| {
            let mut area = TextArea::new(&body_text, metrics.scale(SNIPPET_BODY_MAX_HEIGHT), cx);
            area.set_placeholder(ux.snippet_body_placeholder, cx);
            area.set_monospace(true, cx);
            area
        });
        // Enter in the name field saves; inside the multi-line body, Enter inserts a new
        // line and Cmd/Ctrl+Enter saves via `snippet_panel_key`.
        // Enter in the tags or the folder saves too: they are one-line fields like the
        // name.
        let view = cx.entity().downgrade();
        for field in [&name, &tags, &folder, &line_delay] {
            field.update(cx, |field, _cx| {
                let view = view.clone();
                field.on_submit(move |_text, _window, app| {
                    let view = view.clone();
                    // The field is still being updated while it reports the key, and the
                    // save reads every field, so it runs once that is over.
                    app.defer(move |app| {
                        let _ = view.update(app, |view, cx| view.save_snippet_editor(cx));
                    });
                    false
                });
            });
        }
        // Tab walks name, command, tags, folder and back round; Shift+Tab the other way.
        let name_focus = name.read(cx).focus_handle().clone();
        let body_focus = body.read(cx).focus_handle().clone();
        let tags_focus = tags.read(cx).focus_handle().clone();
        let folder_focus = folder.read(cx).focus_handle().clone();
        name.update(cx, |field, _cx| {
            let (body_focus, folder_focus) = (body_focus.clone(), folder_focus.clone());
            field.on_tab(move |back, window, _app| {
                window.focus(if back { &folder_focus } else { &body_focus });
                true
            });
        });
        body.update(cx, |area, _cx| {
            let (name_focus, tags_focus) = (name_focus.clone(), tags_focus.clone());
            area.on_tab(move |back, window, _app| {
                window.focus(if back { &name_focus } else { &tags_focus });
                true
            });
        });
        tags.update(cx, |field, _cx| {
            let (body_focus, folder_focus) = (body_focus.clone(), folder_focus.clone());
            field.on_tab(move |back, window, _app| {
                window.focus(if back { &body_focus } else { &folder_focus });
                true
            });
        });
        folder.update(cx, |field, _cx| {
            let (tags_focus, name_focus) = (tags_focus.clone(), name_focus.clone());
            field.on_tab(move |back, window, _app| {
                window.focus(if back { &tags_focus } else { &name_focus });
                true
            });
        });
        // The dialog redraws as the draft changes, so the length warning and a broken
        // variable appear while the text can still be changed rather than only after a
        // refused save.
        cx.observe(&name, |_view, _field, cx| cx.notify()).detach();
        cx.observe(&body, |_view, _area, cx| cx.notify()).detach();
        cx.observe(&tags, |_view, _field, cx| cx.notify()).detach();
        cx.observe(&folder, |_view, _field, cx| cx.notify())
            .detach();
        cx.observe(&line_delay, |_view, _field, cx| cx.notify())
            .detach();
        self.snippet_panel.begin_edit(SnippetEditor {
            id,
            name,
            body,
            tags,
            folder,
            send_mode,
            line_delay,
            problem: None,
        });
        // The keyboard goes to the first field on the next draw, which is the only place
        // with a window to give it to.
        self.snippet_focus_pending = Some(name_focus);
        cx.notify();
    }

    /// Opens the Snippets manager on a new snippet pre-filled with `body_text` (R6, R8).
    pub(super) fn open_snippet_editor_prefilled(
        &mut self,
        body_text: &str,
        cx: &mut Context<Self>,
    ) {
        let trimmed = body_text.trim_end();
        if trimmed.is_empty() {
            return;
        }
        let suggested_name: String = trimmed
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("Snippet")
            .chars()
            .filter(|c| !c.is_control())
            .take(48)
            .collect();
        self.open_snippets(true, cx);
        if let Some(editor) = self.snippet_panel.editor() {
            let name = editor.name.clone();
            let body = editor.body.clone();
            name.update(cx, |field, cx| field.set_text(suggested_name.trim(), cx));
            body.update(cx, |area, cx| area.replace_all(trimmed, cx));
        }
        cx.notify();
    }

    /// Puts the editor away without saving anything. What was typed is dropped.
    pub(super) fn close_snippet_editor(&mut self, cx: &mut Context<Self>) {
        if self.snippet_panel.end_edit().is_some() {
            self.snippet_list_focus(cx);
            cx.notify();
        }
    }

    /// Gives the manager's list (or search box) the keyboard again once the editor is gone.
    fn snippet_list_focus(&mut self, cx: &gpui::App) {
        if self.tool == Some(Tool::Snippets) {
            self.snippet_focus_pending = Some(self.preferred_snippet_list_focus(cx));
        }
    }

    /// Saves what the editor holds, or says why it cannot be saved.
    ///
    /// The library writes the file first and adopts the change only once the file has it,
    /// so a failed save leaves the list as it was and the draft on screen.
    fn save_snippet_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.snippet_panel.editor() else {
            return;
        };
        let id = editor.id;
        let name_field = editor.name.clone();
        let body_field = editor.body.clone();
        let tags_field = editor.tags.clone();
        let folder_field = editor.folder.clone();
        let send_mode = editor.send_mode;
        let delay_field = editor.line_delay.clone();
        let name = name_field.read(cx).text().to_owned();
        let body = body_field.read(cx).text().to_owned();
        let tags = crate::app::snippets::parse_tags(tags_field.read(cx).text());
        let locale = self.workspace.locale();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let line_delay_ms = if send_mode == shellune_core::SnippetSendMode::LineByLine {
            let raw = delay_field.read(cx).text().trim().to_owned();
            if raw.is_empty() {
                None
            } else {
                match raw.parse::<u32>() {
                    Ok(ms) if ms <= shellune_core::MAX_SNIPPET_LINE_DELAY_MS => Some(ms),
                    _ => {
                        delay_field.update(cx, |field, cx| field.set_invalid(true, cx));
                        if let Some(editor) = self.snippet_panel.editor_mut() {
                            editor.problem = Some(ops.snippet_line_delay_invalid.to_owned());
                        }
                        cx.notify();
                        return;
                    }
                }
            }
        } else {
            None
        };
        delay_field.update(cx, |field, cx| field.set_invalid(false, cx));
        let folder = match crate::app::snippets::parse_folder(folder_field.read(cx).text()) {
            Ok(folder) => folder,
            Err(error) => {
                // A folder is a path like a host group, and refused by the same rule; the
                // draft stays on screen with the field marked.
                folder_field.update(cx, |field, cx| field.set_invalid(true, cx));
                let strings = copy::snippet_vars_for(locale);
                if let Some(editor) = self.snippet_panel.editor_mut() {
                    editor.problem = Some(copy::fill(
                        strings.folder_invalid,
                        &[("reason", &error.to_string())],
                    ));
                }
                cx.notify();
                return;
            }
        };
        folder_field.update(cx, |field, cx| field.set_invalid(false, cx));
        let outcome = match id {
            Some(id) => self
                .snippets
                .replace_with_options(id, &name, &body, &tags, folder, send_mode, line_delay_ms)
                .map(|()| id),
            None => self.snippets.create_with_options(
                &name,
                &body,
                &tags,
                folder,
                send_mode,
                line_delay_ms,
            ),
        };
        match outcome {
            Ok(saved) => {
                self.snippet_panel.end_edit();
                self.reveal_command(saved, cx);
                self.snippet_list_focus(cx);
                self.note_data_changed(cx);
                self.toast(Tone::Positive, copy::ux().snippet_saved, None, cx);
            }
            Err(error) => {
                let reason = error.text(locale);
                if let SnippetSaveError::Problem(problem) = &error {
                    match problem {
                        shellune_core::SnippetProblem::EmptyName
                        | shellune_core::SnippetProblem::NameTooLong { .. } => {
                            name_field.update(cx, |field, cx| field.set_invalid(true, cx));
                        }
                        shellune_core::SnippetProblem::EmptyBody
                        | shellune_core::SnippetProblem::BodyTooLong { .. } => {
                            body_field.update(cx, |area, cx| area.set_invalid(true, cx));
                        }
                        shellune_core::SnippetProblem::TagTooLong { .. }
                        | shellune_core::SnippetProblem::InvalidTag
                        | shellune_core::SnippetProblem::TooManyTags { .. } => {
                            tags_field.update(cx, |field, cx| field.set_invalid(true, cx));
                        }
                        shellune_core::SnippetProblem::Unknown { .. }
                        | shellune_core::SnippetProblem::LineDelayTooLong { .. } => {}
                    }
                }
                if let Some(editor) = self.snippet_panel.editor_mut() {
                    editor.problem = Some(reason);
                }
            }
        }
        cx.notify();
    }

    /// Deletes the command the question was asked about.
    fn confirm_snippet_delete(&mut self, id: SnippetId, cx: &mut Context<Self>) {
        if self.snippet_panel.pending_delete() != Some(id) {
            return;
        }
        self.snippet_panel.keep();
        // A redraw or library refresh can move another command under the pointer.
        // Recheck the identity captured by the confirmation before touching disk.
        let results = self.snippet_panel.results(&self.snippets);
        if results
            .get(self.snippet_panel.selected())
            .is_none_or(|&index| self.snippets.snippets()[index].id() != id)
        {
            cx.notify();
            return;
        }
        let locale = self.workspace.locale();
        match self.snippets.remove(id) {
            Ok(true) => {
                self.note_data_changed(cx);
                let count = self.snippet_panel.results(&self.snippets).len();
                self.snippet_panel
                    .select(self.snippet_panel.selected(), count);
                self.snippet_list_focus(cx);
                self.toast(Tone::Positive, copy::ux().snippet_deleted, None, cx);
            }
            Ok(false) => {}
            Err(error) => {
                // The command is still in the library, because the file still holds it.
                self.toast(Tone::Danger, error.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    /// Copies one saved command's body to the system clipboard, even when no terminal is open.
    pub(crate) fn copy_snippet(&mut self, id: SnippetId, cx: &mut Context<Self>) {
        let Some(body) = self.snippets.get(id).map(|s| s.body().to_owned()) else {
            let ux = copy::ux();
            self.toast(
                Tone::Danger,
                ux.snippet_problem_unknown.to_owned(),
                None,
                cx,
            );
            return;
        };
        self.copy_text(body, cx);
    }

    /// Offers one saved command to the terminal on screen (R6).
    ///
    /// Inserting types the body and submits nothing; running types it and sends one line
    /// break. Both go through the pane's own paste rule, so a multi-line or high-risk body
    /// is confirmed first and cancelling writes nothing. Without a terminal on screen
    /// nothing is created and nothing is reported as run: the window says what to open
    /// first.
    ///
    /// What the corner says follows what the pane actually did. A body that reached the
    /// pane is reported as inserted or sent; a body held behind the paste prompt is not,
    /// because nothing has been written yet and cancelling writes nothing — the prompt in
    /// the pane is the only place that completion can come from.
    ///
    /// `body` is the text to offer: a saved body, or one whose variables were filled in
    /// (R2).
    pub(super) fn offer_snippet_text_with_options(
        &mut self,
        body: String,
        execute: bool,
        send_mode: shellune_core::SnippetSendMode,
        line_delay_ms: u32,
        cx: &mut Context<Self>,
    ) {
        let ux = copy::ux();
        let pane = self
            .shows_terminal(self.workspace.destination())
            .then(|| self.active_pane().cloned())
            .flatten();
        let Some(pane) = pane else {
            self.toast(
                Tone::Warning,
                ux.snippet_no_terminal.to_owned(),
                Some(ux.snippet_no_terminal_body.to_owned()),
                cx,
            );
            return;
        };
        // A pane whose shell has ended keeps its last screen; typing into it would go
        // nowhere, so nothing is reported as inserted or run. A broadcasting pane is the
        // exception, as it is for typing and pasting: the other members of its group
        // that are connected still take the command (R1).
        let others_take_it = pane.read(cx).is_broadcasting()
            && self
                .active
                .and_then(|id| self.broadcast_group_of(id))
                .is_some_and(|group| self.broadcast_reach(group, cx).0 > 0);
        if !pane.read(cx).state().accepts_input() && !others_take_it {
            self.toast(
                Tone::Warning,
                ux.snippet_terminal_ended.to_owned(),
                Some(ux.snippet_terminal_ended_body.to_owned()),
                cx,
            );
            return;
        }
        let offer = pane.update(cx, |pane, cx| {
            pane.stage_snippet_with_options(&body, execute, send_mode, line_delay_ms, cx)
        });
        match offer {
            SnippetOffer::Written => {
                if self.tool == Some(Tool::Snippets) {
                    self.tool = None;
                    self.remember_tool_focus_pending = false;
                    self.snippet_panel.keep();
                    self.snippet_panel.end_edit();
                    self.focus_return = None;
                    self.pane_focus_pending = self.active;
                    self.monitor_sync_polling(true, cx);
                }
                self.settle_snippet_note(cx);
                let title = if execute {
                    ux.snippet_sent
                } else {
                    ux.snippet_inserted
                };
                self.toast(Tone::Positive, title, None, cx);
                cx.notify();
            }
            SnippetOffer::Waiting => {
                if self.tool == Some(Tool::Snippets) {
                    self.tool = None;
                    self.remember_tool_focus_pending = false;
                    self.snippet_panel.keep();
                    self.snippet_panel.end_edit();
                    self.monitor_sync_polling(true, cx);
                }
                // Nothing has been written: the corner points at the prompt instead of
                // reporting a command that did not go anywhere yet, and the note leaves
                // when the prompt is answered.
                self.settle_snippet_note(cx);
                let toast = self.toast(
                    Tone::Neutral,
                    ux.snippet_waiting.to_owned(),
                    Some(copy::fill(
                        ux.snippet_waiting_body,
                        &[(
                            "cancel",
                            self.workspace.locale().strings().terminal_paste_cancel,
                        )],
                    )),
                    cx,
                );
                if let Some(session) = self.active {
                    self.snippet_note = Some(SnippetNote {
                        session,
                        toast,
                        report_submission: execute,
                    });
                }
                cx.notify();
            }
            // A stored body with nothing in it cannot type anything, so nothing is claimed.
            SnippetOffer::Empty => {
                self.settle_snippet_note(cx);
                self.toast(
                    Tone::Warning,
                    ux.snippet_problem_body_empty.to_owned(),
                    None,
                    cx,
                );
            }
        }
    }

    /// Takes the "waiting for confirmation" note away, if one is up.
    pub(super) fn settle_snippet_note(&mut self, cx: &mut Context<Self>) {
        if let Some(note) = self.snippet_note.take() {
            self.dismiss_toast(note.toast, cx);
        }
    }

    /// Takes the note away as soon as the prompt it describes has been answered.
    ///
    /// The answer is given in the terminal — confirmed or cancelled — and the terminal is
    /// what holds the command, so the note leaves the corner with the prompt. What is left
    /// on screen is then the plain fact: a confirmed command is in the pane, and a
    /// cancelled one was never written.
    pub(super) fn settle_snippet_note_if_answered(&mut self, cx: &mut Context<Self>) {
        let Some(note) = self.snippet_note else {
            return;
        };
        let waiting = self
            .pane_for(note.session)
            .is_some_and(|pane| pane.read(cx).awaits_paste_confirmation());
        if !waiting {
            self.settle_snippet_note(cx);
        }
    }

    /// The keys the manager reads before its fields do.
    ///
    /// The list is walkable: Up and Down move the highlighted command and Enter inserts it
    /// (the safe of its two actions), so a command can be used without a pointer. Escape is
    /// the window's own "close what floats" action, which takes one layer at a time — the
    /// editor, then the deletion question, then the dialog — so a single press never throws
    /// a draft away.
    fn snippet_panel_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let secondary = event.keystroke.modifiers.number_of_modifiers() == 1
            && event.keystroke.modifiers.secondary();
        let plain = !event.keystroke.modifiers.modified();
        // While the editor is open, Cmd/Ctrl+Enter saves; other keys belong to its fields.
        if self.snippet_panel.is_editing() {
            if secondary && key == "enter" && self.snippets.can_write() {
                cx.stop_propagation();
                self.save_snippet_editor(cx);
            }
            return;
        }
        // A tag or folder filter with the keyboard takes its own keys first; what it
        // leaves (Up, Down, Enter...) works on the list as anywhere else in it.
        if let Some(filter) = self.focused_snippet_filter(window)
            && self.snippet_filter_key(filter, event, window, cx)
        {
            return;
        }
        let filtered = self.snippet_panel.results(&self.snippets);
        let len = filtered.len();
        let selected_id = filtered
            .get(self.snippet_panel.selected())
            .and_then(|&real_index| self.snippets.snippets().get(real_index))
            .map(shellune_core::Snippet::id);
        let search_focused = self
            .snippet_panel
            .search_field()
            .is_some_and(|field| field.read(cx).focus_handle().is_focused(window));
        match key {
            "down" => {
                cx.stop_propagation();
                self.snippet_panel.keep();
                self.snippet_panel.step(1, len);
                self.snippet_panel.scroll_to_selected();
                cx.notify();
            }
            "up" => {
                cx.stop_propagation();
                self.snippet_panel.keep();
                self.snippet_panel.step(-1, len);
                self.snippet_panel.scroll_to_selected();
                cx.notify();
            }
            "enter" if self.snippet_panel.pending_delete().is_none() => {
                cx.stop_propagation();
                if let Some(id) = selected_id {
                    self.use_snippet(id, secondary, cx);
                }
            }
            "n" if secondary && self.snippets.can_write() => {
                cx.stop_propagation();
                self.snippet_panel.keep();
                self.open_snippet_editor(None, cx);
            }
            "f2" if plain && self.snippets.can_write() => {
                if let Some(id) = selected_id {
                    cx.stop_propagation();
                    self.open_snippet_editor(Some(id), cx);
                }
            }
            "e" if secondary && self.snippets.can_write() => {
                if let Some(id) = selected_id {
                    cx.stop_propagation();
                    self.open_snippet_editor(Some(id), cx);
                }
            }
            "delete" if ((plain && !search_focused) || secondary) && self.snippets.can_write() => {
                if let Some(id) = selected_id {
                    cx.stop_propagation();
                    self.snippet_panel.ask_delete(id);
                    cx.notify();
                }
            }
            "backspace" if secondary && self.snippets.can_write() => {
                if let Some(id) = selected_id {
                    cx.stop_propagation();
                    self.snippet_panel.ask_delete(id);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// The manager: the list of saved commands, the editor and the deletion question.
    fn snippet_tool(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        close: impl Fn(&mut Self, &mut Context<Self>) + Clone + 'static,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let count = self.snippets.snippets().len();
        let editing = self.snippet_panel.is_editing();
        let close_header = close.clone();
        let (header, hint) = self.modal_header(
            Some(Icon::Terminal),
            ux.snippet_manage_title.to_owned(),
            None,
            "snippets.dialog.close",
            cx,
            move |this, cx| close_header(this, cx),
        );

        let mut body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::SNUG))
            .track_focus(&self.snippet_focus)
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                this.snippet_panel_key(event, window, cx);
            }));

        // A file that could not be read is named here, and no save is offered over it.
        if let Some(problem) = self.snippets.read_problem() {
            let path = self.snippets.store().path().display().to_string();
            let reason = copy::fill(ux.snippet_unreadable_body, &[("path", &path)]);
            body = body
                .child(self.notice_line(ux.snippet_unreadable_title.to_owned(), Tone::Danger))
                .child(
                    components::banner(Tone::Danger, metrics)
                        .debug_selector(|| "snippets.unreadable".to_owned())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(reason)),
                )
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(problem.to_owned())),
                );
        }
        if let Some(problem) = self.snippets.write_problem() {
            body = body.child(self.notice_line(
                copy::fill(ux.snippet_save_failed_detail, &[("reason", problem)]),
                Tone::Warning,
            ));
        }

        if let Some(editor) = self.snippet_panel.editor() {
            body = body.child(self.snippet_editor_form(editor, cx));
        } else {
            // An empty library says what to do next; a library that could not be read does
            // not, because its file is the thing to deal with and the banner above says so.
            if count == 0 && self.snippets.can_write() {
                body = body.child(
                    components::state_card_with_icon(
                        Tone::Neutral,
                        Some(Icon::Terminal),
                        ux.snippet_empty_title,
                        ux.snippet_empty_body,
                        None,
                        metrics,
                    )
                    .debug_selector(|| "snippets.empty".to_owned()),
                );
            }
            if count > 0 {
                body = body.child(self.command_workspace(window, cx));
            }
        }

        if editing || count == 0 {
            body = body.child(
                div()
                    .debug_selector(|| "snippets.storage".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.snippet_storage_note),
            );
        }

        let writable = self.snippets.can_write();
        let new_button = components::button_with_state(
            ux.snippet_new,
            Variant::Primary,
            if writable {
                components::ControlState::Resting
            } else {
                components::ControlState::Disabled
            },
            metrics,
        )
        .h(metrics.compact_control_height())
        .id("snippets.new")
        .debug_selector(|| "snippets.new".to_owned())
        .when(writable, |button| {
            button.on_click(cx.listener(|this, _event, _window, cx| {
                this.snippet_panel.keep();
                this.open_snippet_editor(None, cx);
            }))
        });
        let footer = (!editing).then(|| {
            let platform = Platform::current();
            let key = |suffix| {
                crate::app::keymap::keystroke_label(
                    &format!("{}-{suffix}", platform.keystroke_modifier()),
                    platform,
                )
            };
            let mut hint = copy::fill(
                ux.snippet_keys_hint,
                &[("run_key", &key("enter")), ("new_key", &key("n"))],
            );
            if self.snippet_list_tab_stops().len() > 1 {
                hint.push_str(" · ");
                hint.push_str(copy::snippet_vars_for(self.workspace.locale()).filter_keys);
            }
            components::modal_footer(metrics)
                .justify_between()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "snippets.keys.hint".to_owned())
                        .child(SharedString::from(hint)),
                )
                .child(new_button)
        });
        self.modal(
            window,
            "snippets.dialog",
            if count > 0 && !editing { 956.0 } else { 640.0 },
            ModalContent {
                header,
                subtitle: hint,
                body: body.into_any_element(),
                footer,
            },
        )
    }

    /// The manager's Tab ring while its list is shown: the search, then the tag filter
    /// and the folder filter when the library uses any (R2).
    pub(super) fn snippet_list_tab_stops(&self) -> Vec<TabStop> {
        if self.tool != Some(Tool::Snippets)
            || self.snippet_panel.is_editing()
            || self.snippets.snippets().is_empty()
        {
            return Vec::new();
        }
        let Some(search) = self.snippet_panel.search_field() else {
            return Vec::new();
        };
        let mut stops = vec![TabStop::Field(search.clone())];
        if self.snippet_filter_count(SnippetFilter::Tag) > 1 {
            stops.push(TabStop::Control(self.snippet_tag_focus.clone()));
        }
        if self.snippet_filter_count(SnippetFilter::Folder) > 1 {
            stops.push(TabStop::Control(self.snippet_folder_focus.clone()));
        }
        stops
    }

    /// The filter whose row has the keyboard, if one does.
    fn focused_snippet_filter(&self, window: &Window) -> Option<SnippetFilter> {
        if self.snippet_tag_focus.is_focused(window) {
            Some(SnippetFilter::Tag)
        } else if self.snippet_folder_focus.is_focused(window) {
            Some(SnippetFilter::Folder)
        } else {
            None
        }
    }

    /// The keyboard stop of one filter.
    fn snippet_filter_focus(&self, filter: SnippetFilter) -> &gpui::FocusHandle {
        match filter {
            SnippetFilter::Tag => &self.snippet_tag_focus,
            SnippetFilter::Folder => &self.snippet_folder_focus,
        }
    }

    /// How many choices a filter row offers, "all" included.
    fn snippet_filter_count(&self, filter: SnippetFilter) -> usize {
        1 + match filter {
            SnippetFilter::Tag => self.snippets.tags().len(),
            SnippetFilter::Folder => self.snippets.folders().len(),
        }
    }

    /// The choice a filter row has now: 0 is "all", then each tag or folder in the
    /// order the row draws them.
    fn snippet_filter_index(&self, filter: SnippetFilter) -> usize {
        match filter {
            SnippetFilter::Tag => self
                .snippet_panel
                .tag_filter()
                .map(str::to_lowercase)
                .and_then(|current| {
                    self.snippets
                        .tags()
                        .iter()
                        .position(|tag| tag.to_lowercase() == current)
                })
                .map_or(0, |index| index + 1),
            SnippetFilter::Folder => self
                .snippet_panel
                .folder_filter()
                .and_then(|current| {
                    self.snippets
                        .folders()
                        .iter()
                        .position(|folder| folder == current)
                })
                .map_or(0, |index| index + 1),
        }
    }

    /// Chooses the `index`th choice of a filter row (0 is "all").
    fn set_snippet_filter_index(&mut self, filter: SnippetFilter, index: usize) {
        match filter {
            SnippetFilter::Tag => {
                let tag = index
                    .checked_sub(1)
                    .and_then(|at| self.snippets.tags().get(at).cloned());
                self.snippet_panel.set_tag_filter(tag);
            }
            SnippetFilter::Folder => {
                let folder = index
                    .checked_sub(1)
                    .and_then(|at| self.snippets.folders().get(at).cloned());
                self.snippet_panel.set_folder_filter(folder);
            }
        }
    }

    /// A key on a filter row (R2): Left, Right, Home and End choose at once, as in a
    /// group of radio buttons, and Tab goes on round the manager. Up, Down and Enter are
    /// left to the list, so a filtered command is walked to and used without leaving
    /// the row. Returns whether the key was used.
    fn snippet_filter_key(
        &mut self,
        filter: SnippetFilter,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if matches!(event.keystroke.key.as_str(), "up" | "down") {
            return false;
        }
        let Some(key) = StopKey::of(event) else {
            return false;
        };
        match key {
            StopKey::Choose => false,
            StopKey::Tab { back } => {
                cx.stop_propagation();
                let stops = self.snippet_list_tab_stops();
                let handle = self.snippet_filter_focus(filter).clone();
                if let Some(index) = stops.iter().position(|stop| stop.is_control(&handle)) {
                    TabStop::step(&stops, index, back, window, cx);
                }
                cx.notify();
                true
            }
            moving => {
                cx.stop_propagation();
                let count = self.snippet_filter_count(filter);
                let next = moving.moved(self.snippet_filter_index(filter), count);
                self.set_snippet_filter_index(filter, next);
                self.snippet_panel.scroll_to_selected();
                cx.notify();
                true
            }
        }
    }

    /// The editor of one command: its name, its body and what to do with a refused draft.
    fn snippet_editor_form(&self, editor: &SnippetEditor, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let labels = copy::snippet_vars_for(self.workspace.locale());
        let form = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "snippet.editor".to_owned())
            .child(
                components::section_label(
                    if editor.is_new() {
                        ux.snippet_new
                    } else {
                        ux.snippet_edit_title
                    },
                    metrics,
                )
                .debug_selector(|| "snippet.editor.title".to_owned()),
            )
            .child(components::form_field(
                ux.snippet_field_name,
                div()
                    .h(metrics.control_height())
                    .debug_selector(|| "snippet.editor.name".to_owned())
                    .child(editor.name.clone()),
                1.0,
                components::FORM_FIELD_MIN_WIDTH,
                metrics,
            ))
            .child(components::form_field(
                ux.snippet_field_body,
                div()
                    .w_full()
                    .debug_selector(|| "snippet.editor.body".to_owned())
                    .child(editor.body.clone()),
                1.0,
                components::FORM_FIELD_MIN_WIDTH,
                metrics,
            ))
            // Variables are checked where they are written: the first broken one is
            // named with its line and column right under the command, and the ones that
            // work are listed, so the form they will open is no surprise (R2).
            .child(self.snippet_template_note(editor.body.read(cx).text()))
            .child(
                components::form_row(metrics)
                    .child(components::form_field(
                        labels.field_tags,
                        div()
                            .h(metrics.control_height())
                            .debug_selector(|| "snippet.editor.tags".to_owned())
                            .child(editor.tags.clone()),
                        1.0,
                        components::FORM_FIELD_MIN_WIDTH,
                        metrics,
                    ))
                    .child(components::form_field(
                        labels.field_folder,
                        div()
                            .h(metrics.control_height())
                            .debug_selector(|| "snippet.editor.folder".to_owned())
                            .child(editor.folder.clone()),
                        1.0,
                        components::FORM_FIELD_MIN_WIDTH,
                        metrics,
                    )),
            )
            .child(components::form_hint(labels.labels_hint, metrics))
            .child({
                let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
                let modes = shellune_core::SnippetSendMode::ALL;
                let mode_control = self.segments(
                    "snippet.editor.send_mode",
                    modes
                        .iter()
                        .map(|mode| {
                            let label = match mode {
                                shellune_core::SnippetSendMode::AllAtOnce => {
                                    ops.snippet_mode_all_at_once
                                }
                                shellune_core::SnippetSendMode::LineByLine => {
                                    ops.snippet_mode_line_by_line
                                }
                            };
                            (label.to_owned(), *mode == editor.send_mode)
                        })
                        .collect(),
                    cx,
                    move |view, index, cx| {
                        if let Some(editor) = view.snippet_panel.editor_mut() {
                            editor.send_mode = modes[index];
                        }
                        cx.notify();
                    },
                );
                let mut row = components::form_row(metrics).child(components::form_field(
                    ops.snippet_send_mode_label,
                    div().flex().child(mode_control),
                    1.0,
                    components::FORM_FIELD_MIN_WIDTH,
                    metrics,
                ));
                if editor.send_mode == shellune_core::SnippetSendMode::LineByLine {
                    row = row.child(components::form_field(
                        ops.snippet_line_delay_label,
                        div()
                            .h(metrics.control_height())
                            .debug_selector(|| "snippet.editor.line_delay".to_owned())
                            .child(editor.line_delay.clone()),
                        1.0,
                        components::FORM_FIELD_MIN_WIDTH,
                        metrics,
                    ));
                }
                row
            })
            .child(components::form_hint(
                {
                    let platform = Platform::current();
                    let save_key = crate::app::keymap::keystroke_label(
                        &format!("{}-enter", platform.keystroke_modifier()),
                        platform,
                    );
                    copy::fill(ux.snippet_editor_keys, &[("save_key", &save_key)])
                },
                metrics,
            ))
            // A draft that is already too long says so while it is being written: an empty
            // name or body is not reported before anything is typed, because a new command
            // starts empty on purpose.
            .children(
                crate::app::snippets::draft_problem(
                    editor.name.read(cx).text(),
                    editor.body.read(cx).text(),
                )
                .filter(|problem| {
                    !matches!(
                        problem,
                        shellune_core::SnippetProblem::EmptyName
                            | shellune_core::SnippetProblem::EmptyBody
                    )
                })
                .map(|problem| {
                    self.notice_line(
                        copy::snippet_problem_text(&problem, self.workspace.locale()),
                        Tone::Warning,
                    )
                    .debug_selector(|| "snippet.editor.limit".to_owned())
                }),
            )
            .children(
                editor
                    .problem
                    .as_ref()
                    .map(|problem| self.notice_line(problem.clone(), Tone::Danger)),
            );
        // A library whose file could not be read offers no save: the change would have
        // nowhere honest to go, and the banner above says which file to repair.
        let writable = self.snippets.can_write();
        let save = components::button_with_state(
            ux.snippet_save,
            Variant::Primary,
            if writable {
                components::ControlState::Resting
            } else {
                components::ControlState::Disabled
            },
            metrics,
        )
        .h(metrics.compact_control_height())
        .id("snippet.editor.save")
        .debug_selector(|| "snippet.editor.save".to_owned())
        .when(writable, |button| {
            button.on_click(cx.listener(|this, _event, _window, cx| {
                this.save_snippet_editor(cx);
            }))
        });
        let cancel = self.text_button(
            SharedString::from("snippet.editor.cancel"),
            ux.fwd_cancel,
            Variant::Ghost,
            cx,
            |this, cx| this.close_snippet_editor(cx),
        );
        form.child(
            div()
                .flex()
                .items_center()
                .w_full()
                .justify_end()
                .gap(metrics.space(spacing::TIGHT))
                .child(cancel)
                .child(save),
        )
    }

    /// What the editor says under a command about its variables (R2): the first broken
    /// `{{...}}` with its line and column, or the variables it asks for, or how to write
    /// one. How to write a literal `{{` stays in every one of them: it matters most once
    /// the command has variables or a broken one.
    fn snippet_template_note(&self, body: &str) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::snippet_vars_for(locale);
        if let Some(problem) = crate::app::snippets::template_problem(body) {
            return self
                .notice_line(
                    format!(
                        "{} {}",
                        copy::template_problem_text(&problem, body, locale),
                        strings.escape_hint
                    ),
                    Tone::Warning,
                )
                .debug_selector(|| "snippet.editor.template".to_owned());
        }
        let variables = crate::app::snippets::template_variables(body);
        if variables.is_empty() {
            return components::form_hint(strings.syntax_hint, metrics)
                .debug_selector(|| "snippet.editor.syntax".to_owned());
        }
        let names = variables
            .iter()
            .map(|variable| variable.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        components::form_hint(
            format!(
                "{} {}",
                copy::fill(strings.variables_found, &[("names", &names)]),
                strings.escape_hint
            ),
            metrics,
        )
        .debug_selector(|| "snippet.editor.variables".to_owned())
    }

    /// The question that stands between a command and its deletion.
    fn snippet_delete_question(&self, id: SnippetId, cx: &mut Context<Self>) -> Option<Div> {
        if self.snippet_panel.pending_delete() != Some(id) {
            return None;
        }
        let snippet = self.snippets.get(id)?;
        let metrics = self.metrics();
        let ux = copy::ux();
        let name = snippet.name().to_owned();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::TIGHT))
                .p(metrics.space(spacing::SNUG))
                .rounded(metrics.radius_small())
                .border_1()
                .border_color(theme::swatch(palette::DANGER))
                .bg(theme::swatch(palette::DANGER_TINT))
                .debug_selector(|| "snippet.delete.question".to_owned())
                .child(
                    div()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(ux.snippet_delete_title),
                )
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(SharedString::from(copy::fill(
                            ux.snippet_delete_body,
                            &[("name", &name)],
                        ))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .justify_end()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(self.text_button(
                            SharedString::from("snippet.delete.no"),
                            ux.snippet_delete_no,
                            Variant::Ghost,
                            cx,
                            |this, cx| {
                                this.snippet_panel.keep();
                                cx.notify();
                            },
                        ))
                        .child(self.text_button(
                            SharedString::from("snippet.delete.yes"),
                            ux.snippet_delete_yes,
                            Variant::Danger,
                            cx,
                            move |this, cx| this.confirm_snippet_delete(id, cx),
                        )),
                ),
        )
    }
}

/// A soft pulse for the step that is running: it says "working" without a bar that
/// claims a percentage nobody measured. Still when motion is reduced.
fn progress_pulse(metrics: theme::Metrics) -> AnyElement {
    let dot = div()
        .size(metrics.scale(PULSE_DOT_SIZE))
        .rounded_full()
        .bg(theme::swatch(palette::ACCENT));
    if theme::motion_allowed() {
        gpui::AnimationExt::with_animation(
            dot,
            "remote.progress.pulse",
            gpui::Animation::new(theme::Motion::PULSE)
                .repeat()
                .with_easing(gpui::pulsating_between(0.35, 1.0)),
            |dot, delta| dot.opacity(delta),
        )
        .into_any_element()
    } else {
        dot.into_any_element()
    }
}

// ---------------------------------------------------------------------------
// The drop-down picker (ADR-2) and the code buttons of rendered Markdown (ADR-1).
// ---------------------------------------------------------------------------

/// A picker shows its search field from this many choices on: a short list is read
/// at a glance, a long one is narrowed by typing.
pub(crate) const PICKER_SEARCH_FROM: usize = 8;

/// The width of a picker's card, before zoom.
const PICKER_WIDTH: f32 = 280.0;

/// How many rows a picker shows before its list scrolls.
const PICKER_ROWS: f32 = 8.0;

/// Which drop-down is open. Only one is open at a time, wherever it is drawn (ADR-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// The panels adopt the picker one by one; until each does, its kind is only named.
#[allow(dead_code)]
pub(crate) enum PickerKind {
    /// The AI panel's provider.
    AiProvider,
    /// The AI panel's conversation thread switcher.
    AiThread,
    /// The AI panel's "+ Attach" menu.
    AiAttach,
    /// The AI panel's conversation menu: rename, delete and clear the conversation,
    /// Enter to send and the provider settings.
    AiMore,
    /// Where an AI reply (by message index) is saved: a new note, reviewed first or
    /// saved at once, or appended to one of the notes.
    AiSaveNote(usize),
    /// Every action of an AI reply (by message index) and of its code blocks, for the
    /// keyboard: the transcript opens it with Enter on the reply it is on.
    AiReplyActions(usize),
    /// A question's actions (by message index) for the keyboard: edit and resend, and
    /// copy (R7).
    AiUserMessage(usize),
    /// The More menu of a code block in an AI reply, by message index and block index:
    /// save as a snippet or a note (R8).
    AiCodeMore(usize, usize),
    /// Host picker for AI per-host system rules in Settings (R2).
    AiHostRule,
    /// The notes list's group filter.
    NotesGroupFilter,
    /// The notes list's tag filter.
    NotesTagFilter,
    /// The notes list's sort order.
    NotesSort,
    /// The note detail's more-actions menu (Duplicate, Export .md).
    NotesDetailMore(shellune_core::NoteId),
    /// The note editor's scope.
    NotesEditorScope,
    /// The new scope of a note whose host or group is gone.
    NotesRebind(shellune_core::NoteId),
    /// The note editor's built-in + custom templates menu (R5).
    NotesTemplates,
    /// The note editor's insert-saved-snippet menu (R6).
    NotesInsertSnippet,
    /// The note editor's grouped secondary Markdown formatting & insert menu (R8).
    NotesFormatMore,
    /// The notes list bulk import/export actions menu (R5).
    NotesBulkActions,
    /// The picker the tests drive directly.
    #[cfg(test)]
    Probe,
}

impl PickerKind {
    /// Whether the picker always has a search field, however few its choices: a menu
    /// whose list grows with the user's data (context to attach, notes to append to)
    /// is narrowed by typing from the first entry on.
    #[must_use]
    pub(crate) fn always_searchable(self) -> bool {
        matches!(
            self,
            Self::AiProvider
                | Self::AiAttach
                | Self::AiSaveNote(_)
                | Self::AiReplyActions(_)
                | Self::AiHostRule
                | Self::NotesInsertSnippet
        )
    }
}

/// One choice of a picker.
#[derive(Clone, Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct PickerItem {
    /// The name a test finds the row by.
    pub selector: SharedString,
    /// The words of the choice.
    pub label: SharedString,
    /// A quieter second part: a model, a host's address, an update time.
    pub detail: Option<SharedString>,
    /// An icon before the words.
    pub icon: Option<Icon>,
    /// A short state at the end of the row, in its tone: a command's exit status.
    pub badge: Option<(SharedString, Tone)>,
    /// Whether this is the value in force; it carries a tick.
    pub chosen: bool,
    /// Whether the choice can be taken now.
    pub enabled: bool,
    /// Optional section heading drawn above the first visible item of a group.
    pub group: Option<SharedString>,
    search_alias: Option<SharedString>,
    /// Whether a label too long for the card goes on in a second line instead of being cut.
    wraps: bool,
    /// Optional tooltip shown on hover (for disabled explanations or extra context).
    pub tooltip: Option<SharedString>,
}

// The builders are used as the panels adopt the picker.
#[allow(dead_code)]
impl PickerItem {
    /// A choice named `selector` that reads `label`.
    pub fn new(selector: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            selector: selector.into(),
            label: label.into(),
            detail: None,
            icon: None,
            badge: None,
            chosen: false,
            enabled: true,
            group: None,
            search_alias: None,
            wraps: false,
            tooltip: None,
        }
    }

    /// The same choice with a short state at its end.
    #[must_use]
    pub fn badge(mut self, label: impl Into<SharedString>, tone: Tone) -> Self {
        self.badge = Some((label.into(), tone));
        self
    }

    /// The same choice with a quieter second part.
    #[must_use]
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// The same choice with an icon.
    #[must_use]
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// The same choice, marked as the value in force or not.
    #[must_use]
    pub fn chosen(mut self, chosen: bool) -> Self {
        self.chosen = chosen;
        self
    }

    /// The same choice, available or not.
    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Places this choice under section heading `group`.
    #[must_use]
    pub fn group(mut self, group: impl Into<SharedString>) -> Self {
        self.group = Some(group.into());
        self
    }

    /// Additional searchable text that need not be repeated in the list.
    #[must_use]
    pub fn search_alias(mut self, alias: impl Into<SharedString>) -> Self {
        self.search_alias = Some(alias.into());
        self
    }

    /// Draws the whole label, on more lines where one is too short: for the window's own
    /// words, which are not to be cut as a host's or a note's name is (R7).
    #[must_use]
    pub fn wrapping(mut self) -> Self {
        self.wraps = true;
        self
    }

    /// Attaches a hover tooltip explaining this choice (or why it is disabled).
    #[must_use]
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }
}

/// The choices of `items` a search keeps, as indices in order: every word of the
/// search has to be in the label, detail, badge, or group, ignoring case.
#[must_use]
pub(crate) fn picker_matches(items: &[PickerItem], query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            if words.is_empty() {
                return true;
            }
            let mut haystack = item.label.to_lowercase();
            if let Some(alias) = &item.search_alias {
                haystack.push(' ');
                haystack.push_str(&alias.to_lowercase());
            }
            if let Some(detail) = &item.detail {
                haystack.push(' ');
                haystack.push_str(&detail.to_lowercase());
            }
            if let Some((badge, _)) = &item.badge {
                haystack.push(' ');
                haystack.push_str(&badge.to_lowercase());
            }
            if let Some(group) = &item.group {
                haystack.push(' ');
                haystack.push_str(&group.to_lowercase());
            }
            words.iter().all(|word| haystack.contains(word.as_str()))
        })
        .map(|(index, _)| index)
        .collect()
}

/// Resolves `current` (a raw highlight index into `visible`) to an enabled row in
/// `visible`: keeps `current` when it is in range and enabled, otherwise picks the
/// next enabled row forward, falling back to the nearest enabled row before it.
#[must_use]
pub(crate) fn picker_resolve_highlight(
    items: &[PickerItem],
    visible: &[usize],
    current: usize,
) -> Option<usize> {
    if visible.is_empty() {
        return None;
    }
    let clamped = current.min(visible.len() - 1);
    if items[visible[clamped]].enabled {
        return Some(clamped);
    }
    (clamped + 1..visible.len())
        .find(|&row| items[visible[row]].enabled)
        .or_else(|| (0..clamped).rev().find(|&row| items[visible[row]].enabled))
}

/// Moves the picker highlight from `current` to the next (`down == true`) or
/// previous (`down == false`) enabled row in `visible`, skipping disabled rows
/// and clamping at the first/last enabled row.
#[must_use]
pub(crate) fn picker_step_highlight(
    items: &[PickerItem],
    visible: &[usize],
    current: usize,
    down: bool,
) -> Option<usize> {
    let active = picker_resolve_highlight(items, visible, current)?;
    if down {
        (active + 1..visible.len())
            .find(|&row| items[visible[row]].enabled)
            .or(Some(active))
    } else {
        (0..active)
            .rev()
            .find(|&row| items[visible[row]].enabled)
            .or(Some(active))
    }
}

/// Maps `target_row` (an index into `visible`) to its actual child index inside
/// `picker.options`, counting any group-header elements inserted before it.
#[must_use]
pub(crate) fn picker_child_index(
    items: &[PickerItem],
    visible: &[usize],
    target_row: usize,
) -> usize {
    let mut child_idx = 0usize;
    let mut last_group: Option<&SharedString> = None;
    for (row, &index) in visible.iter().enumerate() {
        let group = items[index].group.as_ref();
        if group != last_group {
            if group.is_some() {
                child_idx += 1;
            }
            last_group = group;
        }
        if row == target_row {
            return child_idx;
        }
        child_idx += 1;
    }
    child_idx
}

/// What a pick does: the view, and the index of the item in the list it was given.
type PickHandler = Rc<dyn Fn(&mut ShelluneView, usize, &mut Window, &mut Context<ShelluneView>)>;

/// The open picker (ADR-2).
pub(crate) struct OpenPicker {
    kind: PickerKind,
    /// The search field; drawn only for a long list.
    query: gpui::Entity<TextField>,
    /// The search the list was last narrowed by: a new phrase marks the first row.
    phrase: String,
    /// The row Enter takes, as an index into the narrowed list.
    highlight: usize,
    scroll: gpui::ScrollHandle,
    models_scroll: gpui::UniformListScrollHandle,
    pub(super) model_catalog: std::cell::OnceCell<super::ai::ModelCatalog>,
    /// Holds the keyboard when there is no search field.
    focus: gpui::FocusHandle,
    /// What had the keyboard before the picker opened, which gets it back.
    return_focus: Option<gpui::FocusHandle>,
    /// Whether the last frame drew the picker. One whose place is gone (its panel
    /// closed) is dropped instead of spending an Escape.
    drawn: Rc<std::cell::Cell<bool>>,
    /// Whether the last frame drew the search field, and the rows it drew.
    #[cfg(test)]
    drawn_rows: std::cell::RefCell<(bool, Vec<String>)>,
}

impl OpenPicker {
    /// Marks the picker as not drawn yet in the frame that is starting.
    pub(super) fn begin_frame(&self) {
        self.drawn.set(false);
    }

    /// Whether the last frame drew the picker.
    pub(super) fn was_drawn(&self) -> bool {
        self.drawn.get()
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl ShelluneView {
    /// Whether the picker of `kind` is open.
    pub(crate) fn picker_is_open(&self, kind: PickerKind) -> bool {
        self.open_picker
            .as_ref()
            .is_some_and(|picker| picker.kind == kind)
    }

    /// Which picker is open, if any.
    pub(crate) fn open_picker_kind(&self) -> Option<PickerKind> {
        self.open_picker.as_ref().map(|picker| picker.kind)
    }

    /// Opens the picker of `kind` over `count` choices, or closes it when it is open.
    /// Any other open picker closes: one is open at a time.
    pub(crate) fn toggle_picker(
        &mut self,
        kind: PickerKind,
        count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.picker_is_open(kind) {
            self.close_picker(window, cx);
            return;
        }
        let return_focus = match self.open_picker.take() {
            Some(previous) => previous.return_focus,
            None => window.focused(cx),
        };
        let placeholder = match (kind, self.workspace.locale()) {
            (PickerKind::AiProvider, copy::Locale::Chinese) => "搜索模型或供应商",
            (PickerKind::AiProvider, _) => "Search models or providers",
            (_, locale) => copy::shared_for(locale).picker_search,
        };
        let query = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_clearable(kind == PickerKind::AiProvider, cx);
            field.set_leading_icon(Icon::Search, cx);
            field
        });
        cx.observe(&query, |this, query, cx| {
            let text = query.read(cx).text().to_owned();
            if let Some(picker) = this.open_picker.as_mut()
                && picker.query == query
                && picker.phrase != text
            {
                picker.phrase = text;
                picker.highlight = 0;
                picker.scroll.scroll_to_item(0);
                picker
                    .models_scroll
                    .scroll_to_item(0, gpui::ScrollStrategy::Top);
            }
            cx.notify();
        })
        .detach();
        let focus = cx.focus_handle();
        if count >= PICKER_SEARCH_FROM || kind.always_searchable() {
            window.focus(query.read(cx).focus_handle());
        } else {
            window.focus(&focus);
        }
        self.open_picker = Some(OpenPicker {
            kind,
            query,
            phrase: String::new(),
            highlight: 0,
            scroll: gpui::ScrollHandle::new(),
            models_scroll: Default::default(),
            model_catalog: Default::default(),
            focus,
            return_focus,
            drawn: Rc::new(std::cell::Cell::new(true)),
            #[cfg(test)]
            drawn_rows: std::cell::RefCell::new((false, Vec::new())),
        });
        cx.notify();
    }

    /// Closes the open picker and gives the keyboard back to what had it.
    pub(crate) fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(picker) = self.open_picker.take() {
            match picker.return_focus {
                Some(handle) => window.focus(&handle),
                None => window.focus(&self.root_focus),
            }
            cx.notify();
        }
    }

    /// Escape's step for the picker: closes it when it is on screen. One left open
    /// by a panel that has gone is dropped without spending the key.
    pub(super) fn dismiss_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let drawn = self.open_picker.as_ref().is_some_and(OpenPicker::was_drawn);
        if drawn {
            self.close_picker(window, cx);
        } else {
            self.open_picker = None;
        }
        drawn
    }

    /// Takes the choice at `index` of `items`: closes the picker, then does the pick.
    fn take_pick(
        &mut self,
        items: &[PickerItem],
        index: usize,
        on_pick: &PickHandler,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !items.get(index).is_some_and(|item| item.enabled) {
            return;
        }
        self.close_picker(window, cx);
        on_pick(self, index, window, cx);
        cx.notify();
    }

    /// Up and Down move the mark through the narrowed list, Enter takes the marked
    /// row. Escape is the window's: it closes the topmost layer, which is this.
    fn picker_key(
        &mut self,
        event: &KeyDownEvent,
        items: &[PickerItem],
        on_pick: &PickHandler,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.number_of_modifiers() != 0 {
            return;
        }
        let Some(picker) = self.open_picker.as_mut() else {
            return;
        };
        let visible = picker_matches(items, picker.query.read(cx).text());
        match event.keystroke.key.as_str() {
            "down" => {
                if let Some(next) = picker_step_highlight(items, &visible, picker.highlight, true) {
                    picker.highlight = next;
                    if picker.kind == PickerKind::AiProvider {
                        picker
                            .models_scroll
                            .scroll_to_item(next, gpui::ScrollStrategy::Center);
                    } else {
                        picker
                            .scroll
                            .scroll_to_item(picker_child_index(items, &visible, next));
                    }
                }
            }
            "up" => {
                if let Some(next) = picker_step_highlight(items, &visible, picker.highlight, false)
                {
                    picker.highlight = next;
                    if picker.kind == PickerKind::AiProvider {
                        picker
                            .models_scroll
                            .scroll_to_item(next, gpui::ScrollStrategy::Center);
                    } else {
                        picker
                            .scroll
                            .scroll_to_item(picker_child_index(items, &visible, next));
                    }
                }
            }
            "enter" => {
                if let Some(row) = picker_resolve_highlight(items, &visible, picker.highlight) {
                    let index = visible[row];
                    self.take_pick(items, index, on_pick, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// A drop-down: a [`components::select_trigger`] named `selector` that opens the
    /// picker of `kind` over `items`, drawn under it while open. `on_pick` gets the
    /// index of the item taken.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn select_control(
        &self,
        kind: PickerKind,
        selector: &'static str,
        label: impl Into<SharedString>,
        sublabel: Option<SharedString>,
        enabled: bool,
        items: Vec<PickerItem>,
        on_pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        self.select_control_styled(
            kind,
            selector,
            label,
            sublabel,
            enabled,
            components::TriggerShape::default(),
            None,
            items,
            on_pick,
            cx,
        )
    }

    /// [`Self::select_control`] with the trigger drawn in a [`components::TriggerShape`]
    /// (quiet, or giving way label first) and, when it is closed, an optional tooltip
    /// that names the whole value a short row may cut. The trigger's parts are named
    /// `<selector>.label` and `<selector>.detail`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn select_control_styled(
        &self,
        kind: PickerKind,
        selector: &'static str,
        label: impl Into<SharedString>,
        sublabel: Option<SharedString>,
        enabled: bool,
        shape: components::TriggerShape,
        tooltip: Option<SharedString>,
        items: impl Into<Rc<Vec<PickerItem>>>,
        on_pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let open = self.picker_is_open(kind);
        let items = items.into();
        let count = items.len();
        let shape = components::TriggerShape {
            parts: Some(selector),
            ..shape
        };
        let trigger = components::select_trigger(label, sublabel, open, enabled, shape, metrics)
            .id(selector)
            .debug_selector(move || selector.to_owned())
            .when_some(tooltip.filter(|_| !open), |trigger, tooltip| {
                trigger.tooltip(components::tooltip(tooltip))
            })
            .when(enabled, |trigger| {
                trigger.on_click(cx.listener(move |this, _event, window, cx| {
                    cx.stop_propagation();
                    this.toggle_picker(kind, count, window, cx);
                }))
            });
        div()
            .relative()
            .flex()
            .min_w_0()
            .child(trigger)
            .children(self.picker_popover(kind, items, on_pick, cx))
    }

    /// The picker of `kind`, when it is the open one: a card under the element it is
    /// placed after, over a backdrop that closes it on a press anywhere else. The
    /// caller puts it in a `relative` container right after its trigger.
    pub(crate) fn picker_popover(
        &self,
        kind: PickerKind,
        items: impl Into<Rc<Vec<PickerItem>>>,
        on_pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let picker = self
            .open_picker
            .as_ref()
            .filter(|picker| picker.kind == kind)?;
        picker.drawn.set(true);
        let metrics = self.metrics();
        let strings = copy::shared_for(self.workspace.locale());
        let on_pick: PickHandler = Rc::new(on_pick);
        let items = items.into();
        let searchable = items.len() >= PICKER_SEARCH_FROM || kind.always_searchable();
        let query = picker.query.read(cx).text().to_owned();
        let visible = picker_matches(&items, &query);
        #[cfg(test)]
        picker.drawn_rows.replace((
            searchable,
            visible
                .iter()
                .map(|&index| items[index].selector.to_string())
                .collect(),
        ));
        let marked = picker_resolve_highlight(&items, &visible, picker.highlight);
        let row_height = metrics.compact_control_height();

        let is_model = kind == PickerKind::AiProvider;
        let zh = self.workspace.locale() == copy::Locale::Chinese;
        let mut list = div()
            .id("picker.options")
            .debug_selector(|| "picker.options".to_owned())
            .flex()
            .flex_col()
            .gap(px(components::HAIRLINE_WIDTH))
            .max_h(
                (row_height * PICKER_ROWS + px(components::HAIRLINE_WIDTH) * (PICKER_ROWS - 1.0))
                    .min((self.viewport_height - row_height * 5.0).max(row_height)),
            )
            .overflow_y_scroll()
            .track_scroll(&picker.scroll);
        let weak = cx.entity().downgrade();
        let draw_entry = {
            let items = items.clone();
            let on_pick = on_pick.clone();
            move |row: usize, index: usize| {
                let item = &items[index];
                let selected = marked == Some(row);
                let enabled = item.enabled;
                let hover = theme::swatch(palette::SURFACE_HOVER);
                let ink = theme::swatch(if enabled {
                    palette::TEXT_PRIMARY
                } else {
                    palette::TEXT_MUTED
                });
                let selector = item.selector.clone();
                let mut entry =
                    div()
                        .id(item.selector.clone())
                        .debug_selector(move || selector.to_string())
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.space(spacing::TIGHT))
                        .map(|entry| {
                            if item.wraps {
                                entry.min_h(row_height).py(metrics.space(spacing::HAIRLINE))
                            } else {
                                entry.h(row_height)
                            }
                        })
                        .px(metrics.space(spacing::TIGHT))
                        .rounded(metrics.radius_small())
                        .text_size(metrics.label_size())
                        .text_color(ink)
                        .when(selected && enabled, |entry| {
                            entry.bg(theme::swatch(palette::SURFACE_SELECTED))
                        })
                        .when(enabled && !selected, |entry| {
                            entry.hover(move |style| style.bg(hover))
                        })
                        .when_some(item.tooltip.clone(), |entry, tip| {
                            entry.tooltip(components::tooltip(tip))
                        })
                        .children(
                            item.icon
                                .map(|icon| icons::icon(icon, metrics.small_icon_size(), ink)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .map(|label| {
                                    if item.wraps {
                                        label.flex_1().whitespace_normal()
                                    } else {
                                        label.flex_shrink().truncate()
                                    }
                                })
                                .debug_selector({
                                    let selector = item.selector.clone();
                                    move || format!("{selector}.label")
                                })
                                .child(item.label.clone()),
                        )
                        .children(item.detail.clone().map(|detail| {
                            let selector = item.selector.clone();
                            div()
                                .debug_selector(move || format!("{selector}.detail"))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(detail)
                        }))
                        .when(item.detail.is_none() && !item.wraps, |entry| {
                            entry.child(div().flex_1())
                        })
                        .children(item.badge.clone().map(|(label, tone)| {
                            components::chip(label, tone, metrics).flex_none()
                        }))
                        .when(item.chosen, |entry| {
                            entry.child(icons::icon(
                                Icon::Check,
                                metrics.small_icon_size(),
                                theme::swatch(palette::ACCENT),
                            ))
                        });
                if enabled {
                    let items = items.clone();
                    let on_pick = on_pick.clone();
                    let weak = weak.clone();
                    entry = entry.cursor_pointer().on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let _ = weak.update(cx, |this, cx| {
                            this.take_pick(&items, index, &on_pick, window, cx)
                        });
                    });
                }
                entry
            }
        };
        let empty = visible.is_empty();
        let list = if is_model && !empty {
            let count = visible.len();
            gpui::uniform_list("picker.options", count, move |range, _, _| {
                range.map(|row| draw_entry(row, visible[row])).collect()
            })
            .track_scroll(picker.models_scroll.clone())
            .debug_selector(|| "picker.options".to_owned())
            .w_full()
            .h((row_height * (count as f32).min(PICKER_ROWS))
                .min((self.viewport_height - row_height * 5.).max(row_height)))
            .into_any_element()
        } else {
            let mut last_group: Option<&SharedString> = None;
            for (row, &index) in visible.iter().enumerate() {
                let item = &items[index];
                if item.group.as_ref() != last_group {
                    if let Some(group) = item.group.as_ref() {
                        let group_label = group.clone();
                        list = list.child(
                            div()
                                .debug_selector(move || format!("picker.group.{row}"))
                                .flex_none()
                                .px(metrics.space(spacing::TIGHT))
                                .pt(metrics.space(if row == 0 {
                                    spacing::HALF
                                } else {
                                    spacing::TIGHT
                                }))
                                .pb(metrics.space(spacing::HALF))
                                .when(row > 0, |header| {
                                    header
                                        .mt(metrics.space(spacing::HALF))
                                        .border_t_1()
                                        .border_color(theme::swatch(palette::BORDER))
                                })
                                .text_size(metrics.caption_size())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(group_label),
                        );
                    }
                    last_group = item.group.as_ref();
                }
                list = list.child(draw_entry(row, index));
            }
            list.into_any_element()
        };
        let none = empty.then(|| {
            div()
                .debug_selector(|| "picker.none".to_owned())
                .px(metrics.space(spacing::TIGHT))
                .py(metrics.space(spacing::TIGHT))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(if items.is_empty() {
                    strings.picker_empty
                } else {
                    strings.picker_no_match
                })
        });
        let keys_items = items.clone();
        let keys_pick = on_pick.clone();
        let card = components::menu_card("picker.card", metrics)
            .id("picker.card")
            .track_focus(&picker.focus)
            .occlude()
            .w(metrics
                .scale(if is_model { 340.0 } else { PICKER_WIDTH })
                .min(self.viewport_width - metrics.space(spacing::BASE)))
            .gap(metrics.space(spacing::HAIRLINE))
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.picker_key(event, &keys_items, &keys_pick, window, cx);
            }))
            .when(is_model, |card| {
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(metrics.space(spacing::TIGHT))
                        .debug_selector(|| "ai.model.heading".to_owned())
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(if zh { "切换模型" } else { "Switch model" })
                        .child(div().flex_1())
                        .child(
                            components::compact_button(
                                if zh { "+ 供应商" } else { "+ Provider" },
                                Variant::Ghost,
                                metrics,
                            )
                            .id("ai.model.add")
                            .debug_selector(|| "ai.model.add".into())
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_chat_models(true, window, cx);
                                },
                            )),
                        )
                        .child(
                            components::compact_button(
                                if zh { "管理模型" } else { "Manage models" },
                                Variant::Ghost,
                                metrics,
                            )
                            .id("ai.model.manage")
                            .debug_selector(|| "ai.model.manage".to_owned())
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_chat_models(false, window, cx);
                                },
                            )),
                        ),
                )
            })
            .when(searchable, |card| {
                card.child(
                    div()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .debug_selector(|| "picker.search".to_owned())
                        .child(picker.query.clone()),
                )
            })
            .children(none)
            .when(!empty, |card| card.child(list))
            .when(searchable, |card| {
                card.child(
                    div()
                        .px(metrics.space(spacing::TIGHT))
                        .py(metrics.space(spacing::HAIRLINE))
                        .border_t_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(strings.picker_keys),
                )
            });
        let viewport = gpui::size(self.viewport_width, self.viewport_height);
        let backdrop = gpui::deferred(
            gpui::anchored().position(gpui::Point::default()).child(
                div()
                    .id("picker.backdrop")
                    .debug_selector(|| "picker.backdrop".to_owned())
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_any_mouse_down(cx.listener(|this, _event, window, cx| {
                        this.close_picker(window, cx);
                    })),
            ),
        )
        .with_priority(2);
        let floating = gpui::deferred(
            gpui::anchored()
                .when(is_model, |anchored| {
                    anchored.anchor(gpui::Corner::BottomLeft)
                })
                .snap_to_window_with_margin(metrics.space(spacing::TIGHT))
                .child(components::menu_enter(card, "picker.enter")),
        )
        .with_priority(3);
        Some(
            div()
                .absolute()
                .when(is_model, |anchor| {
                    anchor.bottom_full().mb(metrics.space(spacing::HALF))
                })
                .when(!is_model, |anchor| {
                    anchor.top_full().mt(metrics.space(spacing::HALF))
                })
                .left_0()
                .child(backdrop)
                .child(floating)
                .into_any_element(),
        )
    }

    /// The buttons of the code blocks a rendered reply or note shows: Copy puts the
    /// Builds shared Markdown options with code actions, partial text selection,
    /// transient copy feedback, and right-click safe link copying (ADR-2).
    pub(crate) fn markdown_options(
        &self,
        prefix: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> crate::app::markdown::MarkdownOptions {
        let prefix: SharedString = prefix.into();
        let view = cx.entity().downgrade();
        crate::app::markdown::MarkdownOptions::new(prefix.clone(), self.workspace.locale())
            .with_actions(self.markdown_code_actions_for(prefix, cx))
            .with_selection(self.markdown_selection.clone())
            .with_copied_key(self.active_copied_feedback())
            .with_on_copy_link(Rc::new(move |url, _window, cx| {
                let _ = view.update(cx, |view, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
                    view.toast(
                        Tone::Positive,
                        copy::shared_for(view.workspace.locale()).md_link_copied,
                        Some(url),
                        cx,
                    );
                });
            }))
    }

    /// Code block buttons for a document prefixed with `prefix`, wiring transient copy
    /// feedback directly onto `{prefix}.code.copy.{index}`.
    pub(crate) fn markdown_code_actions_for(
        &self,
        prefix: SharedString,
        cx: &mut Context<Self>,
    ) -> crate::app::markdown::CodeActions {
        use crate::app::markdown::{CodeAction, CodeActions};
        let live_terminal = self
            .shows_terminal(self.workspace.destination())
            .then(|| self.active_pane())
            .flatten()
            .is_some_and(|pane| pane.read(cx).is_live());
        let view = cx.entity().downgrade();
        CodeActions {
            live_terminal,
            allow_save_snippet: false,
            allow_save_note: false,
            on_action: Rc::new(move |action, block, _window, cx| {
                let code = block.code.clone();
                let copy_key = SharedString::from(format!("{prefix}.code.copy.{}", block.index));
                let _ = view.update(cx, |view, cx| match action {
                    CodeAction::Copy => view.copy_text_with_feedback(code, copy_key, cx),
                    CodeAction::Insert => {
                        view.stage_terminal_command_or_template(&code, false, false, cx)
                    }
                    CodeAction::Run => {
                        view.stage_terminal_command_or_template(&code, true, true, cx)
                    }
                    CodeAction::SaveSnippet => view.open_snippet_editor_prefilled(&code, cx),
                    CodeAction::SaveNote => view.open_note_draft_from_terminal_selection(code, cx),
                });
            }),
        }
    }

    /// code on the clipboard; Insert types it into the active terminal; Run runs it
    /// there behind the terminal's own confirmation, always (ADR-1).
    #[allow(dead_code)]
    pub(crate) fn markdown_code_actions(
        &self,
        cx: &mut Context<Self>,
    ) -> crate::app::markdown::CodeActions {
        self.markdown_code_actions_for(SharedString::from("md"), cx)
    }

    /// The picker the tests drive: a drop-down over `count` choices drawn above the
    /// page, which records what is picked.
    #[cfg(test)]
    pub(super) fn picker_probe(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.picker_probe.as_ref()?.count;
        let items = (0..count)
            .map(|index| {
                let name = if index % 2 == 0 { "alpha" } else { "bravo" };
                PickerItem::new(
                    format!("picker.probe.item.{index}"),
                    format!("{name} {index}"),
                )
                .detail(format!("host-{index}.example"))
            })
            .collect();
        Some(
            div()
                .absolute()
                .top(px(48.0))
                .left(px(48.0))
                .occlude()
                .child(self.select_control(
                    PickerKind::Probe,
                    "picker.probe.trigger",
                    "Probe",
                    None,
                    true,
                    items,
                    |this, index, _window, cx| {
                        if let Some(probe) = this.picker_probe.as_mut() {
                            probe.picked.push(index);
                        }
                        cx.notify();
                    },
                    cx,
                ))
                .into_any_element(),
        )
    }

    /// The Markdown the tests draw through the shared renderer, with code buttons: the
    /// icon toolbar, or the labelled one of an AI reply at the width a test chose.
    #[cfg(test)]
    pub(super) fn markdown_probe(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let source = self.markdown_probe.as_ref()?;
        let blocks = shellune_core::parse_markdown(source);
        let labeled = LABELED_MARKDOWN_PROBE.with(std::cell::Cell::get);
        let mut options = self.markdown_options("probe", cx);
        if labeled.is_some() {
            options = options.with_labeled_code_toolbar(crate::app::markdown::LabeledCodeToolbar {
                target: Some(SharedString::from("probe")),
                on_more: Rc::new(|_, _, _| {}),
                open_more: None,
            });
        }
        Some(
            div()
                .absolute()
                .top(px(120.0))
                .left(px(48.0))
                .w(px(labeled.unwrap_or(480.0)))
                .occlude()
                .debug_selector(|| "probe.markdown".to_owned())
                .child(crate::app::markdown::render_markdown(
                    &blocks,
                    &options,
                    self.metrics(),
                ))
                .into_any_element(),
        )
    }

    /// Draws `source` through the shared Markdown renderer, for a test.
    #[cfg(test)]
    pub(crate) fn show_markdown_probe_for_test(&mut self, source: &str, cx: &mut Context<Self>) {
        LABELED_MARKDOWN_PROBE.with(|probe| probe.set(None));
        self.markdown_probe = Some(source.to_owned());
        cx.notify();
    }

    /// Draws `source` through the shared Markdown renderer `width` wide, with the
    /// labelled code toolbar of an AI reply, for a test.
    #[cfg(test)]
    pub(crate) fn show_labeled_markdown_probe_for_test(
        &mut self,
        source: &str,
        width: f32,
        cx: &mut Context<Self>,
    ) {
        LABELED_MARKDOWN_PROBE.with(|probe| probe.set(Some(width)));
        self.markdown_probe = Some(source.to_owned());
        cx.notify();
    }

    /// The Markdown probe is not drawn outside the tests.
    #[cfg(not(test))]
    pub(super) fn markdown_probe(&self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// The probe's picker is not drawn outside the tests.
    #[cfg(not(test))]
    pub(super) fn picker_probe(&self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// Draws the probe picker over `count` choices, for a test.
    #[cfg(test)]
    pub(crate) fn show_picker_probe_for_test(&mut self, count: usize, cx: &mut Context<Self>) {
        self.picker_probe = Some(PickerProbe {
            count,
            picked: Vec::new(),
        });
        cx.notify();
    }

    /// Whether any picker is open, for a test.
    #[cfg(test)]
    pub(crate) fn picker_open_for_test(&self) -> bool {
        self.open_picker.is_some()
    }

    /// Whether the open picker drew its search field, and the selectors of the rows
    /// it drew, in the last frame, for a test.
    #[cfg(test)]
    pub(crate) fn picker_drawn_for_test(&self) -> Option<(bool, Vec<String>)> {
        self.open_picker
            .as_ref()
            .map(|picker| picker.drawn_rows.borrow().clone())
    }

    /// What is typed in the open picker's search, for a test.
    #[cfg(test)]
    pub(crate) fn picker_query_for_test(&self, cx: &App) -> Option<String> {
        self.open_picker
            .as_ref()
            .map(|picker| picker.query.read(cx).text().to_owned())
    }
}

/// The tests' picker: how many choices it offers and what was picked.
#[cfg(test)]
pub(crate) struct PickerProbe {
    count: usize,
    picked: Vec<usize>,
}
