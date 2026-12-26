//! Recovery stays available while the storage guard refuses host edits.
use super::*;
use gpui::KeyDownEvent;

const COPY_PATH: &str = "hosts.read.copy_path";

impl ShelluneView {
    pub(super) fn host_recovery_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        let mods = key.modifiers;
        if self.hosts_keys_blocked() || mods.control || mods.alt || mods.platform {
            return;
        }
        let scope = self.destination_focus(self.workspace.destination());
        match key.key.as_str() {
            "tab" => {
                window.cycle_focus_within(scope, mods.shift);
                cx.notify();
            }
            "enter" if !mods.shift && scope.is_focused(window) => {
                if !event.is_held {
                    self.retry_data_reads(cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(super) fn host_recovery_card(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let words = self.strings();
        let metrics = self.metrics();
        let copied = self.is_copied_feedback(COPY_PATH);
        let retry = components::tab_button(
            components::icon_label_button(
                Icon::Refresh,
                words.hosts_retry,
                Variant::Primary,
                metrics,
            )
            .id("hosts.retry")
            .debug_selector(|| "hosts.retry".to_owned())
            .on_click(cx.listener(|view, _, window, cx| {
                view.retry_data_reads(cx);
                if !view.hosts_load_blocked() {
                    window.focus(view.destination_focus(view.workspace.destination()));
                }
            })),
        );
        let copy_path = components::tab_button(
            components::icon_label_button(
                if copied { Icon::Check } else { Icon::Copy },
                if copied {
                    copy::shared_for(locale).copied_short
                } else {
                    copy::ux_for(locale).files_copy_path
                },
                Variant::Secondary,
                metrics,
            )
            .id(COPY_PATH)
            .debug_selector(|| COPY_PATH.to_owned())
            .on_click(cx.listener(|view, _, _, cx| {
                view.copy_text_with_feedback(
                    view.store.path().to_string_lossy().into_owned(),
                    COPY_PATH,
                    cx,
                );
            })),
        );
        let details = components::tab_button(
            components::icon_label_button(
                if self.host_read_details {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                if self.host_read_details {
                    words.session_details_hide
                } else {
                    words.session_details_show
                },
                Variant::Ghost,
                metrics,
            )
            .id("hosts.read.disclosure")
            .debug_selector(|| "hosts.read.disclosure".to_owned())
            .on_click(cx.listener(|view, _, _, cx| {
                view.host_read_details = !view.host_read_details;
                cx.notify();
            })),
        );
        let mut card = components::state_card_with_icon(
            Tone::Danger,
            Some(Icon::AlertTriangle),
            copy::startup_for(locale).failed_hosts,
            copy::guard_for(locale).host_recovery,
            None,
            metrics,
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .flex_wrap()
                .gap(metrics.space(spacing::TIGHT))
                .child(retry)
                .child(copy_path)
                .child(details),
        );
        if self.host_read_details
            && let Some(failure) = self.workspace.failure(Destination::Hosts)
        {
            card = card.child(components::readonly_code_block(
                "hosts.read.diagnostic",
                failure.reason(),
                &self.readonly_surface(),
                Some(metrics.scale(160.0)),
                None,
                metrics,
            ));
        }
        card
    }
}
