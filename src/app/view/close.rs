//! Closing a window and closing a session share a review of the work that
//! will stop. Unsaved edits belong to a window, never to an individual tab.
use super::*;
use gpui::App;

#[derive(Default)]
pub(super) struct ExitDrafts {
    note: Option<String>,
    provider: bool,
    mcp: bool,
}

impl ExitDrafts {
    pub(super) fn is_empty(&self) -> bool {
        self.note.is_none() && !self.provider && !self.mcp
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseScope {
    Session(SessionId),
    LockedTabs,
    RestoreWindows,
    Application,
}

impl ShelluneView {
    #[cfg(feature = "ui-capture")]
    pub fn capture_close_review_ready(&self) -> bool {
        self.app_close_question_active()
            && self.closing_edits.note.is_some()
            && self.transfers.any_active()
            && self.forwards.any_active()
    }

    pub(super) fn exit_drafts(&self, cx: &App) -> ExitDrafts {
        ExitDrafts {
            note: self.notes_dirty_draft_title(cx),
            // Neither values nor a copy of the form should outlive the editor.
            provider: self.ai_provider_editor.as_ref().is_some_and(|editor| {
                !self.ai_provider_form_save_in_flight() && editor.is_dirty(cx)
            }),
            mcp: self
                .ext_mcp
                .editor
                .as_ref()
                .is_some_and(|editor| editor.dirty),
        }
    }

    pub(super) fn close_scope(&self) -> Option<CloseScope> {
        if self.app_close_question_active() {
            Some(CloseScope::Application)
        } else if self.closing_locked.is_some() {
            Some(CloseScope::LockedTabs)
        } else if self.pending_restore_windows.is_some() {
            Some(CloseScope::RestoreWindows)
        } else {
            self.closing
                .filter(|id| self.close_needs_confirmation(*id))
                .map(CloseScope::Session)
        }
    }

    pub(super) fn close_question_visible(&self) -> bool {
        self.close_scope().is_some()
    }

    pub(super) fn close_question(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let scope = self.close_scope()?;
        let zh = self.workspace.locale() == Locale::Chinese;
        let words = self.strings();
        let shared = copy::shared_for(self.workspace.locale());
        let tabs_ux = copy::tabs_panes_ux::tabs_panes_ux_for(self.workspace.locale());
        let metrics = self.metrics();
        if scope == CloseScope::RestoreWindows {
            let count = self
                .pending_restore_windows
                .as_ref()
                .map_or(0, |snapshot| snapshot.windows().len());
            let body = div()
                .px(metrics.space(spacing::LOOSE))
                .pt(metrics.space(spacing::TIGHT))
                .pb(metrics.space(spacing::BASE))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "startup.restore.body".to_owned())
                        .child(copy::fill(
                            tabs_ux.restore_windows_question_body,
                            &[("count", &count.to_string())],
                        )),
                )
                .into_any_element();
            let (header, subtitle) = self.modal_header_asking(
                tabs_ux.restore_windows_question.to_owned(),
                None,
                (Icon::Refresh, Tone::Warning),
                "startup.restore.dismiss",
                cx,
                |view, cx| view.discard_restore_windows(cx),
            );
            let footer = self.confirmation_footer(
                confirmation::Target::Close(CloseScope::RestoreWindows),
                tabs_ux.restore_windows_no,
                tabs_ux.restore_windows_yes,
                cx,
            );
            return Some(self.modal_with(
                window,
                "startup.restore.question",
                480.,
                shell::ModalContent {
                    header,
                    subtitle,
                    body,
                    footer: Some(footer),
                },
                components::ModalBehaviour::default(),
            ));
        }
        let (prefix, headline, active, rules) = match scope {
            CloseScope::Application => {
                let title = match (zh, self.terminate_pending) {
                    (true, true) => "退出 Shellune？",
                    (true, false) => "关闭此窗口？",
                    (false, true) => "Quit Shellune?",
                    (false, false) => "Close this window?",
                };
                (
                    "app.close",
                    title,
                    self.transfers
                        .transfers()
                        .iter()
                        .filter(|t| t.is_active())
                        .collect::<Vec<_>>(),
                    self.forwards.active_rules(),
                )
            }
            CloseScope::Session(id) => (
                "session.close",
                if zh {
                    "关闭此会话？"
                } else {
                    "Close this session?"
                },
                self.transfers
                    .for_session(id)
                    .filter(|task| task.is_active())
                    .collect(),
                self.forwards.active_on(id),
            ),
            CloseScope::LockedTabs => (
                "tab.locked.close",
                tabs_ux.tab_locked_close_title,
                Vec::new(),
                Vec::new(),
            ),
            CloseScope::RestoreWindows => unreachable!("handled above"),
        };
        let app = scope == CloseScope::Application;
        let mut list = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .flex_none()
            .debug_selector(move || format!("{prefix}.list"))
            .gap(metrics.space(spacing::BASE));
        // Put edits before the potentially long work queue. The warning must be
        // visible on the first screen even with hundreds of active transfers.
        if app && !self.closing_edits.is_empty() {
            let edits = &self.closing_edits;
            let mut drafts = components::banner(Tone::Warning, metrics).child(
                div()
                    .text_color(Tone::Warning.text())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(shared.close_app_unsaved_note_heading),
            );
            if let Some(title) = &edits.note {
                drafts = drafts.child(
                    div()
                        .debug_selector(|| "app.close.note".into())
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .child(copy::fill(
                            shared.close_app_unsaved_note_item,
                            &[("title", title)],
                        )),
                );
            }
            if edits.provider {
                drafts = drafts.child(
                    div()
                        .debug_selector(|| "app.close.provider".into())
                        .child(copy::ai_for(self.workspace.locale()).settings_providers),
                );
            }
            if edits.mcp {
                drafts = drafts.child(div().debug_selector(|| "app.close.mcp".into()).child(
                    if zh {
                        "外部 MCP 服务器配置"
                    } else {
                        "External MCP server settings"
                    },
                ));
            }
            list = list.child(drafts);
        }
        if !active.is_empty() {
            let label = if app {
                words.transfers_close_app_question
            } else {
                words.transfers_close_question
            };
            let mut group = close_group(Icon::Transfer, label, active.len(), metrics);
            for (index, task) in active.into_iter().enumerate() {
                let line = self.interrupt_line(task);
                let progress = task.state().permille().map_or_else(
                    || {
                        copy::transfer_state_label(task.state(), self.workspace.locale())
                            .to_string()
                    },
                    |part| format!("{}%", part / 10),
                );
                let title = format!(
                    "{} · {}",
                    self.direction_label(task.direction()),
                    self.transfer_host_label(task)
                );
                group = group.child(
                    div()
                        .id(SharedString::from(format!("{prefix}.task.{}", task.id())))
                        .debug_selector(move || format!("{prefix}.task.{index}"))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .py(metrics.space(spacing::TIGHT))
                        .tooltip(components::tooltip(line))
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap(metrics.space(spacing::TIGHT))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_size(metrics.label_size())
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                        .child(progress),
                                ),
                        )
                        .child(close_path(words.transfer_source, task.source(), metrics))
                        .child(close_path(
                            words.transfer_destination,
                            task.destination(),
                            metrics,
                        )),
                );
            }
            list = list.child(group);
        }
        if !rules.is_empty() {
            let label = if app {
                words.forward_close_app
            } else {
                words.forward_close_rules
            };
            let mut group = close_group(Icon::Forward, label, rules.len(), metrics);
            for (index, rule) in rules.iter().enumerate() {
                let target = rule
                    .target()
                    .map(|t| t.to_string())
                    .unwrap_or_else(|| "SOCKS".to_owned());
                let host = self.book.host(rule.host()).map(|h| self.saved_ssh_name(h));
                let heading = [rule.label(), host.as_deref()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ");
                group = group.child(
                    div()
                        .debug_selector(move || format!("{prefix}.forward.{index}"))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .py(metrics.space(spacing::TIGHT))
                        .gap(metrics.space(spacing::HAIRLINE))
                        .when(!heading.is_empty(), |row| {
                            row.child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(metrics.label_size())
                                    .child(heading),
                            )
                        })
                        .child(
                            div()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(format!(
                                    "{} · {} → {target}",
                                    forwarding::kind_label(rule.kind(), words),
                                    forwarding::displayed_listen(
                                        rule,
                                        self.forwards.phase_for(rule.id())
                                    )
                                )),
                        ),
                );
            }
            list = list.child(group);
        }

        if scope == CloseScope::LockedTabs {
            let sessions = self
                .closing_locked
                .as_ref()
                .map(|pending| pending.sessions.clone())
                .unwrap_or_default();
            let mut group = close_group(
                Icon::Lock,
                tabs_ux.tab_locked_close_title,
                sessions.len(),
                metrics,
            );
            if !sessions.is_empty() {
                group = group.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "tab.locked.close.lead".to_owned())
                        .child(copy::fill(
                            tabs_ux.tab_locked_close_lead,
                            &[("count", &sessions.len().to_string())],
                        )),
                );
            }
            for (index, id) in sessions.iter().enumerate() {
                let title = self
                    .workspace
                    .session(*id)
                    .map(|session| session.title().to_owned())
                    .unwrap_or_else(|| id.to_string());
                group = group.child(
                    div()
                        .debug_selector(move || format!("tab.locked.close.session.{index}"))
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .py(metrics.space(spacing::TIGHT))
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(metrics.label_size())
                        .child(title),
                );
            }
            list = list.child(group);
        }

        let (id, dismiss, cancel, confirm) = match scope {
            CloseScope::Session(_) => (
                "session.close.question",
                "session.close.dismiss",
                words.transfers_close_cancel,
                words.transfers_close_confirm,
            ),
            CloseScope::LockedTabs => (
                "tab.locked.close.question",
                "tab.locked.close.dismiss",
                tabs_ux.tab_locked_close_cancel,
                tabs_ux.tab_locked_close_confirm,
            ),
            CloseScope::Application => (
                "app.close.question",
                "app.close.dismiss",
                words.transfers_close_app_cancel,
                if self.closing_edits.is_empty() {
                    words.transfers_close_app_confirm
                } else if zh {
                    "放弃修改并关闭"
                } else {
                    "Discard and close"
                },
            ),
            CloseScope::RestoreWindows => unreachable!("handled above"),
        };
        let cancel_action = move |view: &mut Self, cx: &mut Context<Self>| match scope {
            CloseScope::Application => view.cancel_close_app(cx),
            CloseScope::Session(_) => view.cancel_close_session(cx),
            CloseScope::LockedTabs => view.cancel_locked_tabs_close(cx),
            CloseScope::RestoreWindows => unreachable!("handled above"),
        };
        let (header, subtitle) = self.modal_header_asking(
            headline.to_owned(),
            None,
            (Icon::AlertTriangle, Tone::Warning),
            dismiss,
            cx,
            cancel_action,
        );
        let body = list
            .px(metrics.space(spacing::LOOSE))
            .pt(metrics.space(spacing::TIGHT))
            .pb(metrics.space(spacing::BASE))
            .into_any_element();
        let footer =
            self.confirmation_footer(confirmation::Target::Close(scope), cancel, confirm, cx);
        Some(self.modal_with(
            window,
            id,
            544.,
            shell::ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
            components::ModalBehaviour {
                scroll: Some(self.confirmation.scroll.clone()),
                ..Default::default()
            },
        ))
    }

    pub(super) fn interrupt_line(&self, task: &Transfer) -> String {
        format!(
            "{} · {} · {} → {}",
            self.direction_label(task.direction()),
            self.transfer_host_label(task),
            task.source(),
            task.destination()
        )
    }
}

fn close_group(icon: Icon, title: &'static str, count: usize, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .min_w_0()
        .child(
            div()
                .flex()
                .w_full()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .child(icons::icon(
                    icon,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_SECONDARY),
                ))
                .child(
                    div()
                        .debug_selector(|| "close.group.heading".into())
                        .flex_none()
                        .whitespace_nowrap()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(metrics.label_size())
                        .child(title),
                )
                .child(components::settings_pill_badge(
                    count.to_string(),
                    Tone::Neutral,
                    metrics,
                )),
        )
}

fn close_path(label: &'static str, path: &str, metrics: Metrics) -> Div {
    div()
        .flex()
        .w_full()
        .items_start()
        .min_w_0()
        .gap(metrics.space(spacing::TIGHT))
        .text_size(metrics.caption_size())
        .child(
            div()
                .flex_none()
                .w(metrics.scale(80.))
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(path.to_owned()),
        )
}
