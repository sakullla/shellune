//! Keep the current backup decision reachable while scrolling the details.

use super::*;
use gpui::{FocusHandle, KeyDownEvent, ScrollHandle};

pub(super) struct Controls {
    pub choice: FocusHandle,
    pub cancel: FocusHandle,
    pub primary: FocusHandle,
    pub scroll: ScrollHandle,
}

impl Controls {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            choice: cx.focus_handle(),
            cancel: cx.focus_handle(),
            primary: cx.focus_handle(),
            scroll: ScrollHandle::new(),
        }
    }
}

/// A backup can carry one encrypted section. Never leave two checked options
/// that could imply a different file than the one the writer will produce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Contents {
    Data,
    Passwords,
    Vault,
}

impl Contents {
    pub(super) const ALL: [Self; 3] = [Self::Data, Self::Passwords, Self::Vault];

    pub(super) fn selector(self) -> &'static str {
        match self {
            Self::Data => "backup.export.data",
            Self::Passwords => "backup.export.secrets",
            Self::Vault => "backup.export.vault",
        }
    }
}

impl ShelluneView {
    pub(super) fn select_export_contents(&mut self, selection: Contents, cx: &mut Context<Self>) {
        let saved = self.saved_sync_passphrase().is_some();
        let Some(BackupDialog::Export(dialog)) = self.backup.as_mut() else {
            return;
        };
        if dialog.running
            || dialog.choosing
            || dialog.report.is_some()
            || dialog.contents == selection
        {
            return;
        }
        for field in [
            &dialog.passphrase,
            &dialog.confirm,
            &dialog.vault_passphrase,
            &dialog.vault_confirm,
        ] {
            field.update(cx, |field, cx| {
                field.zeroize_and_clear(cx);
                field.set_invalid(false, cx);
            });
        }
        dialog.contents = selection;
        dialog.failure = None;
        self.field_focus_pending = Some(match selection {
            Contents::Passwords => dialog.passphrase.read(cx).focus_handle().clone(),
            Contents::Vault if !saved => dialog.vault_passphrase.read(cx).focus_handle().clone(),
            _ => dialog.controls.choice.clone(),
        });
        cx.notify();
    }

    pub(super) fn backup_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if modifiers.control
            || modifiers.platform
            || modifiers.alt
            || (modifiers.shift && key != "tab")
        {
            return;
        }
        let Some(dialog) = self.backup.as_ref() else {
            return;
        };
        let mut stops = Vec::new();
        let controls = match dialog {
            BackupDialog::Export(dialog) => {
                if dialog.running || dialog.choosing {
                    return;
                }
                if dialog.report.is_none() {
                    stops.push(&dialog.controls.choice);
                    if dialog.controls.choice.is_focused(window)
                        && matches!(key, "left" | "right" | "up" | "down")
                    {
                        let idx = dialog.contents as usize;
                        let next = if matches!(key, "left" | "up") {
                            (idx + 2) % 3
                        } else {
                            (idx + 1) % 3
                        };
                        self.select_export_contents(Contents::ALL[next], cx);
                        if let Some(BackupDialog::Export(dialog)) = self.backup.as_ref() {
                            self.field_focus_pending = Some(dialog.controls.choice.clone());
                        }
                        cx.stop_propagation();
                        return;
                    }
                    let fields = match dialog.contents {
                        Contents::Passwords => Some([&dialog.passphrase, &dialog.confirm]),
                        Contents::Vault if self.saved_sync_passphrase().is_none() => {
                            Some([&dialog.vault_passphrase, &dialog.vault_confirm])
                        }
                        _ => None,
                    };
                    if let Some(fields) = fields {
                        for field in fields {
                            stops.push(field.read(cx).focus_handle());
                            stops.extend(field.read(cx).reveal_handle());
                        }
                    }
                    stops.push(&dialog.controls.cancel);
                }
                &dialog.controls
            }
            BackupDialog::Import(dialog) => {
                match &dialog.stage {
                    ImportStage::Preview(_) => {
                        stops.push(&dialog.controls.choice);
                        stops.push(&dialog.controls.cancel);
                        if dialog.controls.choice.is_focused(window)
                            && matches!(key, "left" | "right")
                        {
                            let mode = if key == "left" {
                                ApplyMode::Merge
                            } else {
                                ApplyMode::Replace
                            };
                            self.set_backup_mode(mode, cx);
                            cx.stop_propagation();
                            return;
                        }
                    }
                    ImportStage::Locked { field, .. } => {
                        stops.push(field.read(cx).focus_handle());
                        stops.extend(field.read(cx).reveal_handle());
                        stops.push(&dialog.controls.cancel);
                        stops.push(&dialog.controls.choice);
                    }
                    ImportStage::VaultLocked { field, .. } => {
                        stops.push(field.read(cx).focus_handle());
                        stops.extend(field.read(cx).reveal_handle());
                        stops.push(&dialog.controls.cancel);
                    }
                    ImportStage::Applying => return,
                    ImportStage::Refused(_) | ImportStage::Applied { .. } => {}
                }
                &dialog.controls
            }
        };
        stops.push(&controls.primary);
        let Some(index) = stops.iter().position(|stop| stop.is_focused(window)) else {
            return;
        };
        if key == "tab" {
            let next = if modifiers.shift {
                (index + stops.len() - 1) % stops.len()
            } else {
                (index + 1) % stops.len()
            };
            window.focus(stops[next]);
            cx.stop_propagation();
        } else if matches!(key, "pageup" | "pagedown" | "home" | "end")
            && [&controls.choice, &controls.cancel, &controls.primary].contains(&stops[index])
            && crate::app::scrollbar::scroll_by_key(px(0.), &controls.scroll, key, window)
        {
            cx.stop_propagation();
        }
    }
}
