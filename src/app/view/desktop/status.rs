//! Desktop progress and recovery. A failed handshake needs a past-tense
//! explanation, distinct from the in-flight stage that preceded it.
use super::*;
use crate::app::scrollbar;
use crate::app::workspace::sanitize_diagnostic;

impl DesktopPane {
    pub(super) fn clear_failure(&mut self) {
        self.last_failure = None;
        self.failed_stage = None;
        self.layer_reason = None;
        self.status_scroll = gpui::ScrollHandle::new();
    }

    fn failure_title(&self, failure: &SessionFailure) -> &'static str {
        let zh = self.locale == Locale::Chinese;
        let localized = |en, cn| if zh { cn } else { en };
        match (failure, self.last_failure) {
            (_, Some(LinkFailure::Cancelled)) => localized("Connection cancelled", "已取消连接"),
            (SessionFailure::AuthenticationFailed, _) => localized("Sign-in failed", "登录失败"),
            (SessionFailure::HostKeyRejected, _) => {
                localized("Certificate not accepted", "未信任服务器证书")
            }
            (SessionFailure::ReconnectUnavailable { .. }, _) => {
                localized("Reconnect unavailable", "无法重新连接")
            }
            (_, Some(LinkFailure::Tls)) => localized("Encrypted connection failed", "加密连接失败"),
            (_, Some(LinkFailure::UnsupportedSecurity)) => {
                localized("Unsupported security method", "不支持此安全认证方式")
            }
            (_, Some(LinkFailure::Connect)) => {
                localized("Could not connect to the desktop", "远程桌面连接失败")
            }
            _ => match self.failed_stage {
                Some(DesktopStage::Authenticating) => {
                    localized("Connection ended during sign-in", "登录时连接已断开")
                }
                Some(DesktopStage::VerifyingCertificate) => {
                    localized("Certificate check failed", "证书核对失败")
                }
                Some(DesktopStage::Establishing) => {
                    localized("Could not load the desktop", "未能载入远程桌面")
                }
                Some(DesktopStage::Connecting | DesktopStage::NotStarted) => {
                    localized("Could not connect to the desktop", "远程桌面连接失败")
                }
                None => self.locale.strings().desktop_ended,
            },
        }
    }

    fn failure_help(&self, failure: &SessionFailure) -> Option<&'static str> {
        let zh = self.locale == Locale::Chinese;
        match (failure, self.last_failure) {
            (SessionFailure::AuthenticationFailed, _) => Some(if zh {
                "服务器拒绝了登录凭据。请检查账号和密码后重试。"
            } else {
                "The server rejected your credentials. Check the username and password before retrying."
            }),
            (SessionFailure::HostKeyRejected, _) => Some(if zh {
                "连接已停止。请与管理员核对服务器证书后再重试。"
            } else {
                "Verify the server certificate with your administrator before retrying."
            }),
            (_, Some(LinkFailure::Connect)) => Some(if zh {
                "请检查服务器地址、端口和网络连接。"
            } else {
                "Check the server address, port and network connection."
            }),
            _ => None,
        }
    }

    fn failure_diagnostic(&self, failure: &SessionFailure) -> Option<String> {
        if self.last_failure == Some(LinkFailure::Cancelled) {
            return None;
        }
        let reason = self
            .layer_reason()
            .or(match failure {
                SessionFailure::ConnectionFailed { reason }
                | SessionFailure::ReconnectUnavailable { reason }
                | SessionFailure::DesktopIoFailed { reason, .. } => Some(reason.as_str()),
                _ => None,
            })?
            .trim();
        (!reason.is_empty()).then(|| sanitize_diagnostic(reason))
    }

    fn failure_block(&self, failure: &SessionFailure, metrics: Metrics) -> Option<gpui::Div> {
        let diagnostic = self.failure_diagnostic(failure);
        let help = self.failure_help(failure);
        if diagnostic.is_none() && help.is_none() {
            return None;
        }
        let zh = self.locale == Locale::Chinese;
        Some(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .w_full()
                .gap(metrics.space(spacing::TIGHT))
                .children(help.map(|hint| {
                    div()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .whitespace_normal()
                        .child(hint)
                }))
                .children(diagnostic.map(|reason| {
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(metrics.space(spacing::HALF))
                        .rounded(metrics.radius_medium())
                        .bg(theme::swatch(palette::CANVAS))
                        .p(metrics.space(spacing::SNUG))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(if zh {
                                    "诊断详情"
                                } else {
                                    "Diagnostic details"
                                })
                                .child(components::copy_on_click(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(metrics.space(spacing::HALF))
                                        .debug_selector(|| "desktop.status.copy".to_owned())
                                        .text_color(theme::swatch(palette::ACCENT))
                                        .child(icons::icon(
                                            Icon::Copy,
                                            metrics.small_icon_size(),
                                            theme::swatch(palette::ACCENT),
                                        ))
                                        .child(self.locale.strings().field_copy),
                                    reason.clone(),
                                )),
                        )
                        .child(
                            div()
                                .relative()
                                .w_full()
                                .min_w_0()
                                .child(
                                    div()
                                        .id("desktop.status.diagnostic")
                                        .debug_selector(|| "desktop.status.diagnostic".to_owned())
                                        .track_scroll(&self.status_scroll)
                                        .overflow_y_scroll()
                                        .max_h(metrics.scale(144.))
                                        .pr(scrollbar::track_width(metrics))
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                        .whitespace_normal()
                                        .child(reason),
                                )
                                .child(scrollbar::bar(
                                    "desktop.status.scrollbar",
                                    self.status_scroll.clone(),
                                )),
                        )
                })),
        )
    }

    /// What the pane says it is doing, in the step it is on (R19).
    ///
    /// Every step of a connection the protocol reports has its own sentence, so a
    /// server that is waiting for a certificate decision and one that is deciding
    /// on a password do not look the same, and a failure names the step it
    /// stopped on instead of leaving the user to guess where it went wrong.
    pub(super) fn status_card(&self, metrics: Metrics, cx: &mut Context<Self>) -> gpui::Div {
        let strings = self.locale.strings();
        let (tone, headline, detail) = match &self.phase {
            DesktopPhase::NotStarted => (
                Tone::Neutral,
                format!("{} {}", self.protocol_label(), self.target.name()),
                self.availability.report().to_owned(),
            ),
            DesktopPhase::Connecting => (
                Tone::Neutral,
                if self.reconnecting() {
                    crate::app::copy::fill(
                        crate::app::copy::ux_for(self.locale).banner_reconnecting,
                        &[("target", &self.target.target())],
                    )
                } else {
                    self.stage.headline(strings).to_owned()
                },
                match self.wait_seconds {
                    Some(seconds) => format!(
                        "{}  ·  {} {}:{:02}",
                        self.target.target(),
                        strings.desktop_wait_time,
                        seconds / 60,
                        seconds % 60
                    ),
                    None => self.target.target(),
                },
            ),
            DesktopPhase::Live => (
                Tone::Positive,
                strings.desktop_live.to_owned(),
                encryption_note(&self.target).to_owned(),
            ),
            DesktopPhase::Ended(failure) => (
                if self.last_failure == Some(LinkFailure::Cancelled) {
                    Tone::Neutral
                } else {
                    Tone::Danger
                },
                self.failure_title(failure).to_owned(),
                format!("{} · {}", self.protocol_label(), self.target.target()),
            ),
        };
        // The status card a terminal's place shows (ADR-7): the place the picture will
        // be is waiting, live or ended, and says so the way a session without a
        // terminal does. While the connection is being made the emblem is the loading
        // mark.
        let emblem = match self.phase {
            DesktopPhase::Connecting => components::loading_indicator(metrics),
            _ => icons::icon(Icon::Monitor, metrics.icon_size(), tone.text()).into_any_element(),
        };
        let mut card = components::status_card(
            tone,
            emblem,
            div()
                .debug_selector(|| "desktop.status.headline".to_owned())
                .child(SharedString::from(headline)),
            (!detail.is_empty()).then(|| {
                div()
                    .debug_selector(|| "desktop.status.detail".to_owned())
                    .child(SharedString::from(detail))
            }),
            metrics,
        )
        .debug_selector(|| "desktop.status".to_owned());
        if let DesktopPhase::Ended(failure) = &self.phase {
            card = card.children(self.failure_block(failure, metrics));
        }
        let warnings = self
            .send_problem
            .iter()
            .chain(self.notices.iter().map(|(_, text)| text));
        // A warning is a line of the card in its tone, with the tone's mark, wrapping
        // inside the card.
        for problem in warnings {
            card = card.child(
                div()
                    .flex()
                    .items_start()
                    .gap(metrics.scale(spacing::TIGHT))
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .h(metrics.label_size() * 1.4)
                            .child(components::status_mark(
                                Tone::Warning,
                                metrics.scale(spacing::NARROW),
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.label_size())
                            .text_color(Tone::Warning.text())
                            .child(SharedString::from(problem.clone())),
                    ),
            );
        }
        // Connecting shows a Cancel button; an ended session shows a Reconnect button.
        match &self.phase {
            DesktopPhase::Connecting => {
                card = card.child(
                    div()
                        .flex()
                        .justify_end()
                        .pt(metrics.scale(spacing::TIGHT))
                        .child(
                            components::compact_button(
                                strings.desktop_cancel_connect,
                                Variant::Secondary,
                                metrics,
                            )
                            .id(SharedString::from("desktop.status.cancel"))
                            .debug_selector(|| "desktop.status.cancel".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.cancel_connect(cx);
                                },
                            )),
                        ),
                );
            }
            DesktopPhase::Ended(failure) if failure.reconnect_can_help() => {
                card = card.child(
                    div()
                        .flex()
                        .justify_end()
                        .pt(metrics.scale(spacing::TIGHT))
                        .child(
                            components::icon_label_button(
                                Icon::Refresh,
                                strings.desktop_reconnect,
                                Variant::Primary,
                                metrics,
                            )
                            .h(metrics.compact_control_height())
                            .px(metrics.scale(spacing::SNUG))
                            .id(SharedString::from("desktop.status.reconnect"))
                            .debug_selector(|| "desktop.status.reconnect".to_owned())
                            .track_focus(&self.status_action)
                            .focus(super::super::files_focus_ring)
                            .on_click(cx.listener(
                                |_this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    cx.emit(DesktopPaneRequest::Reconnect);
                                },
                            )),
                        ),
                );
            }
            DesktopPhase::NotStarted | DesktopPhase::Live | DesktopPhase::Ended(_) => {}
        }
        // Centred and capped by the shared rule, so it is measured at the width it is
        // painted at (ADR-2).
        components::status_card_slot(card, metrics).px(metrics.scale(spacing::LOOSE))
    }
}
