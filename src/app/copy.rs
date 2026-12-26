//! User-facing copy, in English and Chinese (R12, R18).
//!
//! Every string the shell renders comes from here so that both languages are
//! complete at the same time and no view invents wording inline. The Chinese
//! column is not a literal translation of the English one: it is written for a
//! Chinese reader, and the tests only require that both are present, non-empty
//! and renderable.
//!
//! The product name, pronunciation and the two taglines stay in
//! [`crate::app::product`] because R18 fixes them independently of the UI
//! language.

use shellune_core::{SessionState, SnippetProblem, TabAccent, TransferState};

/// UI language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Locale {
    /// English (default).
    #[default]
    English,
    /// Simplified Chinese.
    Chinese,
}

/// The reason an in-band download is refused with when the remote end named a path
/// that is not safe to save (R8). It is a marker, not a sentence: the transfer list
/// shows [`InbandStrings::unsafe_path`] in the interface language instead.
pub const UNSAFE_REMOTE_PATH: &str = "shellune.inband.unsafe-remote-path";

/// A transfer rejection can include the server's own diagnostic in either language.
pub fn transfer_failure_reason(failure: &shellune_core::TransferFailure, locale: Locale) -> String {
    use shellune_core::{ResumeRefusal, TransferFailure};
    let strings = locale.strings();
    match failure {
        TransferFailure::Refused { reason } if reason == UNSAFE_REMOTE_PATH => {
            inband_for(locale).unsafe_path
        }
        TransferFailure::ResumeRefused { reason } => match reason {
            ResumeRefusal::SourceChanged => strings.transfers_resume_source,
            ResumeRefusal::Unverifiable => strings.transfers_resume_unverifiable,
            ResumeRefusal::Unsupported => strings.transfers_resume_unsupported,
            ResumeRefusal::PartialDamaged => strings.transfers_resume_damaged,
        },
        _ if locale == Locale::English => return failure.to_string(),
        TransferFailure::SourceUnreadable => "无法读取源文件",
        TransferFailure::NotFound => "目标路径不存在",
        TransferFailure::PermissionDenied => "服务器拒绝了此操作",
        TransferFailure::NoSpace => "服务器的存储空间不足",
        TransferFailure::ConnectionLost => "传输时连接已中断",
        TransferFailure::OverwriteNotConfirmed => "目标已存在，尚未确认覆盖",
        TransferFailure::FinalizeFailed => "无法替换目标，请检查目标文件",
        TransferFailure::DestinationUnwritable => "无法写入本地目标",
        TransferFailure::Refused { reason } => return format!("服务器拒绝传输：{reason}"),
        TransferFailure::RemoteAborted => "远端程序中止了传输",
    }
    .to_owned()
}

impl Locale {
    /// Both languages, in display order.
    pub const ALL: [Self; 2] = [Self::English, Self::Chinese];

    /// The string table for this language.
    pub fn strings(self) -> &'static Strings {
        match self {
            Self::English => &ENGLISH,
            Self::Chinese => &CHINESE,
        }
    }

    /// Name of the language in that language, for the toggle.
    pub fn endonym(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Chinese => "中文",
        }
    }

    /// The language the window is drawn in right now.
    ///
    /// Set by the window each time it draws; small views that are not handed the
    /// workspace, such as a text field's context menu, read it here.
    pub fn current() -> Self {
        CURRENT_LOCALE.with(std::cell::Cell::get)
    }

    /// Records the language the window is being drawn in; see [`Locale::current`].
    pub fn set_current(self) {
        CURRENT_LOCALE.with(|current| current.set(self));
    }

    /// The other language.
    pub fn toggle(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|locale| *locale == self)
            .unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }
}

thread_local! {
    /// The language the window is drawn in; per thread, because a test runs its window
    /// on its own thread and must not see another test's choice.
    static CURRENT_LOCALE: std::cell::Cell<Locale> = const { std::cell::Cell::new(Locale::English) };
}

/// One column of UI copy.
///
/// The struct is large but flat on purpose: a missing field is a compile error in
/// both languages at once, which is cheaper than a runtime fallback table.
#[derive(Debug)]
pub struct Strings {
    /// Navigation entry: local shells.
    pub nav_local: &'static str,
    /// One-line description of the local shells destination.
    pub nav_local_summary: &'static str,
    /// Navigation entry: saved hosts.
    pub nav_hosts: &'static str,
    /// One-line description of the hosts destination.
    pub nav_hosts_summary: &'static str,
    /// Navigation entry: open sessions.
    pub nav_sessions: &'static str,
    /// One-line description of the sessions destination.
    pub nav_sessions_summary: &'static str,
    /// Navigation entry: file transfers.
    pub nav_transfers: &'static str,
    /// One-line description of the transfers destination.
    pub nav_transfers_summary: &'static str,
    /// Empty-state title on the local shells destination.
    pub empty_local_title: &'static str,
    /// Empty-state body on the local shells destination.
    pub empty_local_body: &'static str,
    /// Empty-state title on the hosts destination.
    pub empty_hosts_title: &'static str,
    /// Empty-state body on the hosts destination.
    pub empty_hosts_body: &'static str,
    /// Empty-state title on the sessions destination.
    pub empty_sessions_title: &'static str,
    /// Empty-state body on the sessions destination.
    pub empty_sessions_body: &'static str,
    /// Empty-state title on the transfers destination.
    pub empty_transfers_title: &'static str,
    /// Empty-state body on the transfers destination.
    pub empty_transfers_body: &'static str,
    /// Title shown while a section is loading.
    pub loading_title: &'static str,
    /// Body shown while a section is loading.
    pub loading_body: &'static str,
    /// Title of a failed section.
    pub failed_title: &'static str,
    /// Label introducing the suggested recovery step.
    pub recovery_label: &'static str,
    /// Recovery action: retry.
    pub recovery_retry: &'static str,
    /// Recovery action: create a host.
    pub recovery_create_host: &'static str,
    /// Recovery action: import an SSH configuration.
    pub recovery_import_config: &'static str,
    /// Recovery action: pick a shell.
    pub recovery_choose_shell: &'static str,
    /// Label introducing the next step of an empty section.
    pub next_step: &'static str,
    /// Primary action on the hosts destination.
    pub primary_hosts: &'static str,
    /// Feedback after an unavailable action was requested.
    pub unavailable_notice: &'static str,
    /// Suffix for a count of hosts.
    pub count_hosts: &'static str,
    /// Suffix for a count of exactly one host.
    pub count_host_one: &'static str,
    /// Fallback name for a local session without a chosen shell.
    pub local_shell_fallback: &'static str,
    /// Button that reveals the free-text shell path field.
    pub shell_custom_button: &'static str,
    /// Placeholder in the free-text shell path field.
    pub shell_custom_placeholder: &'static str,
    /// Shown when no shell was found on this machine.
    pub shell_none_found: &'static str,
    /// Terminal state: the shell is running.
    pub terminal_live: &'static str,
    /// Terminal state: the shell could not be started.
    pub terminal_failed: &'static str,
    /// Terminal state: the shell exited on its own.
    pub terminal_exited: &'static str,
    /// Terminal state: the shell was killed by a signal.
    pub terminal_terminated: &'static str,
    /// Terminal state: the session was live and stopped answering.
    ///
    /// Kept apart from [Self::terminal_failed] because the advice differs: a session
    /// that ran and was lost is worth reconnecting, while a program that never started
    /// needs its path fixed (R17).
    pub terminal_disconnected: &'static str,
    /// Button that opens the raw diagnostic of a session that ended.
    pub session_details_show: &'static str,
    /// Button that closes that diagnostic again.
    pub session_details_hide: &'static str,
    /// Terminal note: the login shell could not be asked for its environment (R14).
    pub terminal_environment_unavailable: &'static str,
    /// Terminal note: the login shell answered with something that is no environment.
    pub terminal_environment_unreadable: &'static str,
    /// Terminal note: the locale was not UTF-8 and was replaced (R15).
    pub terminal_environment_locale_replaced: &'static str,
    /// Terminal note: no locale was inherited, so a UTF-8 one was added (R15).
    pub terminal_environment_locale_added: &'static str,
    /// Button that copies the terminal selection.
    pub terminal_copy: &'static str,
    /// Tooltip of the button that makes the terminal text smaller.
    pub terminal_smaller: &'static str,
    /// Tooltip of the button that makes the terminal text larger.
    pub terminal_larger: &'static str,
    /// The second line of the custom-path launcher tile.
    pub shell_custom_hint: &'static str,
    /// Placeholder in the settings page's action search.
    pub keys_search_placeholder: &'static str,
    /// Host list view: every saved host.
    pub hosts_view_all: &'static str,
    /// Host list view: hosts that were really connected, newest first.
    pub hosts_view_recent: &'static str,
    /// Shown when no connection has been recorded yet.
    pub hosts_recent_empty: &'static str,
    /// Shown when a search matches no saved host.
    pub hosts_no_match: &'static str,
    /// Form label: host name.
    pub host_field_name: &'static str,
    /// Form label: host address.
    pub host_field_address: &'static str,
    /// Form label: TCP port.
    pub host_field_port: &'static str,
    /// Form label: login user.
    pub host_field_user: &'static str,
    /// Form label: group label.
    pub host_field_group: &'static str,
    /// Form label: the private key file a connection may use.
    pub host_field_identity: &'static str,
    /// Note that only the key path is stored, never the key.
    pub host_identity_note: &'static str,
    /// Title of the editor when a new host is being created.
    pub host_editor_new: &'static str,
    /// Title of the editor when a saved host is being changed.
    pub host_editor_edit: &'static str,
    /// Button that stores the form.
    pub host_save: &'static str,
    /// Button that closes the form without storing anything.
    pub host_cancel: &'static str,
    /// Button that opens a saved host in the editor.
    pub host_edit: &'static str,
    /// Button that starts deleting a saved host.
    pub host_delete: &'static str,
    /// Question shown before a host is deleted.
    pub host_delete_question: &'static str,
    /// Button that confirms the deletion.
    pub host_delete_confirm: &'static str,
    /// Note explaining what deleting a host does and does not touch.
    pub host_delete_note: &'static str,
    /// Feedback after a host was stored.
    pub hosts_saved: &'static str,
    /// Feedback after a host was removed.
    pub hosts_deleted: &'static str,
    /// Button that reads the host file again after a failure.
    pub hosts_retry: &'static str,
    /// Label introducing when a host was last reached.
    pub host_last_connected: &'static str,
    /// Unit after a count of successful connections.
    pub host_connection_count: &'static str,

    /// Button that opens the SSH configuration import panel.
    pub import_open: &'static str,
    /// Title of the import panel.
    pub import_title: &'static str,
    /// Label of the configuration file field.
    pub import_path_label: &'static str,
    /// Placeholder in the configuration file field.
    pub import_path_placeholder: &'static str,
    /// Button that reads the file and shows what would be imported.
    pub import_preview: &'static str,
    /// Label introducing the path the preview really read.
    pub import_source_label: &'static str,
    /// Note that the configuration file is only read.
    pub import_read_only: &'static str,
    /// Title of the limits block shown before applying.
    pub import_limits_title: &'static str,
    /// Shown when the file was applied without limitation.
    pub import_limits_none: &'static str,
    /// Label for hosts the importer understood completely.
    pub import_outcome_ready: &'static str,
    /// Label for hosts that can be imported but need a review.
    pub import_outcome_review: &'static str,
    /// Label for hosts that are not imported because their path cannot be trusted.
    pub import_outcome_blocked: &'static str,
    /// Label for hosts whose name a saved host already has, so importing skips them.
    pub import_outcome_saved: &'static str,
    /// Note on a host that will not be imported.
    pub import_not_offered: &'static str,
    /// Label introducing directives this build does not apply.
    pub import_ignored_label: &'static str,
    /// Label introducing the Include lines, whose files were not read.
    pub import_include_label: &'static str,
    /// Label introducing the Match blocks, whose conditions were not evaluated.
    pub import_match_label: &'static str,
    /// Label introducing proxy or forwarding rules no host in the file matched.
    pub import_unmatched_proxy_label: &'static str,
    /// Shown when the file holds no host that could be imported.
    pub import_nothing: &'static str,
    /// Shown when every host the file could import is already saved.
    pub import_all_saved: &'static str,
    /// Button that saves the hosts the preview offers.
    pub import_apply: &'static str,
    /// Prefix of the message left after an import.
    pub import_applied: &'static str,
    /// Unit used after the number of hosts that need a review.
    pub import_review_count: &'static str,
    /// Unit used after the number of hosts that were skipped.
    pub import_skipped: &'static str,
    /// Title of the block shown when the file could not be read or parsed.
    pub import_error_title: &'static str,
    /// Shown when the import panel was asked to read an empty path.
    pub import_path_required: &'static str,

    /// Label of the password authentication method.
    pub auth_password: &'static str,
    /// Label of the plain private key method.
    pub auth_key: &'static str,
    /// Label of the passphrase protected key method.
    pub auth_key_passphrase: &'static str,
    /// Label of the system agent method.
    pub auth_agent: &'static str,
    /// What the password field is for.
    pub auth_password_hint: &'static str,
    /// What the key path field is for.
    pub auth_key_hint: &'static str,
    /// What the passphrase field is for.
    pub auth_key_passphrase_hint: &'static str,
    /// What the agent method uses.
    pub auth_agent_hint: &'static str,
    /// Shown when the password field is empty.
    pub auth_missing_password: &'static str,
    /// Shown when the key path field is empty.
    pub auth_missing_key: &'static str,
    /// Shown when the passphrase field is empty.
    pub auth_missing_passphrase: &'static str,
    /// Button that starts a remote session.
    pub remote_connect: &'static str,
    /// Status before an attempt started.
    pub remote_idle: &'static str,
    /// Status while the transport connects.
    pub remote_connecting: &'static str,
    /// Status while the user decides about the server identity.
    pub remote_verifying: &'static str,
    /// Status of a live remote session.
    pub remote_live: &'static str,
    /// Status of a failed attempt.
    pub remote_failed: &'static str,
    /// Said while the attempt is waiting for the user.
    pub remote_waiting: &'static str,
    /// What that wait is about when the server identity is unknown.
    pub remote_wait_identity: &'static str,
    /// Ends the attempt the dialog is about.
    pub remote_cancel_attempt: &'static str,
    /// Title of the unknown host identity question.
    pub trust_title: &'static str,
    /// Explanation shown beside the fingerprint.
    pub trust_body: &'static str,
    /// Label of the key algorithm.
    pub trust_algorithm: &'static str,
    /// Label of the SHA-256 fingerprint.
    pub trust_fingerprint: &'static str,
    /// Button that stores the identity and connects.
    pub trust_accept: &'static str,
    /// Button that refuses the identity.
    pub trust_reject: &'static str,
    /// Shown after an identity was refused.
    pub trust_rejected_note: &'static str,
    /// Shown when the attempt ended before the acceptance could reach it.
    pub trust_undelivered_note: &'static str,
    /// Title of the failed attempt panel.
    pub remote_failure_title: &'static str,
    /// Button that closes the remote panel.
    pub remote_close: &'static str,
    /// Kind label of a shell on this machine, on the session tab and bar.
    pub session_kind_local: &'static str,
    /// Kind label of an SSH session, on the session tab and bar.
    pub session_kind_remote: &'static str,
    /// Kind label of an RDP or VNC session, on the session tab and bar.
    pub session_kind_desktop: &'static str,
    /// Kind label of a serial session, on the session tab and bar.
    pub session_kind_serial: &'static str,
    /// New or edit title of a connection that is not an SSH host.
    pub connection_editor_new: &'static str,
    /// Title of the form for a saved desktop or serial connection.
    pub connection_editor_edit: &'static str,
    /// Field label: the protocol a new connection speaks.
    pub connection_field_protocol: &'static str,
    /// Field label: the Windows domain a RDP user belongs to.
    pub connection_field_domain: &'static str,
    /// Field label: what a RDP connection does with an untrusted certificate.
    pub connection_field_certificate: &'static str,
    /// Field label: how much a VNC connection insists on encryption.
    pub connection_field_security: &'static str,
    /// Field label: the device a serial connection opens.
    pub connection_field_device: &'static str,
    /// Field label: the line speed of a serial connection.
    pub connection_field_baud: &'static str,
    /// Field label: how many data bits one serial frame carries.
    pub connection_field_data_bits: &'static str,
    /// Field label: how a serial frame carries parity.
    pub connection_field_parity: &'static str,
    /// Field label: how many stop bits end a serial frame.
    pub connection_field_stop_bits: &'static str,
    /// Field label: how a serial port paces its bytes.
    pub connection_field_flow: &'static str,
    /// Field label: whether typed characters are echoed locally.
    pub connection_field_local_echo: &'static str,
    /// Field label: whether a desktop connection shares the clipboard.
    pub connection_field_clipboard: &'static str,
    /// Field label: the local folder a RDP connection maps as a remote drive.
    pub connection_field_drive_folder: &'static str,
    /// Placeholder of the mapped folder: an empty field maps nothing.
    pub connection_drive_folder_placeholder: &'static str,
    /// Note under the mapped folder: what the remote side sees and cannot reach.
    pub connection_drive_folder_note: &'static str,
    /// Note under the serial fields: nothing opens until the user starts a session.
    pub connection_not_started_note: &'static str,
    /// Suffix given to a copied connection's name.
    pub connection_copy_suffix: &'static str,
    /// Button that deletes one saved connection.
    pub connection_delete: &'static str,
    /// Question asked before a connection is deleted.
    pub connection_delete_question: &'static str,
    /// Entry that copies a saved connection into a new one.
    pub connection_duplicate: &'static str,
    /// Message after a desktop or serial connection was written.
    pub connection_saved: &'static str,
    /// Message after a desktop or serial connection was removed.
    pub connection_deleted: &'static str,
    /// Button that closes one session.
    pub session_close: &'static str,
    /// Button that starts another process for a session that ended.
    pub session_reconnect: &'static str,
    /// Why a local session cannot be restarted.
    pub session_reconnect_no_shell: &'static str,
    /// Why a remote session's host cannot be connected to again.
    pub session_reconnect_missing_host: &'static str,
    /// Why a desktop or serial session cannot be started again in this build.
    pub session_reconnect_not_wired: &'static str,
    /// Said where a selected session has no terminal to draw.
    pub session_no_terminal: &'static str,
    /// Headline of a desktop pane that is showing its remote screen.
    pub desktop_live: &'static str,
    /// Headline of a desktop pane whose session ended.
    pub desktop_ended: &'static str,
    pub desktop_credentials_title: &'static str,
    pub desktop_certificate_remember: &'static str,
    pub desktop_certificate_changed: &'static str,
    pub desktop_certificate_title: &'static str,
    pub desktop_certificate_subject: &'static str,
    pub desktop_certificate_issuer: &'static str,
    /// Button that accepts the certificate a desktop server presented.
    pub desktop_certificate_trust: &'static str,
    /// Button that refuses the certificate a desktop server presented.
    pub desktop_certificate_reject: &'static str,
    /// Step of a desktop connection: the socket is being opened.
    pub desktop_stage_connecting: &'static str,
    /// Step of a desktop connection: the server is waiting for a certificate answer.
    pub desktop_stage_certificate: &'static str,
    /// Step of a desktop connection: the credentials are being decided.
    pub desktop_stage_signing_in: &'static str,
    /// Step of a desktop connection: the desktop itself is being built.
    pub desktop_stage_establishing: &'static str,
    /// Elapsed time beside the target while a connection is pending.
    pub desktop_wait_time: &'static str,
    pub desktop_hide_controls: &'static str,
    #[allow(dead_code)]
    pub desktop_show_controls: &'static str,
    /// Control that makes the desktop fill the whole window.
    pub desktop_fullscreen_enter: &'static str,
    /// Control that gives the window back its own layout.
    pub desktop_fullscreen_exit: &'static str,
    /// Zoom control: show the whole desktop in the space it has.
    pub desktop_zoom_fit: &'static str,
    /// Zoom control: one step larger.
    pub desktop_zoom_in: &'static str,
    /// Zoom control: one step smaller.
    pub desktop_zoom_out: &'static str,
    /// Notice: the server refused the clipboard.
    pub desktop_notice_clipboard_refused: &'static str,
    /// Notice: the VNC server's clipboard only carries Latin-1 text.
    pub desktop_notice_clipboard_latin1: &'static str,
    /// Notice: clipboard text over the bound was cut.
    pub desktop_notice_text_too_large: &'static str,
    /// Notice: a clipboard image over the bound was left out.
    pub desktop_notice_image_too_large: &'static str,
    /// Notice: the mapped folder was not offered; `{reason}` is one of the drive reasons.
    pub desktop_notice_drive_unavailable: &'static str,
    /// Notice: the server did not take the mapped folder.
    pub desktop_notice_drive_refused: &'static str,
    /// Drive reason: the folder does not exist.
    pub desktop_drive_missing: &'static str,
    /// Drive reason: the path names a file.
    pub desktop_drive_not_a_folder: &'static str,
    /// Drive reason: the path is not a full path.
    pub desktop_drive_not_absolute: &'static str,
    /// Drive reason: the path is longer than the drive can address.
    pub desktop_drive_too_long: &'static str,
    /// Drive reason: the folder cannot be read.
    pub desktop_drive_no_access: &'static str,
    /// Drive reason: the drive could not be set up.
    pub desktop_drive_not_added: &'static str,
    /// Drive reason: a reason this build does not know.
    pub desktop_drive_other: &'static str,
    /// Button that puts the desktop notices away.
    pub desktop_notice_dismiss: &'static str,
    /// Button that opens the special keys menu in a desktop toolbar.
    pub desktop_special_keys: &'static str,
    /// Tooltip for the special keys menu button.
    pub desktop_special_keys_hint: &'static str,
    /// Special key entry: Ctrl+Alt+Del.
    pub desktop_key_ctrl_alt_del: &'static str,
    /// Special key entry: Alt+Tab.
    pub desktop_key_alt_tab: &'static str,
    /// Special key entry: Alt+F4.
    pub desktop_key_alt_f4: &'static str,
    /// Special key entry: Ctrl+Shift+Esc (Task Manager).
    pub desktop_key_ctrl_shift_esc: &'static str,
    /// Special key entry: Win+L (Lock Screen).
    pub desktop_key_lock_screen: &'static str,
    /// Special key entry: Win / Super.
    pub desktop_key_win: &'static str,
    /// Special key entry: PrintScreen.
    pub desktop_key_print_screen: &'static str,
    /// Toolbar button that types clipboard text as remote keystrokes.
    pub desktop_type_clipboard: &'static str,
    /// Tooltip for typing clipboard text as keystrokes.
    pub desktop_type_clipboard_hint: &'static str,
    /// Live progress pill label while streaming clipboard text as keystrokes.
    pub desktop_typing_clipboard: &'static str,
    /// Cancel button label on the live clipboard typing pill.
    pub desktop_typing_cancel: &'static str,
    /// Toast title when clipboard typing is cancelled by user.
    pub desktop_type_clipboard_cancelled: &'static str,
    /// Toast title when clipboard is empty or contains no typable characters.
    pub desktop_type_clipboard_empty: &'static str,
    /// Toast title when clipboard text was truncated or control characters were skipped.
    pub desktop_type_clipboard_truncated: &'static str,
    /// Toolbar button that copies a screenshot of the remote desktop.
    pub desktop_screenshot: &'static str,
    /// Toolbar button that saves a PNG screenshot of the remote desktop.
    pub desktop_screenshot_save: &'static str,
    /// Toast title when a remote desktop screenshot is copied to clipboard.
    pub desktop_screenshot_copied: &'static str,
    /// Toast title when a remote desktop screenshot is saved as PNG.
    pub desktop_screenshot_saved: &'static str,
    /// Toast title when capturing or saving a remote desktop screenshot fails.
    pub desktop_screenshot_failed: &'static str,
    /// Compact encryption badge text for RDP TLS/NLA sessions.
    pub desktop_enc_rdp: &'static str,
    /// Compact encryption badge text for encrypted VNC sessions.
    pub desktop_enc_vnc_tls: &'static str,
    /// Compact encryption badge text for unencrypted VNC sessions.
    pub desktop_enc_vnc_plain: &'static str,
    /// Compact badge label for an RDP shared local drive.
    pub desktop_drive_badge: &'static str,
    /// Tooltip for an active RDP shared local drive badge.
    pub desktop_drive_badge_tip: &'static str,
    /// Tooltip for a shared local drive badge when the drive had a warning/refusal.
    pub desktop_drive_badge_issue: &'static str,
    /// Button that reconnects a desktop session.
    pub desktop_reconnect: &'static str,
    /// Button that cancels a connecting desktop session.
    pub desktop_cancel_connect: &'static str,
    /// Checkbox in the inline desktop sign-in card to save the password.
    pub desktop_save_credentials: &'static str,
    /// Label of the switch that echoes typed characters locally in a serial pane.
    pub serial_echo: &'static str,
    /// The local echo is on.
    pub serial_echo_on: &'static str,
    /// The local echo is off.
    pub serial_echo_off: &'static str,
    /// Label of the control that chooses what the Return key sends.
    pub serial_newline: &'static str,
    /// Label for the "as typed" serial newline format.
    pub serial_newline_as_typed: &'static str,
    /// Button that disconnects a serial port without closing its tab.
    pub serial_disconnect: &'static str,
    /// Button that reconnects a disconnected serial port in-place.
    pub serial_reconnect: &'static str,
    /// Button that sends a serial BREAK signal on the line.
    pub serial_send_break: &'static str,
    /// Notice shown after sending a serial BREAK signal.
    pub serial_break_sent: &'static str,
    /// Notice shown when an asynchronous serial BREAK fails (`{reason}`).
    pub serial_break_failed: &'static str,
    /// State word for an asserted serial control/status line.
    pub serial_signal_high: &'static str,
    /// State word for a deasserted serial control/status line.
    pub serial_signal_low: &'static str,
    /// Tooltip for the DTR toggle button (`{state}`).
    pub serial_dtr_tooltip: &'static str,
    /// Tooltip for the RTS toggle button (`{state}`).
    pub serial_rts_tooltip: &'static str,
    /// Tooltip for the RTS button when RTS/CTS hardware flow control owns RTS.
    pub serial_rts_hw_flow_tooltip: &'static str,
    /// Notice when toggling RTS is refused due to active RTS/CTS hardware flow control.
    pub serial_rts_hw_flow_conflict: &'static str,
    /// Notice when toggling a control signal is unsupported by the port or driver (`{signal}`).
    pub serial_signal_unsupported: &'static str,
    /// Notice when toggling a control signal fails (`{signal}`, `{reason}`).
    pub serial_signal_failed: &'static str,
    /// Tooltip for the modem status line group (`{cts}`, `{dsr}`, `{dcd}`, `{ri}`).
    pub serial_modem_status_tooltip: &'static str,
    /// Notice and tooltip when modem status lines cannot be read on this port or driver.
    pub serial_modem_status_unavailable: &'static str,
    /// Button that dismisses the serial status bar notice.
    pub serial_note_dismiss: &'static str,
    /// Notice when a serial write was only partially accepted (`{sent}`, `{requested}`).
    pub serial_send_incomplete: &'static str,
    /// Notice when the serial driver reported a known count of lost bytes (`{lost}`, `{text}`).
    pub serial_receive_overflow_count: &'static str,
    /// Notice when the serial driver reported lost bytes (`{text}`).
    pub serial_receive_overflow: &'static str,
    /// Note when closing a serial port discarded queued frames (`{frames}`, `{bytes}`).
    pub serial_close_discarded: &'static str,
    /// Note when closing a serial port timed out while driver held the port (`{ms}`).
    pub serial_close_still_held: &'static str,
    /// Conjunction between secondary serial error causes.
    pub serial_or: &'static str,
    /// Tooltip on a detected serial port chip when offline (`{port}`).
    pub serial_switch_port_hint: &'static str,
    /// Control that asks the system for the serial ports again.
    pub serial_ports_refresh: &'static str,
    /// Headline of a serial port list that could not be read.
    pub serial_ports_failed: &'static str,
    /// Headline of an answer that listed no serial ports at all.
    pub serial_ports_empty: &'static str,
    /// Headline of a port list that does not hold the saved device.
    pub serial_ports_missing: &'static str,
    /// Lead-in of the ports the system did report.
    pub serial_ports_attached: &'static str,
    /// What to do about a device that is not attached, in the port list row.
    pub serial_ports_hint: &'static str,
    /// Note that a serial session closed while its port was still held.
    pub serial_still_held: &'static str,

    /// Button that opens the file view of a remote session.
    pub files_open: &'static str,
    /// Button that lists the parent directory.
    pub files_up: &'static str,
    /// Button that lists the current directory again.
    pub files_refresh: &'static str,
    /// Row that leads to the parent directory.
    pub files_parent_row: &'static str,
    /// Shown while a directory is being read.
    pub files_loading: &'static str,
    /// Shown when a directory is really empty.
    pub files_empty: &'static str,
    /// Next step under the empty-directory line.
    pub files_empty_hint: &'static str,
    /// Shown while no path is known yet.
    pub files_unknown_path: &'static str,
    /// Shown when a directory could not be read.
    pub files_failed: &'static str,
    /// Said beside a file view failure, so the terminal is not read as failed too.
    pub files_terminal_note: &'static str,
    /// Said when this file source failed and the terminal is still connected.
    ///
    /// Refresh is the recovery: the session is not ended, so reconnect would do nothing.
    pub files_refresh_source: &'static str,
    /// Kind label of a directory entry.
    pub files_kind_directory: &'static str,
    /// Kind label of a file entry.
    pub files_kind_file: &'static str,
    /// Kind label of a symbolic link entry.
    pub files_kind_link: &'static str,
    /// Kind label of any other entry.
    pub files_kind_other: &'static str,
    /// Button that opens the new-folder form.
    pub files_new: &'static str,
    /// Button that opens the rename form of one entry.
    pub files_rename: &'static str,
    /// Column header of the POSIX permissions cell in the remote listing.
    pub files_permissions: &'static str,
    /// Context-menu action and form title that changes POSIX permissions (chmod).
    pub files_chmod: &'static str,
    /// Placeholder of the octal POSIX permissions field.
    pub files_chmod_placeholder: &'static str,
    /// Confirm button of the POSIX permissions form.
    pub files_chmod_confirm: &'static str,
    /// Button that asks the delete question about one entry.
    pub files_delete: &'static str,
    /// Placeholder of the field that names a new folder.
    pub files_new_placeholder: &'static str,
    /// Placeholder of the field that holds the new name of an entry.
    pub files_rename_placeholder: &'static str,
    /// Button that sends the new directory.
    pub files_create: &'static str,
    /// Button that sends the rename.
    pub files_rename_confirm: &'static str,
    /// Button that sends the deletion.
    pub files_delete_confirm: &'static str,
    /// Button that closes a form without sending anything.
    pub files_cancel: &'static str,
    /// Label introducing the full path a question is about.
    pub files_target_label: &'static str,
    /// Label introducing the kind of the entry a question is about.
    pub files_kind_label: &'static str,
    /// Said about a directory that is deleted with everything inside it.
    pub files_delete_recursive: &'static str,
    /// Said about a file that is deleted.
    pub files_delete_file: &'static str,
    /// Said while a change waits for the server.
    pub files_change_pending: &'static str,
    /// Heading of a change the server applied completely.
    pub files_change_done: &'static str,
    /// Heading of a change the server refused in part.
    pub files_change_failed: &'static str,
    /// Word before the count of paths a change really reached.
    pub files_change_changed: &'static str,
    /// Reason a change cannot be asked for yet.
    pub files_problem_no_directory: &'static str,
    /// Reason: the name is empty.
    pub files_problem_empty: &'static str,
    /// Reason: the name is "." or "..".
    pub files_problem_navigation: &'static str,
    /// Reason: the name holds a separator.
    pub files_problem_separator: &'static str,
    /// Reason: the name is already in the listing.
    pub files_problem_taken: &'static str,
    /// Reason: the entry is not in the listing any more.
    pub files_problem_missing: &'static str,
    /// Reason: the new name is the old one.
    pub files_problem_unchanged: &'static str,
    /// Reason: the octal POSIX permissions mode is invalid.
    pub files_problem_invalid_permissions: &'static str,
    /// Remote source in the file browser.
    pub files_show_remote: &'static str,
    /// Said while following waits for a shell that has not reported a directory.
    pub files_follow_no_report: &'static str,
    /// Said after browsing by hand turned following off.
    pub files_follow_manual: &'static str,
    /// Said when the reported directory could not be read. The path is appended.
    pub files_follow_unreadable: &'static str,
    /// The switch that makes the remote column follow the shell's own directory, and
    /// its state while it is on, in its tooltip (R15).
    pub files_follow_on: &'static str,
    /// The follow switch's state while it is off, in its tooltip (R15).
    pub files_follow_off: &'static str,
    /// Button that uploads one local file into the remote directory on screen.
    pub files_to_remote: &'static str,
    /// Button that downloads one remote file into the local directory on screen.
    pub files_to_local: &'static str,
    /// Said about a directory deleted on this computer, including its contents.
    pub files_delete_recursive_local: &'static str,
    /// Said about a file deleted on this computer.
    pub files_delete_file_local: &'static str,
    /// Said while a local change has not been listed again.
    pub files_change_pending_local: &'static str,
    /// Heading when this computer applied a change.
    pub files_change_done_local: &'static str,
    /// Heading when this computer did not apply every part of a change.
    pub files_change_failed_local: &'static str,
    /// Local failure: the path is not there. The path is appended.
    pub files_local_not_found: &'static str,
    /// Local failure: this account may not read the path. The path is appended.
    pub files_local_denied: &'static str,
    /// Local failure: the path is not a directory. The path is appended.
    pub files_local_not_directory: &'static str,
    /// Local failure: the disk or volume went away. The reason is appended.
    pub files_local_lost: &'static str,
    /// Local failure: the computer refused the request. The reason is appended.
    pub files_local_refused: &'static str,
    /// Local failure: the name is already taken. The path is appended.
    pub files_local_exists: &'static str,
    /// Local failure: the folder cannot be listed at all. The reason is appended.
    pub files_local_unavailable: &'static str,
    /// Label of the root breadcrumb on this computer.
    pub files_local_root: &'static str,
    /// Tooltip of the name header while the column is sorted by name, A to Z.
    pub files_sort_asc: &'static str,
    /// Tooltip of the name header while the column is sorted by name, Z to A.
    pub files_sort_desc: &'static str,
    /// Tooltip of the size header while the column is sorted by size, smallest first.
    pub files_sort_size_asc: &'static str,
    /// Tooltip of the size header while the column is sorted by size, largest first.
    pub files_sort_size_desc: &'static str,
    /// Tooltip of the modified header while the column is sorted newest first.
    pub files_sort_modified_new: &'static str,
    /// Tooltip of the modified header while the column is sorted oldest first.
    pub files_sort_modified_old: &'static str,
    /// Placeholder of the field that filters one column's names.
    pub files_filter_placeholder: &'static str,
    /// How many names the filter lets through, out of how many the listing holds.
    pub files_filter_count: &'static str,
    /// How many names the listing holds, while no filter narrows it.
    pub files_item_count: &'static str,
    /// Button that clears the filter of one column.
    pub files_filter_clear: &'static str,
    /// Said instead of the listing when the filter matches no name.
    pub files_filter_none: &'static str,
    /// How many entries one column has marked.
    pub files_marked_count: &'static str,
    /// Button that marks every name the filter lets through.
    pub files_mark_all: &'static str,
    /// Button that drops the marks of one column.
    pub files_clear_marks: &'static str,
    /// Button that uploads every marked local file. The count is filled in.
    pub files_upload_selected: &'static str,
    /// Button that downloads every marked remote file. The count is filled in.
    pub files_download_selected: &'static str,
    /// Button that deletes every marked entry. The count is filled in.
    pub files_delete_selected: &'static str,
    /// Menu line that deletes the whole marked batch, said where the row is right-clicked.
    pub files_delete_marked: &'static str,
    /// Button that copies the paths of every marked entry. The count is filled in.
    pub files_copy_selected: &'static str,
    /// How the marks are made, said beside them.
    pub files_marked_hint: &'static str,
    /// What deleting several entries really covers. The counts are filled in.
    pub files_delete_many_note: &'static str,
    /// What a multi-entry delete question is about.
    pub files_delete_many_target: &'static str,
    /// Button that shows the terminal and the files side by side again.
    pub files_mode_dock: &'static str,
    /// Button that gives the whole area to the files.
    pub files_mode_focus: &'static str,
    /// Toast: several uploads were queued. The count is filled in.
    pub files_uploaded_selected: &'static str,
    /// Toast: several downloads were queued. The count is filled in.
    pub files_downloaded_selected: &'static str,
    /// Beside the transfer list: how many folders a batch left out. The count is
    /// filled in.
    pub files_batch_folders_skipped: &'static str,
    /// Heading of the transfer list of a session.
    pub transfers_heading: &'static str,
    /// Said of a task the connection has taken but whose first byte has not arrived.
    pub transfers_queued_note: &'static str,
    /// The time the missing bytes take at the measured speed; the duration is filled in.
    pub transfers_remaining: &'static str,
    /// Said when a session has no transfer yet.
    pub transfers_empty: &'static str,
    /// Button that asks for the local file to upload.
    pub transfers_upload: &'static str,
    /// Button that sends an upload.
    pub transfers_upload_confirm: &'static str,
    /// Placeholder of the field that holds the local file to upload.
    pub transfers_upload_placeholder: &'static str,
    /// Button that asks where one entry is downloaded to.
    pub transfers_download: &'static str,
    /// Button that sends a download.
    pub transfers_download_confirm: &'static str,
    /// Placeholder of the field that holds the local folder.
    pub transfers_download_placeholder: &'static str,
    /// Button that stops a transfer.
    pub transfers_cancel: &'static str,
    /// Button that starts a new task for one that did not finish.
    pub transfers_retry: &'static str,
    /// Word before the partial file a failed transfer left behind.
    pub transfers_residue: &'static str,
    /// Question asked before an existing target is replaced.
    pub transfers_overwrite_question: &'static str,
    /// Answer that replaces the existing target.
    pub transfers_overwrite_replace: &'static str,
    /// Answer that keeps the existing target.
    pub transfers_overwrite_keep: &'static str,
    /// Reason: the path is empty.
    pub transfers_problem_empty_path: &'static str,
    /// Reason: the path names no file.
    pub transfers_problem_no_name: &'static str,
    /// Reason: the source names no file.
    pub transfers_problem_no_source: &'static str,
    /// Reason: no directory is known for the target.
    pub transfers_problem_no_directory: &'static str,
    /// Reason: the connection cannot take the command.
    pub transfers_problem_no_connection: &'static str,
    /// Reason: the source is a directory and recursion was not chosen.
    pub transfers_problem_needs_recursion: &'static str,
    /// Label of the protocol switch in a transfer question.
    pub transfers_protocol: &'static str,
    /// Protocol name of the SFTP subsystem.
    pub transfers_protocol_sftp: &'static str,
    /// Protocol name of the traditional SCP protocol.
    pub transfers_protocol_scp: &'static str,
    /// The sentence that says what choosing SCP changes.
    pub transfers_protocol_note: &'static str,
    /// Label of the toggle that copies a directory with its contents.
    pub transfers_recursive: &'static str,
    /// Label of the remote directory an upload would land in.
    pub transfers_remote_directory: &'static str,
    /// Label of the remote path a download would copy.
    pub transfers_remote_path: &'static str,
    /// The full path an upload lands at, said only when it differs from the typed
    /// directory; `{path}` is that path.
    pub transfers_lands_at: &'static str,
    /// Why directory browsing failing does not stop a copy over SCP.
    pub files_sftp_scp_hint: &'static str,
    /// Question asked before a session with running transfers is closed.
    pub transfers_close_question: &'static str,
    /// Answer that keeps a session open.
    pub transfers_close_cancel: &'static str,
    /// Answer that closes the session and cancels its transfers.
    pub transfers_close_confirm: &'static str,
    /// Button that continues a checkpointed partial file.
    pub transfers_resume: &'static str,
    /// Button that starts again from the first byte.
    pub transfers_restart: &'static str,
    /// Word before a confirmed offset that can be resumed.
    pub transfers_resume_from: &'static str,
    /// Button that shows a downloaded file in the system's file manager.
    pub transfers_reveal: &'static str,
    /// Button that removes one finished transfer from the list.
    pub transfers_remove: &'static str,
    /// Resume refused because the source changed.
    pub transfers_resume_source: &'static str,
    /// Resume refused because the partial file could not be checked.
    pub transfers_resume_unverifiable: &'static str,
    /// Resume refused because the target cannot continue a partial file.
    pub transfers_resume_unsupported: &'static str,
    /// Resume refused because the partial file is damaged.
    pub transfers_resume_damaged: &'static str,
    /// Question before the application closes with transfers still running.
    pub transfers_close_app_question: &'static str,
    /// Answer that keeps the application open.
    pub transfers_close_app_cancel: &'static str,
    /// Answer that closes the application and stops its transfers.
    pub transfers_close_app_confirm: &'static str,
    /// Label before the host a transfer belongs to.
    pub transfers_host: &'static str,
    pub transfer_details: &'static str,
    pub transfer_source: &'static str,
    pub transfer_destination: &'static str,
    pub transfer_checkpoint: &'static str,
    /// Placeholder of the palette's search field.
    pub palette_placeholder: &'static str,
    /// Shown when nothing in the palette matches.
    pub palette_empty: &'static str,
    /// Palette group: open sessions.
    pub palette_group_sessions: &'static str,
    /// Palette group: shells to start.
    pub palette_group_shells: &'static str,
    /// Palette group: saved hosts.
    pub palette_group_hosts: &'static str,
    /// Palette group: pages.
    pub palette_group_navigate: &'static str,
    /// Palette group: window actions.
    pub palette_group_actions: &'static str,
    /// Palette group: saved shortcut commands.
    pub palette_group_snippets: &'static str,
    /// Palette action: close the session on screen.
    pub palette_close_tab: &'static str,
    /// Palette action: switch the interface language.
    pub palette_language: &'static str,
    /// Palette action: step the text size.
    pub palette_text_size: &'static str,
    /// Palette action: drop the current tab's name and go back to its automatic title.
    pub palette_restore_tab_title: &'static str,
    /// Palette action: clear the current tab's distinguishing colour.
    pub palette_clear_tab_accent: &'static str,
    /// Marks the session already on screen.
    pub palette_current: &'static str,
    /// Footer hint: arrow keys.
    pub palette_key_move: &'static str,
    /// Footer hint: Enter.
    pub palette_key_run: &'static str,
    /// Footer hint: Escape.
    pub palette_key_close: &'static str,
    /// Tab menu: open another session like this one.
    pub tab_menu_duplicate: &'static str,
    /// Tab menu: close this tab.
    pub tab_menu_close: &'static str,
    /// Tab menu: close every other tab.
    pub tab_menu_close_others: &'static str,
    /// Tab menu: close the tabs after this one.
    pub tab_menu_close_right: &'static str,
    /// Session menu: show the terminal.
    pub session_menu_open: &'static str,
    /// Session menu: start a closed session again.
    pub session_menu_reopen: &'static str,
    /// Session menu: close the tab, keep the record.
    pub session_menu_close: &'static str,
    /// Session menu: close if needed and remove the record.
    pub session_menu_remove: &'static str,
    /// Session menu and list: remove every closed record.
    pub session_menu_remove_closed: &'static str,
    /// Tooltip of the row's more-actions button.
    pub session_more: &'static str,
    /// List toolbar: how many closed records there are, before the count.
    pub session_closed_summary: &'static str,
    /// Text field menu: cut the selection.
    pub field_cut: &'static str,
    /// Text field menu: copy the selection.
    pub field_copy: &'static str,
    /// Text field menu: paste.
    pub field_paste: &'static str,
    /// Text field menu: select everything.
    pub field_select_all: &'static str,
    /// Tooltip: show a hidden password.
    pub field_reveal: &'static str,
    /// Tooltip: hide the password again.
    pub field_conceal: &'static str,
    /// Button beside a path field that opens the system file chooser.
    pub field_browse: &'static str,
    /// Host dialog: heading of the sign-in choice.
    pub host_auth_title: &'static str,
    /// Host dialog: label of the key passphrase field.
    pub host_secret_passphrase: &'static str,
    /// Host dialog: checkbox that keeps the password.
    pub host_remember_password: &'static str,
    /// Host dialog: checkbox that keeps the passphrase.
    pub host_remember_passphrase: &'static str,
    /// Host dialog: where a remembered secret is kept.
    pub host_remember_note: &'static str,
    /// Host dialog: placeholder of the secret field when one is saved.
    pub host_secret_saved_placeholder: &'static str,
    /// Host dialog: the vault refused the secret; the reason follows.
    pub host_secret_failed: &'static str,
    /// Host dialog: label of the startup command.
    pub host_startup_label: &'static str,
    /// Host dialog: placeholder of the startup command.
    pub host_startup_placeholder: &'static str,
    /// Host dialog: what the startup command does.
    pub host_startup_note: &'static str,
    /// Label of the X11 forwarding choice (R11).
    pub x11_label: &'static str,
    /// The three X11 modes, as a chooser shows them.
    pub x11_off_label: &'static str,
    /// The mode bound by the X11 SECURITY extension, like `ssh -X`.
    pub x11_restricted_label: &'static str,
    /// The mode without those limits, like `ssh -Y`.
    pub x11_trusted_label: &'static str,
    /// What X11 forwarding is and why off is the default.
    pub x11_note: &'static str,
    /// Heading of the per-connection X11 choice.
    pub x11_connect_label: &'static str,
    /// Title of the trusted-mode risk confirmation.
    pub x11_trusted_title: &'static str,
    /// What the trusted mode lets a remote program do.
    pub x11_trusted_body: &'static str,
    /// Answer that turns the trusted mode on for this connection.
    pub x11_trusted_confirm: &'static str,
    /// Answer that keeps forwarding but with the security extension limits.
    pub x11_trusted_restricted: &'static str,
    /// Answer that does not connect at all.
    pub x11_trusted_cancel: &'static str,
    /// Session bar: no X11 forwarding for this session.
    pub x11_bar_off: &'static str,
    /// Session bar: the request is on its way.
    pub x11_bar_enabling: &'static str,
    /// Session bar: forwarding is available.
    pub x11_bar_ready: &'static str,
    /// Session bar: forwarding could not be used.
    pub x11_bar_failed: &'static str,
    /// Host dialog: SSH agent forwarding heading (R1).
    pub agent_forward_label: &'static str,
    /// Host dialog: SSH agent forwarding disabled option.
    pub agent_forward_off_label: &'static str,
    /// Host dialog: SSH agent forwarding enabled option.
    pub agent_forward_on_label: &'static str,
    /// Host dialog: what SSH agent forwarding does and why off is default.
    pub agent_forward_note: &'static str,
    /// Host dialog: explicit security risk warning shown when agent forwarding is enabled.
    pub agent_forward_warning: &'static str,
    /// Session bar: SSH agent forwarding is off.
    pub agent_forward_bar_off: &'static str,
    /// Session bar: SSH agent forwarding request is in flight.
    pub agent_forward_bar_enabling: &'static str,
    /// Session bar: SSH agent forwarding is active.
    pub agent_forward_bar_ready: &'static str,
    /// Session bar: SSH agent forwarding failed or was refused.
    pub agent_forward_bar_failed: &'static str,
    /// Connection form: heading for an SSH keyboard-interactive challenge (R1).
    pub remote_challenge_title: &'static str,
    /// Connection form: explanation for an SSH keyboard-interactive challenge.
    pub remote_challenge_body: &'static str,
    /// Connection form: submit answers to an SSH keyboard-interactive challenge.
    pub remote_challenge_submit: &'static str,
    /// Connection form: cancel an SSH keyboard-interactive challenge.
    pub remote_challenge_cancel: &'static str,
    /// Connection progress: waiting for user input on an interactive auth prompt.
    pub remote_challenge_waiting: &'static str,
    /// Host dialog: save and open a connection at once.
    pub host_save_connect: &'static str,
    /// Connection form: a remembered secret could not be read; the reason follows.
    pub remote_saved_secret_failed: &'static str,
    /// Theme value: follow the operating system.
    pub theme_system: &'static str,
    /// Theme value: light.
    pub theme_light: &'static str,
    /// Theme value: dark.
    pub theme_dark: &'static str,
    /// Palette action: step the theme.
    pub palette_theme: &'static str,
    /// Motion value: animations play.
    pub motion_full: &'static str,
    /// Motion value: animations are skipped.
    pub motion_reduced: &'static str,
    /// Palette action: switch reduced motion.
    pub palette_motion: &'static str,
    /// Opens a connection that is not saved as a host first.
    pub quick_connect: &'static str,
    /// Explains that a quick connection does not write a host record.
    pub quick_connect_hint: &'static str,
    /// Title of the quick-connection form.
    pub quick_connect_title: &'static str,
    /// Saves a successful quick connection as a host.
    pub quick_save_host: &'static str,
    /// Shown after that host was written.
    pub quick_saved: &'static str,
    /// Shown while a quick connection has not been saved.
    pub quick_unsaved_note: &'static str,
    /// Heading above connection attempts that are not the one on screen.
    pub attempt_others: &'static str,
    /// Cancels one connection attempt.
    pub attempt_cancel: &'static str,
    /// Palette group: hosts that were really reached, newest first.
    pub palette_group_recent: &'static str,
    /// Quick connect rejects an out-of-range or malformed port.
    pub quick_port_invalid: &'static str,
    /// Quick connect: what to show when the port field is blank.
    pub quick_port_blank: &'static str,
    /// Quick connect: the port field is the one to change.
    pub quick_fix_port: &'static str,
    /// Quick connect: a blank address left the connection with no name.
    pub quick_invalid_name: &'static str,
    /// Quick connect: the address field is empty.
    pub quick_invalid_address: &'static str,
    /// Quick connect: the address field contains whitespace.
    pub quick_invalid_address_space: &'static str,
    /// Quick connect: the user field is empty.
    pub quick_invalid_user: &'static str,
    /// Shown after a quick connection was saved, as the next step.
    pub quick_saved_next: &'static str,
    /// The host file could not be written while saving a quick connection.
    pub quick_save_write_failed: &'static str,
    /// What to do after that write failed.
    pub quick_save_write_next: &'static str,
    /// A quick connection's identifier is already a saved host.
    pub quick_save_duplicate: &'static str,
    /// What to do when that identifier is already saved.
    pub quick_save_duplicate_next: &'static str,
    /// The host to update is not in the file.
    pub quick_save_unknown: &'static str,
    /// What to do when the host is not in the file.
    pub quick_save_unknown_next: &'static str,
    /// The saved hosts disagree, so this one was not written.
    pub quick_save_inconsistent: &'static str,
    /// What to do when the saved hosts disagree.
    pub quick_save_inconsistent_next: &'static str,
    /// Host dialog: heading of the ordered jump list.
    pub host_jump_title: &'static str,
    /// Host dialog: shown when the jump list is empty.
    pub host_jump_empty: &'static str,
    /// Host dialog: opens the picker that adds a saved host to the jump list.
    pub host_jump_add: &'static str,
    /// Host dialog: moves a jump earlier.
    pub host_jump_up: &'static str,
    /// Host dialog: moves a jump later.
    pub host_jump_down: &'static str,
    /// Host dialog: removes a jump.
    pub host_jump_remove: &'static str,
    /// Host dialog: label of the ProxyCommand field.
    pub host_proxy_label: &'static str,
    /// Host dialog: placeholder of the ProxyCommand field.
    pub host_proxy_placeholder: &'static str,
    /// Host dialog: the command is stored and not run from the form.
    pub host_proxy_note: &'static str,
    /// Host dialog: both a jump list and a ProxyCommand are set.
    pub host_proxy_conflict: &'static str,
    /// Connection form: the node the missing credentials belong to.
    pub remote_asking_hop: &'static str,
    /// Connection form: title of the ProxyCommand confirmation.
    pub remote_proxy_title: &'static str,
    /// Connection form: run the expanded ProxyCommand.
    pub remote_proxy_confirm: &'static str,
    /// Connection form: do not run the ProxyCommand.
    pub remote_proxy_refuse: &'static str,
    /// Import preview: label in front of a ProxyCommand.
    pub import_proxy_label: &'static str,
    /// Import preview: label in front of a jump hop.
    pub import_jump_label: &'static str,
    /// Import preview: label in front of a forwarding rule.
    pub import_forward_label: &'static str,
    /// Import: hosts were written and the forwarding file was not.
    pub import_forwards_failed: &'static str,
    /// Pane: split the active pane to the right.
    pub pane_split_right: &'static str,
    /// Pane: split the active pane downward.
    pub pane_split_down: &'static str,
    /// Pane: the active pane fills its tab.
    pub pane_zoom: &'static str,
    /// Pane: leave zoom and show the other panes.
    pub pane_unzoom: &'static str,
    /// Marks the pane that receives the keyboard.
    pub pane_active: &'static str,
    /// Names one pane of a split by its slot: the word, then the number.
    pub pane_label: &'static str,
    /// A restored pane that has not been started.
    pub pane_pending: &'static str,
    /// Explains that a pending pane has no process and no old output.
    pub pane_pending_body: &'static str,
    /// Starts the pane the user is looking at. Nothing starts before this.
    pub pane_connect: &'static str,
    /// Starts every waiting local pane of the tab at once.
    pub pane_connect_all: &'static str,
    /// Removes one pane.
    pub pane_remove: &'static str,
    /// Closes one pane and leaves the others running.
    pub pane_close: &'static str,
    /// Shrinks the active pane along its split.
    pub pane_resize_less: &'static str,
    /// Grows the active pane along its split.
    pub pane_resize_more: &'static str,
    /// Tab menu: move this tab toward the start.
    pub tab_menu_move_left: &'static str,
    /// Tab menu: move this tab toward the end.
    pub tab_menu_move_right: &'static str,
    /// Tab menu: detach this tab into a fresh window without disconnecting (R5).
    pub tab_menu_move_to_new_window: &'static str,
    /// Tab menu: move this tab into an existing sibling window `{number}` (R5).
    pub tab_menu_move_to_window: &'static str,
    /// Action label for opening a fresh window (R5).
    pub new_window: &'static str,
    /// Secondary description for opening a fresh window (R5).
    pub new_window_hint: &'static str,
    /// Drag hint shown when a tab is dragged vertically out of the tab strip (R5).
    pub tab_drag_tear_off_hint: &'static str,
    /// Warning shown when trying to move a tab whose session is still handshaking (R5).
    pub tab_move_blocked_connecting: &'static str,
    /// Tab menu: give this tab a name of its own.
    pub tab_menu_rename: &'static str,
    /// Title of the tab-name dialog.
    pub tab_rename_title: &'static str,
    /// Placeholder of the tab-name field.
    pub tab_rename_placeholder: &'static str,
    /// Explains what a tab name replaces, and what it never replaces.
    pub tab_rename_hint: &'static str,
    /// Saves the tab name.
    pub tab_rename_save: &'static str,
    /// Explains the automatic title when the draft is blank.
    pub tab_rename_empty: &'static str,
    /// Clears the model name and goes back to the automatic title.
    pub tab_rename_auto: &'static str,
    /// The maximum length of a tab name.
    pub tab_rename_limit: &'static str,
    /// An explicit edit to keep only the part of a name that fits.
    pub tab_rename_trim: &'static str,
    /// Heading above the colour choices of one tab.
    pub tab_accent_label: &'static str,
    /// No colour chosen for this tab.
    pub tab_accent_none: &'static str,
    /// Tab colour: blue.
    pub tab_accent_iris: &'static str,
    /// Tab colour: violet.
    pub tab_accent_violet: &'static str,
    /// Tab colour: teal.
    pub tab_accent_teal: &'static str,
    /// Tab colour: yellow-green.
    pub tab_accent_lime: &'static str,
    /// Tab colour: orchid pink.
    pub tab_accent_orchid: &'static str,
    /// Tab colour: warm clay.
    pub tab_accent_clay: &'static str,
    /// Title of the list of every open tab.
    pub tab_list_title: &'static str,
    /// The button at the strip's left end while tabs are hidden past it (R2).
    pub tabs_scroll_start: &'static str,
    /// The button at the strip's right end while tabs are hidden past it (R2).
    pub tabs_scroll_end: &'static str,
    /// Explains the tab list: strip order, and choosing one shows it.
    pub tab_list_hint: &'static str,
    /// Placeholder of the search box inside the all-tabs overlay.
    pub tab_list_search_placeholder: &'static str,
    /// Empty state shown when no open tab matches the all-tabs search filter.
    pub tab_list_empty_search: &'static str,
    /// Toast shown when reopening a recently closed session whose saved host was deleted.
    pub session_reopen_missing_host: &'static str,
    /// Mark on a tab whose shell rang the bell in the background.
    pub tab_mark_bell: &'static str,
    /// Mark on a tab where a shell-reported command ended in the background.
    pub tab_mark_finished: &'static str,
    /// Tooltip of the bell mark: what it means and that viewing clears it.
    pub tab_mark_bell_hint: &'static str,
    /// Tooltip of the command-end mark: what it means and that viewing clears it.
    pub tab_mark_finished_hint: &'static str,
    /// A host id in a pane is not in the saved book.
    pub pane_missing_host: &'static str,
    /// What to do about a pane whose host is missing.
    pub pane_missing_next: &'static str,
    /// The saved active tab id is not in the workspace.
    pub workspace_dangling_tab: &'static str,
    /// The saved active pane id is not on its tab.
    pub workspace_dangling_pane: &'static str,
    /// Classic terminal mode, restored as a preference only.
    pub pane_mode_classic: &'static str,
    /// Command-block mode, restored as a preference. Output is not brought back.
    pub pane_mode_integrated: &'static str,
    /// Toolbar: show command blocks when the shell reports them.
    pub terminal_mode_blocks: &'static str,
    /// Command block that has not ended.
    pub terminal_block_running: &'static str,
    /// Command block whose exit code was not reported.
    pub terminal_block_unknown: &'static str,
    /// Label before a reported exit code.
    pub terminal_block_exit: &'static str,
    /// Opens a command block's details.
    pub terminal_block_details: &'static str,
    /// Copies one block's command.
    pub terminal_block_copy_command: &'static str,
    /// Copies one block's retained output.
    pub terminal_block_copy_output: &'static str,
    /// Copies one block's retained output, named as retained because part was dropped.
    pub terminal_block_copy_output_retained: &'static str,
    /// Copies one block's command and output.
    pub terminal_block_copy_both: &'static str,
    /// Copies one block's command and retained output, named as retained.
    pub terminal_block_copy_both_retained: &'static str,
    /// Note above a block's retained output: earlier output is not kept.
    pub terminal_block_omitted: &'static str,
    /// Runs the block's command again, as a new execution.
    pub terminal_block_rerun: &'static str,
    /// Why a rerun is not offered: the command is still running.
    pub terminal_rerun_running: &'static str,
    /// Why a rerun is not offered: the block recorded no command text.
    pub terminal_rerun_empty: &'static str,
    /// Why a rerun is not offered: the block is no longer kept.
    pub terminal_rerun_gone: &'static str,
    /// Why a rerun is not offered: the session cannot take input.
    pub terminal_rerun_not_live: &'static str,
    /// The duration of a block whose end marker never paired with its start.
    pub terminal_duration_unknown: &'static str,
    /// Empty block list: nothing matches the stated cause.
    pub terminal_blocks_empty: &'static str,
    /// Empty-list cause: the query, quoted.
    pub terminal_blocks_cause_query: &'static str,
    /// Empty-list cause: the filter, named.
    pub terminal_blocks_cause_filter: &'static str,
    /// Empty-list cause: the query and the filter together.
    pub terminal_blocks_cause_both: &'static str,
    /// Drops the query and the filter so every block is listed again.
    pub terminal_blocks_clear: &'static str,
    /// Opens search of this terminal's history and command blocks.
    pub terminal_search: &'static str,
    /// Shown when a search matches nothing in this terminal.
    pub terminal_search_empty: &'static str,
    /// Shown when a query cannot be read as a regular expression.
    pub terminal_search_invalid: &'static str,
    /// Shown beside the count while output that arrived has not been counted yet.
    pub terminal_search_updating: &'static str,
    /// Shown when the match the reader was on was dropped by the scrollback limit.
    pub terminal_search_evicted: &'static str,
    /// Why search cannot open while a full-screen program owns the screen.
    pub terminal_search_unavailable: &'static str,
    /// Moves to the next history match.
    pub terminal_search_next: &'static str,
    /// Moves to the previous history match.
    pub terminal_search_previous: &'static str,
    /// Switch: a match must also agree on upper and lower case.
    pub terminal_search_case: &'static str,
    /// Switch: the query is a regular expression instead of literal text.
    pub terminal_search_regex: &'static str,
    /// Closes the history search.
    pub terminal_search_close: &'static str,
    /// The keys the bar answers while it holds the keyboard.
    pub terminal_search_keys: &'static str,
    /// Shown while the bar is open but the terminal has the keyboard again.
    pub terminal_search_keyboard_terminal: &'static str,
    /// Title of the paste confirmation.
    pub terminal_paste_title: &'static str,
    /// Label for the session a paste would be sent to.
    pub terminal_paste_target: &'static str,
    /// Confirms a paste into the session named above it.
    pub terminal_paste_confirm: &'static str,
    /// Drops a paste without sending it.
    pub terminal_paste_cancel: &'static str,
    /// Unit after the number of lines in a paste.
    pub terminal_paste_lines: &'static str,
    /// Line of the confirmation that says a saved command runs once it is confirmed.
    pub terminal_paste_runs: &'static str,
    /// Confirms a saved command that will run once it is written.
    pub terminal_paste_run_confirm: &'static str,
    /// Enhanced mode, but the shell has not emitted integration markers.
    pub terminal_no_blocks: &'static str,
    /// Integration was seen and then stopped being trustworthy.
    pub terminal_blocks_failed: &'static str,
    /// Filter: every command block.
    pub terminal_filter_all: &'static str,
    /// Filter: commands that have not ended.
    pub terminal_filter_running: &'static str,
    /// Filter: commands with no exit code.
    pub terminal_filter_unknown: &'static str,
    /// Filter: commands that exited non-zero.
    pub terminal_filter_failed: &'static str,
    /// Filter: commands that exited zero. Not a generic success.
    pub terminal_filter_zero: &'static str,
    /// Navigation entry: forwarding rules.
    pub nav_forwards: &'static str,
    /// One-line description of the forwarding page.
    pub nav_forwards_summary: &'static str,
    /// Empty forwarding page title.
    pub empty_forwards_title: &'static str,
    /// Empty forwarding page body. Restore does not listen.
    pub empty_forwards_body: &'static str,
    /// Runtime: saved, not started.
    pub forward_saved: &'static str,
    /// Runtime: start sent, not confirmed.
    pub forward_starting: &'static str,
    /// Runtime: the listener is up.
    pub forward_listening: &'static str,
    /// Runtime: the user stopped it.
    pub forward_stopped: &'static str,
    /// Runtime: the last start failed.
    pub forward_failed: &'static str,
    /// Starts the selected rule.
    pub forward_start: &'static str,
    /// Stops the selected rule.
    pub forward_stop: &'static str,
    /// Saves the form without starting it.
    pub forward_save: &'static str,
    /// Deletes a saved rule.
    pub forward_delete: &'static str,
    /// Edits a saved rule.
    pub forward_edit: &'static str,
    /// Title of the non-loopback confirmation.
    pub forward_exposure_title: &'static str,
    /// Explains a listen on every interface.
    pub forward_exposure_all: &'static str,
    /// Explains a listen on one non-loopback address.
    pub forward_exposure_named: &'static str,
    /// Confirms the exposure and only then starts.
    pub forward_exposure_confirm: &'static str,
    /// Cancels a non-loopback start. The rule stays saved.
    pub forward_exposure_cancel: &'static str,
    /// Close question: these rules stop with this connection.
    pub forward_close_rules: &'static str,
    /// Close question for the application when forwards are listening.
    pub forward_close_app: &'static str,
    /// Button that opens the forwarding page for one host or session.
    pub forward_open: &'static str,
    /// The connection carrying a rule closed.
    pub forward_carrier_lost: &'static str,
    /// Shown when a pure forward connection is being opened.
    pub forward_connect_only: &'static str,
}

/// English copy.
pub static ENGLISH: Strings = Strings {
    nav_local: "Workspace",
    nav_local_summary: "Active terminals and remote sessions",
    nav_hosts: "Hosts",
    nav_hosts_summary: "Saved servers and SSH settings",
    nav_sessions: "Sessions",
    nav_sessions_summary: "Every open terminal",
    nav_transfers: "Transfers",
    nav_transfers_summary: "Uploads and downloads",
    empty_local_title: "No local shell is open",
    empty_local_body: "A local shell runs in the current directory of this machine and needs no network.",
    empty_hosts_title: "No saved hosts yet",
    empty_hosts_body: "A saved host keeps the address, port and user so a connection does not have to be retyped.",
    empty_sessions_title: "No session is open",
    empty_sessions_body: "Local and remote terminals appear here with their own name, type and state.",
    empty_transfers_title: "No transfer yet",
    empty_transfers_body: "Uploads and downloads list their source, target and progress here.",
    loading_title: "Waiting for real data",
    loading_body: "Nothing is shown here until the system reports what actually exists.",
    failed_title: "This could not be completed",
    recovery_label: "Suggested next step",
    recovery_retry: "Try again",
    recovery_create_host: "Create a host",
    recovery_import_config: "Import an SSH configuration",
    recovery_choose_shell: "Choose a shell",
    next_step: "Next step",
    primary_hosts: "New host",
    unavailable_notice: "This action is not available in this build, so nothing was started.",
    count_hosts: "hosts",
    count_host_one: "host",
    local_shell_fallback: "System shell",
    shell_custom_button: "Custom path",
    shell_custom_placeholder: "Program name or full path, then Enter",
    shell_none_found: "No shell was found on this machine. Enter a program path to start one.",
    terminal_live: "Running",
    terminal_failed: "Could not start",
    terminal_exited: "Exited",
    terminal_terminated: "Terminated",
    terminal_disconnected: "Disconnected",
    session_details_show: "Show details",
    session_details_hide: "Hide details",
    terminal_environment_unavailable: "Login environment unavailable: this shell starts with the \
         environment the application inherited",
    terminal_environment_unreadable: "The login shell returned no readable environment: this shell \
         starts with the environment the application inherited",
    terminal_environment_locale_replaced: "The locale was not UTF-8: this shell starts in a UTF-8 \
         locale instead",
    terminal_environment_locale_added: "No locale was inherited: this shell starts in a UTF-8 locale",
    terminal_copy: "Copy",
    terminal_smaller: "Smaller text",
    terminal_larger: "Larger text",
    shell_custom_hint: "Any program, by path",
    keys_search_placeholder: "Search actions or shortcuts",
    hosts_view_all: "All hosts",
    hosts_view_recent: "Recent connections",
    hosts_recent_empty: "No connection has been recorded yet. A host appears here after it really connected.",
    hosts_no_match: "No saved host matches this search.",
    host_field_name: "Name",
    host_field_address: "Address",
    host_field_port: "Port",
    host_field_user: "User",
    host_field_group: "Group",
    host_field_identity: "Key file",
    host_identity_note: "The host record stores only the path to the private key on this device.",
    host_editor_new: "New host",
    host_editor_edit: "Edit host",
    host_save: "Save host",
    host_cancel: "Cancel",
    host_edit: "Edit",
    host_delete: "Delete",
    host_delete_question: "Delete this saved host?",
    host_delete_confirm: "Delete host",
    host_delete_note: "This removes the saved connection from this device. Open sessions and remote files are unaffected.",
    hosts_saved: "Host saved. No connection was opened.",
    hosts_deleted: "Host deleted.",
    hosts_retry: "Read the file again",
    host_last_connected: "Last connected",
    host_connection_count: "connections",

    import_open: "Import SSH config",
    import_title: "Import an SSH configuration",
    import_path_label: "File",
    import_path_placeholder: "Path to an SSH config file",
    import_preview: "Preview",
    import_source_label: "Read from",
    import_read_only: "The file is only read; Shellune never writes to it.",
    import_limits_title: "Before importing",
    import_limits_none: "Every host in this file was read completely.",
    import_outcome_ready: "Importable",
    import_outcome_review: "Needs review",
    import_outcome_blocked: "Blocked",
    import_outcome_saved: "Already saved",
    import_not_offered: "not imported",
    import_ignored_label: "Not applied",
    import_include_label: "Included files were not read",
    import_match_label: "Match blocks were not evaluated",
    import_unmatched_proxy_label: "Proxy or forwarding rules no host here matches",
    import_nothing: "No host in this file can be imported as a direct connection yet.",
    import_all_saved: "Every host in this file is already saved.",
    import_apply: "Import hosts",
    import_applied: "Imported",
    import_review_count: "need review",
    import_skipped: "skipped",
    import_error_title: "Nothing was imported",
    import_path_required: "Name the configuration file to read.",
    auth_password: "Password",
    auth_key: "Key file",
    auth_key_passphrase: "Key file with passphrase",
    auth_agent: "System agent",
    auth_password_hint: "Used only for this connection. Shellune won’t save it.",
    auth_key_hint: "A readable private key the server authorizes.",
    auth_key_passphrase_hint: "The passphrase decrypts the key for this attempt only.",
    auth_agent_hint: "Signs with a key the system agent already holds.",
    auth_missing_password: "Enter the password for this host.",
    auth_missing_key: "Choose the private key file to use.",
    auth_missing_passphrase: "Enter the passphrase for this key.",
    remote_connect: "Connect",
    remote_idle: "Not connected yet",
    remote_connecting: "Connecting",
    remote_verifying: "Waiting for your decision",
    remote_live: "SSH session live",
    remote_failed: "Could not connect",
    remote_waiting: "Waiting for you",
    remote_wait_identity: "the server's identity",
    remote_cancel_attempt: "Cancel connection",
    trust_title: "Verify the server identity",
    trust_body: "Check this fingerprint with the server administrator. Accepting saves the key for future connections.",
    trust_algorithm: "Algorithm",
    trust_fingerprint: "SHA-256 fingerprint",
    trust_accept: "Trust and connect",
    trust_reject: "Reject",
    trust_rejected_note: "The identity was rejected, so no terminal was opened and no trust record was written.",
    trust_undelivered_note: "The connection attempt had already ended, so the identity was neither accepted nor stored. Connect again to see it once more.",
    remote_failure_title: "The connection did not open",
    remote_close: "Close the connection panel",
    session_kind_local: "Local",
    session_kind_remote: "SSH",
    session_kind_desktop: "Desktop",
    session_kind_serial: "Serial",
    connection_editor_new: "New connection",
    connection_editor_edit: "Edit connection",
    connection_field_protocol: "Protocol",
    connection_field_domain: "Domain",
    connection_field_certificate: "Certificate",
    connection_field_security: "Security",
    connection_field_device: "Device",
    connection_field_baud: "Baud rate",
    connection_field_data_bits: "Data bits",
    connection_field_parity: "Parity",
    connection_field_stop_bits: "Stop bits",
    connection_field_flow: "Flow control",
    connection_field_local_echo: "Local echo",
    connection_field_clipboard: "Share the clipboard",
    connection_field_drive_folder: "Map a local folder",
    connection_drive_folder_placeholder: "Leave empty to map no folder",
    connection_drive_folder_note: "The remote desktop sees this folder as the drive Shellune and cannot reach anything outside it.",
    connection_not_started_note: "Saving a connection opens nothing: it dials, or opens the device, only when you start a session.",
    connection_copy_suffix: " (copy)",
    connection_delete: "Delete connection",
    connection_delete_question: "Delete this saved connection?",
    connection_duplicate: "Duplicate",
    connection_saved: "Connection saved",
    connection_deleted: "Connection deleted",
    session_close: "Close session",
    session_reconnect: "Reconnect",
    session_reconnect_no_shell: "This session has no program recorded, so it cannot be started again.",
    session_reconnect_missing_host: "The saved host this session used is no longer there, so it cannot be connected to again.",
    session_reconnect_not_wired: "Starting this kind of session is not available yet, so nothing was started.",
    session_no_terminal: "This session has no terminal open",
    desktop_live: "Remote desktop",
    desktop_ended: "The remote desktop session ended",
    desktop_credentials_title: "Sign in to remote desktop",
    desktop_certificate_remember: "Remember this certificate for this host",
    desktop_certificate_changed: "The server certificate has changed. Verify the new fingerprint before trusting it.",
    desktop_certificate_title: "Verify server certificate",
    desktop_certificate_subject: "Issued to",
    desktop_certificate_issuer: "Issued by",
    desktop_certificate_trust: "Trust and connect",
    desktop_certificate_reject: "Reject",
    desktop_stage_connecting: "Opening the connection",
    desktop_stage_certificate: "Waiting for the certificate decision",
    desktop_stage_signing_in: "Signing in",
    desktop_stage_establishing: "Waiting for the first picture",
    desktop_wait_time: "Waiting",
    desktop_hide_controls: "Hide desktop controls",
    desktop_show_controls: "Show desktop controls",
    desktop_fullscreen_enter: "Full screen",
    desktop_fullscreen_exit: "Leave full screen",
    desktop_zoom_fit: "Fit",
    desktop_zoom_in: "Larger",
    desktop_zoom_out: "Smaller",
    desktop_notice_clipboard_refused: "This server does not allow the clipboard, so copy and paste stay on each side.",
    desktop_notice_clipboard_latin1: "This server's clipboard only takes Western characters; text with other characters was not sent.",
    desktop_notice_text_too_large: "Clipboard text over 1 MiB was cut to fit.",
    desktop_notice_image_too_large: "A clipboard image over 32 MiB was not passed on.",
    desktop_notice_drive_unavailable: "The local folder was not mapped ({reason}); the session goes on without it.",
    desktop_notice_drive_refused: "The server did not accept the mapped folder; the session goes on without it.",
    desktop_drive_missing: "it does not exist",
    desktop_drive_not_a_folder: "the path is a file",
    desktop_drive_not_absolute: "it is not a full path",
    desktop_drive_too_long: "the path is too long",
    desktop_drive_no_access: "it cannot be read",
    desktop_drive_not_added: "the drive could not be set up",
    desktop_drive_other: "the reason is unknown",
    desktop_notice_dismiss: "Dismiss",
    desktop_special_keys: "Keys",
    desktop_special_keys_hint: "Send special key combination",
    desktop_key_ctrl_alt_del: "Ctrl+Alt+Del",
    desktop_key_alt_tab: "Alt+Tab",
    desktop_key_alt_f4: "Alt+F4",
    desktop_key_ctrl_shift_esc: "Ctrl+Shift+Esc",
    desktop_key_lock_screen: "Lock Screen (Win+L)",
    desktop_key_win: "Win / Super",
    desktop_key_print_screen: "PrintScreen",
    desktop_type_clipboard: "Type clipboard",
    desktop_type_clipboard_hint: "Type clipboard text as keystrokes",
    desktop_typing_clipboard: "Typing clipboard…",
    desktop_typing_cancel: "Cancel",
    desktop_type_clipboard_cancelled: "Stopped typing clipboard",
    desktop_type_clipboard_empty: "Clipboard has no typable text",
    desktop_type_clipboard_truncated: "Clipboard text truncated or control characters skipped",
    desktop_screenshot: "Copy screenshot",
    desktop_screenshot_save: "Save PNG screenshot",
    desktop_screenshot_copied: "Screenshot copied to clipboard",
    desktop_screenshot_saved: "Screenshot saved as PNG",
    desktop_screenshot_failed: "Could not capture screenshot",
    desktop_enc_rdp: "TLS/NLA",
    desktop_enc_vnc_tls: "TLS",
    desktop_enc_vnc_plain: "Unencrypted",
    desktop_drive_badge: "Drive",
    desktop_drive_badge_tip: "Shared local drive (click to open folder)",
    desktop_drive_badge_issue: "Shared local drive unavailable",
    desktop_reconnect: "Reconnect",
    desktop_cancel_connect: "Cancel",
    desktop_save_credentials: "Save password in vault",
    serial_echo: "Echo",
    serial_echo_on: "on",
    serial_echo_off: "off",
    serial_newline: "Newline",
    serial_newline_as_typed: "As typed",
    serial_disconnect: "Disconnect",
    serial_reconnect: "Reconnect",
    serial_send_break: "Send Break",
    serial_break_sent: "Break signal sent",
    serial_break_failed: "Could not send Break: {reason}",
    serial_signal_high: "High",
    serial_signal_low: "Low",
    serial_dtr_tooltip: "Toggle DTR (Data Terminal Ready): {state}",
    serial_rts_tooltip: "Toggle RTS (Request To Send): {state}",
    serial_rts_hw_flow_tooltip: "RTS is managed by RTS/CTS hardware flow control",
    serial_rts_hw_flow_conflict: "RTS cannot be toggled manually while RTS/CTS hardware flow control is enabled",
    serial_signal_unsupported: "{signal} control is not supported by this port or driver",
    serial_signal_failed: "Could not update {signal}: {reason}",
    serial_modem_status_tooltip: "Modem input lines — CTS: {cts}, DSR: {dsr}, DCD: {dcd}, RI: {ri} (click to refresh)",
    serial_modem_status_unavailable: "Modem status lines (CTS/DSR/DCD/RI) are not supported by this port or driver",
    serial_note_dismiss: "Dismiss",
    serial_send_incomplete: "Device accepted {sent} of {requested} bytes; remainder was not re-sent",
    serial_receive_overflow_count: "Device lost {lost} bytes: {text}",
    serial_receive_overflow: "Device lost bytes: {text}",
    serial_close_discarded: "{frames} queued frames ({bytes} bytes) were never sent",
    serial_close_still_held: "Driver did not stop within {ms} ms; the port is still held",
    serial_or: "or",
    serial_switch_port_hint: "Click to switch to {port} and reconnect",
    serial_ports_refresh: "Refresh ports",
    serial_ports_failed: "The port list could not be read",
    serial_ports_empty: "This machine reports no serial ports",
    serial_ports_missing: "The saved device is not attached",
    serial_ports_attached: "Attached",
    serial_ports_hint: "Plug the device in, then refresh the list",
    serial_still_held: "The port is still held by the driver",
    files_open: "Files",
    files_up: "Up",
    files_refresh: "Refresh",
    files_parent_row: "Parent directory",
    files_loading: "Reading the directory…",
    files_empty: "This directory is empty.",
    files_empty_hint: "Create a folder or drag files between the two panes.",
    files_unknown_path: "Waiting for the server",
    files_failed: "The directory could not be read",
    files_terminal_note: "You can continue using the terminal.",
    files_refresh_source: "Refresh reads this source again. The terminal stays connected.",
    files_kind_directory: "Directory",
    files_kind_file: "File",
    files_kind_link: "Link",
    files_kind_other: "Other",
    files_new: "New folder",
    files_rename: "Rename",
    files_permissions: "Permissions",
    files_chmod: "Permissions (chmod)",
    files_chmod_placeholder: "Octal mode (0000–07777), e.g. 0755",
    files_chmod_confirm: "Apply permissions",
    files_delete: "Delete",
    files_new_placeholder: "Folder name",
    files_rename_placeholder: "New name",
    files_create: "Create",
    files_rename_confirm: "Rename",
    files_delete_confirm: "Delete",
    files_cancel: "Cancel",
    files_target_label: "Target",
    files_kind_label: "Type",
    files_delete_recursive: "This directory and everything inside it are deleted on the server. This cannot be undone.",
    files_delete_file: "This file is deleted on the server. This cannot be undone.",
    files_change_pending: "Waiting for the server\u{2026}",
    files_change_done: "The server applied this change",
    files_change_failed: "The server did not apply every part of this change",
    files_change_changed: "changed",
    files_problem_no_directory: "The original folder is no longer open. Check the destination and try again.",
    files_problem_empty: "A name cannot be empty.",
    files_problem_navigation: "The names . and .. are navigation, not names.",
    files_problem_separator: "A name cannot contain a separator; create one directory at a time.",
    files_problem_taken: "An entry with that name already exists here.",
    files_problem_missing: "This item changed or disappeared. Check the folder and try again.",
    files_problem_unchanged: "The name did not change.",
    files_problem_invalid_permissions: "Enter a valid octal mode from 0000 to 07777.",
    files_show_remote: "Remote",
    files_follow_no_report: "The shell has not reported a directory yet. It follows the next change, or browse by hand.",
    files_follow_manual: "Following is off because you browsed by hand. Turn it on to return to the terminal's directory.",
    files_follow_unreadable: "The shell reported a directory this server cannot read; showing the last readable one:",
    files_follow_on: "Follow terminal: on",
    files_follow_off: "Follow terminal: off",
    files_to_remote: "Upload to remote",
    files_to_local: "Download to local",
    files_delete_recursive_local: "This directory and everything inside it are deleted on this computer. This cannot be undone.",
    files_delete_file_local: "This file is deleted on this computer. This cannot be undone.",
    files_change_pending_local: "Waiting for this computer\u{2026}",
    files_change_done_local: "This computer applied this change",
    files_change_failed_local: "This computer did not apply every part of this change",
    files_local_not_found: "This computer has no such path:",
    files_local_denied: "This computer refused access to",
    files_local_not_directory: "This path is not a directory:",
    files_local_lost: "This computer could not be read:",
    files_local_refused: "This computer refused the request:",
    files_local_exists: "That name is already on this computer:",
    files_local_unavailable: "This folder cannot be listed:",
    files_local_root: "This computer",
    files_sort_asc: "Sorted by name, A to Z; press to reverse",
    files_sort_desc: "Sorted by name, Z to A; press to reverse",
    files_sort_size_asc: "Sorted by size, smallest first; press to reverse",
    files_sort_size_desc: "Sorted by size, largest first; press to reverse",
    files_sort_modified_new: "Sorted by modified time, newest first; press to reverse",
    files_sort_modified_old: "Sorted by modified time, oldest first; press to reverse",
    files_filter_placeholder: "Filter by name",
    files_filter_count: "{shown} of {total} names",
    files_item_count: "{total} items",
    files_filter_clear: "Clear filter",
    files_filter_none: "No name in this folder matches the filter.",
    files_marked_count: "{count} selected",
    files_mark_all: "Select all",
    files_clear_marks: "Clear selection",
    files_upload_selected: "Upload {count}",
    files_download_selected: "Download {count}",
    files_delete_selected: "Delete {count}",
    files_delete_marked: "Delete the selection",
    files_copy_selected: "Copy {count} paths",
    files_marked_hint: "Ctrl/⌘ + click toggles a row. Shift + click selects a range. Space marks the current item.",
    files_delete_many_note: "{files} file(s) and {folders} folder(s). A folder is deleted with everything inside it.",
    files_delete_many_target: "Delete {count} entries in",
    files_mode_dock: "Show terminal beside files",
    files_mode_focus: "Focus on files",
    files_uploaded_selected: "Uploading {count} file(s)",
    files_downloaded_selected: "Downloading {count} file(s)",
    files_batch_folders_skipped: "{count} folder(s) were not started: a batch copies files one at a time, and a folder is copied only when the recursive copy is chosen for it.",
    transfers_heading: "Transfers",
    transfers_queued_note: "Queued at the connection; no byte has moved yet.",
    transfers_remaining: "{time} left",
    transfers_empty: "Nothing is being moved for this session.",
    transfers_upload: "Upload",
    transfers_upload_confirm: "Upload",
    transfers_upload_placeholder: "Choose a file or enter its path",
    transfers_download: "Download",
    transfers_download_confirm: "Download",
    transfers_download_placeholder: "Choose a folder or enter its path",
    transfers_cancel: "Cancel",
    transfers_retry: "Retry",
    transfers_residue: "Partial file left behind",
    transfers_overwrite_question: "This target already exists",
    transfers_overwrite_replace: "Replace",
    transfers_overwrite_keep: "Keep",
    transfers_problem_empty_path: "Enter a path.",
    transfers_problem_no_name: "The path must end with a file name.",
    transfers_problem_no_source: "The source names no file.",
    transfers_problem_no_directory: "Open a directory first.",
    transfers_problem_no_connection: "The connection cannot take a transfer right now.",
    transfers_problem_needs_recursion: "The source is a directory: choose the recursive copy first.",
    transfers_protocol: "Protocol",
    transfers_protocol_sftp: "SFTP",
    transfers_protocol_scp: "SCP",
    transfers_protocol_note: "SCP requires scp on the server and cannot resume interrupted transfers.",
    transfers_recursive: "Include the entire folder and its contents",
    transfers_remote_directory: "Remote directory",
    transfers_remote_path: "Remote path",
    transfers_lands_at: "Saves to {path}",
    files_sftp_scp_hint: "With SCP, upload to a remote directory (for example ~) or download a remote file (for example ~/report.txt).",
    transfers_close_question: "Transfers that will be cancelled",
    transfers_close_cancel: "Keep the session open",
    transfers_close_confirm: "Close session",
    transfers_resume: "Resume",
    transfers_restart: "Restart",
    transfers_resume_from: "can resume from {size}",
    transfers_reveal: "Show in folder",
    transfers_remove: "Remove from list",
    transfers_resume_source: "The source changed, so the partial file was not resumed.",
    transfers_resume_unverifiable: "The partial file could not be checked, so it was not resumed.",
    transfers_resume_unsupported: "This target cannot resume, so the transfer did not continue.",
    transfers_resume_damaged: "The partial file is damaged, so it was not resumed.",
    transfers_close_app_question: "Transfers that will stop",
    transfers_close_app_cancel: "Keep working",
    transfers_close_app_confirm: "Stop and close",
    transfers_host: "Host",
    transfer_details: "Transfer details",
    transfer_source: "From",
    transfer_destination: "To",
    transfer_checkpoint: "Confirmed offset",
    palette_placeholder: "Search commands, hosts, sessions or notes…",
    palette_empty: "Nothing matches",
    palette_group_sessions: "Open sessions",
    palette_group_shells: "New local shell",
    palette_group_hosts: "Connect to host",
    palette_group_navigate: "Go to",
    palette_group_actions: "Actions",
    palette_group_snippets: "Shortcut commands",
    palette_close_tab: "Close current session",
    palette_language: "Switch interface language",
    palette_text_size: "Change text size",
    palette_restore_tab_title: "Use the automatic tab title",
    palette_clear_tab_accent: "Clear the tab colour",
    palette_current: "Current",
    palette_key_move: "Select",
    palette_key_run: "Open",
    palette_key_close: "Close",
    tab_menu_duplicate: "Duplicate tab",
    tab_menu_close: "Close tab",
    tab_menu_close_others: "Close other tabs",
    tab_menu_close_right: "Close tabs to the right",
    session_menu_open: "Open",
    session_menu_reopen: "Reopen",
    session_menu_close: "Close",
    session_menu_remove: "Remove",
    session_menu_remove_closed: "Remove all closed",
    session_more: "More actions",
    session_closed_summary: "Closed sessions",
    field_cut: "Cut",
    field_copy: "Copy",
    field_paste: "Paste",
    field_select_all: "Select all",
    field_reveal: "Show",
    field_conceal: "Hide",
    field_browse: "Browse…",
    host_auth_title: "Sign in with",
    host_secret_passphrase: "Key passphrase",
    host_remember_password: "Remember password",
    host_remember_passphrase: "Remember passphrase",
    host_remember_note: "When selected, Shellune saves the password or passphrase in the vault. The host file contains no secret.",
    host_secret_saved_placeholder: "Saved; leave empty to keep it",
    host_secret_failed: "The password was not saved to the vault",
    host_startup_label: "Run after connecting",
    host_startup_placeholder: "For example cd /srv && tmux attach",
    host_startup_note: "Typed into the remote shell once, each time the connection opens.",
    x11_label: "X11 forwarding",
    x11_off_label: "Off",
    x11_restricted_label: "Restricted (-X)",
    x11_trusted_label: "Trusted (-Y)",
    x11_note: "Off by default. Restricted uses the X11 SECURITY extension, as ssh -X does, and needs xauth on this computer to get an untrusted cookie plus a display server that enforces that extension; a display server that does not is reported with its own reason and next step. Trusted removes those limits, as ssh -Y does. A display server must already be running on this computer.",
    x11_connect_label: "X11 forwarding for this connection",
    x11_trusted_title: "Allow trusted X11 forwarding?",
    x11_trusted_body: "Trusted forwarding lets remote programs use this computer's display without the X11 SECURITY extension. A program on the server can then read what you type in other windows of that display, including windows of other applications. The choice applies to this connection only.",
    x11_trusted_confirm: "Use trusted mode",
    x11_trusted_restricted: "Use restricted mode",
    x11_trusted_cancel: "Do not connect",
    x11_bar_off: "X11 off",
    x11_bar_enabling: "X11 starting",
    x11_bar_ready: "X11",
    x11_bar_failed: "X11 failed",
    agent_forward_label: "SSH agent forwarding",
    agent_forward_off_label: "Off",
    agent_forward_on_label: "Enabled",
    agent_forward_note: "Off by default. Lets remote commands on this host authenticate with keys in your local SSH agent; never forwarded to intermediate jump hosts.",
    agent_forward_warning: "Security risk: administrators or processes with access to your forwarded socket on this server can authenticate to other hosts using your local SSH agent while connected. Enable only for trusted hosts.",
    agent_forward_bar_off: "Agent off",
    agent_forward_bar_enabling: "Agent starting",
    agent_forward_bar_ready: "Agent",
    agent_forward_bar_failed: "Agent failed",
    remote_challenge_title: "Interactive authentication",
    remote_challenge_body: "Answer the server's verification prompts to continue signing in. Responses stay in memory and are never saved.",
    remote_challenge_submit: "Submit",
    remote_challenge_cancel: "Cancel",
    remote_challenge_waiting: "Waiting for verification response",
    host_save_connect: "Save and connect",
    remote_saved_secret_failed: "The saved password could not be read",
    theme_system: "System",
    theme_light: "Light",
    theme_dark: "Dark",
    palette_theme: "Change theme",
    motion_full: "Full",
    motion_reduced: "Reduced",
    palette_motion: "Reduce motion",
    quick_connect: "Quick connect",
    quick_connect_hint: "Connect now. The host is saved only if you ask.",
    quick_connect_title: "Quick connect",
    quick_save_host: "Save as host",
    quick_saved: "Saved as a host",
    quick_unsaved_note: "This connection is not a saved host yet",
    attempt_others: "Other connections",
    attempt_cancel: "Cancel",
    palette_group_recent: "Recent connections",
    quick_port_invalid: "Invalid port “{value}”. Enter a whole number from 1 to 65535.",
    quick_port_blank: "Enter a port. SSH uses port 22 by default.",
    quick_fix_port: "Enter a port number from 1 to 65535.",
    quick_invalid_name: "Enter an address to name this connection.",
    quick_invalid_address: "Enter a host name or IP address.",
    quick_invalid_address_space: "Remove the spaces from the host address.",
    quick_invalid_user: "Enter the SSH user name.",
    quick_saved_next: "Open it later from the host list. This session stays connected.",
    quick_save_write_failed: "The host file could not be written, so this connection was not saved.",
    quick_save_write_next: "This session stays connected. Make the host file writable, then save again.",
    quick_save_duplicate: "A host with this identifier is already saved, so nothing was written.",
    quick_save_duplicate_next: "Open that saved host to change it, or leave this connection unsaved.",
    quick_save_unknown: "That host is not in the saved file, so it could not be updated.",
    quick_save_unknown_next: "Save it as a new host, or check the host file. This session stays connected.",
    quick_save_inconsistent: "The saved hosts disagree with each other, so this one was not written.",
    quick_save_inconsistent_next: "Repair the host file, then save again. This session stays connected.",
    host_jump_title: "Jump hosts",
    host_jump_empty: "Direct connection. Add a saved host to reach this one through it.",
    host_jump_add: "Add jump host",
    host_jump_up: "Move up",
    host_jump_down: "Move down",
    host_jump_remove: "Remove",
    host_proxy_label: "Proxy command",
    host_proxy_placeholder: "For example nc -X connect -x proxy:1080 %h %p",
    host_proxy_note: "Stored as text. It runs only after you confirm the expanded command.",
    host_proxy_conflict: "This host has both a jump chain and a ProxyCommand. Keep one before connecting.",
    remote_asking_hop: "Sign in to",
    remote_proxy_title: "Confirm ProxyCommand",
    remote_proxy_confirm: "Run command",
    remote_proxy_refuse: "Do not run",
    import_proxy_label: "Proxy command",
    import_jump_label: "Jump",
    import_forward_label: "Forward",
    import_forwards_failed: "Hosts were saved, but the forwarding rules were not written.",
    pane_split_right: "Split right",
    pane_split_down: "Split down",
    pane_zoom: "Zoom pane",
    pane_unzoom: "Show all panes",
    pane_active: "Active",
    pane_label: "Pane",
    pane_pending: "Not connected",
    pane_pending_body: "This pane is waiting. Nothing was started, and earlier output is not shown.",
    pane_connect: "Connect",
    pane_connect_all: "Start all panes",
    pane_remove: "Remove pane",
    pane_close: "Close pane",
    pane_resize_less: "Shrink pane",
    pane_resize_more: "Grow pane",
    tab_menu_move_left: "Move tab left",
    tab_menu_move_right: "Move tab right",
    tab_menu_move_to_new_window: "Move to new window",
    tab_menu_move_to_window: "Move to window #{number}",
    new_window: "New window",
    new_window_hint: "Open another Shellune window sharing hosts, settings and Vault",
    tab_drag_tear_off_hint: "Release to open in new window",
    tab_move_blocked_connecting: "Wait for the connection to finish before moving this tab to another window",
    tab_menu_rename: "Rename tab\u{2026}",
    tab_rename_title: "Rename tab",
    tab_rename_placeholder: "Tab name",
    tab_rename_hint: "Only the tab changes. Your saved connection keeps its name.",
    tab_rename_save: "Save",
    tab_rename_empty: "The tab will use its automatic title.",
    tab_rename_auto: "Use automatic title",
    tab_rename_limit: "Use at most {max} characters.",
    tab_rename_trim: "Keep first {max}",
    tab_accent_label: "Tab colour",
    tab_accent_none: "No colour",
    tab_accent_iris: "Iris",
    tab_accent_violet: "Violet",
    tab_accent_teal: "Teal",
    tab_accent_lime: "Lime",
    tab_accent_orchid: "Orchid",
    tab_accent_clay: "Clay",
    tab_list_title: "All tabs",
    tabs_scroll_start: "Scroll tabs left",
    tabs_scroll_end: "Scroll tabs right",
    tab_list_hint: "Every open tab, in strip order. Choosing one shows it.",
    tab_list_search_placeholder: "Search tabs and panes by name, address or status",
    tab_list_empty_search: "No tabs match that filter.",
    session_reopen_missing_host: "Cannot reopen: the saved host was deleted.",
    tab_mark_bell: "Bell",
    tab_mark_finished: "Ended",
    tab_mark_bell_hint: "A background shell rang the bell. Open this tab to clear the mark; the bell byte still reached its program.",
    tab_mark_finished_hint: "The shell reported that a background command ended. Open this tab to clear the mark.",
    pane_missing_host: "This host is not saved",
    pane_missing_next: "Fix the host or remove the pane. Nothing was connected.",
    workspace_dangling_tab: "The saved active tab is not in this workspace. Choose a tab. The others were kept.",
    workspace_dangling_pane: "The saved active pane is not on its tab. Choose a pane. The layout was kept.",
    pane_mode_classic: "Classic terminal",
    pane_mode_integrated: "Command blocks, not restored",
    terminal_mode_blocks: "Command blocks",
    terminal_block_running: "Running",
    terminal_block_unknown: "Unknown",
    terminal_block_exit: "Exit",
    terminal_block_details: "Details",
    terminal_block_copy_command: "Copy command",
    terminal_block_copy_output: "Copy output",
    terminal_block_copy_output_retained: "Copy retained output",
    terminal_block_copy_both: "Copy command and output",
    terminal_block_copy_both_retained: "Copy command and retained output",
    terminal_block_omitted: "Showing the retained end of the output. Earlier lines were discarded.",
    terminal_block_rerun: "Run again",
    terminal_rerun_running: "The command is still running",
    terminal_rerun_empty: "The block recorded no command",
    terminal_rerun_gone: "The block is no longer kept",
    terminal_rerun_not_live: "The session cannot take input",
    terminal_duration_unknown: "unknown",
    terminal_blocks_empty: "No command blocks match {cause}.",
    terminal_blocks_cause_query: "the query \u{201C}{query}\u{201D}",
    terminal_blocks_cause_filter: "the \u{201C}{filter}\u{201D} filter",
    terminal_blocks_cause_both: "the query \u{201C}{query}\u{201D} and the \u{201C}{filter}\u{201D} filter",
    terminal_blocks_clear: "Clear conditions",
    terminal_search: "Find in terminal",
    terminal_search_empty: "No matches in this pane",
    terminal_search_invalid: "Invalid regular expression",
    terminal_search_updating: "Updating",
    terminal_search_evicted: "The match you were on left the scrollback",
    terminal_search_unavailable: "Search is unavailable while a full-screen program is running",
    terminal_search_next: "Next match",
    terminal_search_previous: "Previous match",
    terminal_search_case: "Match case",
    terminal_search_regex: "Regular expression",
    terminal_search_close: "Close search",
    terminal_search_keys: "Enter next · Shift+Enter previous · Esc close",
    terminal_search_keyboard_terminal: "Keys go to the terminal",
    terminal_paste_title: "Confirm paste",
    terminal_paste_target: "Target session",
    terminal_paste_confirm: "Paste",
    terminal_paste_cancel: "Cancel",
    terminal_paste_lines: "lines",
    terminal_paste_runs: "Runs once you confirm",
    terminal_paste_run_confirm: "Run command",
    terminal_no_blocks: "Run a command in a shell with shell integration enabled to see its output here.",
    terminal_blocks_failed: "Shell integration failed. The classic grid was kept.",
    terminal_filter_all: "All commands",
    terminal_filter_running: "Running",
    terminal_filter_unknown: "Unknown exit",
    terminal_filter_failed: "Non-zero exit",
    terminal_filter_zero: "Exit 0",
    nav_forwards: "Forwards",
    nav_forwards_summary: "Local, remote and dynamic tunnels",
    empty_forwards_title: "No forwarding rules",
    empty_forwards_body: "Saved rules stay here until you start one. Opening this page does not listen.",
    forward_saved: "Saved",
    forward_starting: "Starting",
    forward_listening: "Listening",
    forward_stopped: "Stopped",
    forward_failed: "Not listening",
    forward_start: "Start",
    forward_stop: "Stop",
    forward_save: "Save rule",
    forward_delete: "Delete",
    forward_edit: "Edit",
    forward_exposure_title: "This listen address is not loopback",
    forward_exposure_all: "Binding every interface lets other machines that can reach this computer connect. The rule is not started until you confirm.",
    forward_exposure_named: "This address is not loopback. Machines that can reach it can connect. The rule is not started until you confirm.",
    forward_exposure_confirm: "Listen on this address",
    forward_exposure_cancel: "Keep it saved",
    forward_close_rules: "Port forwards that will stop",
    forward_close_app: "Port forwards that will stop",
    forward_open: "Forwards",
    forward_carrier_lost: "The connection closed, so this forward is no longer listening.",
    forward_connect_only: "Connect without a terminal",
};

/// Chinese copy.
pub static CHINESE: Strings = Strings {
    nav_local: "活动工作区",
    nav_local_summary: "已打开的本地与远程会话工作区",
    nav_hosts: "主机",
    nav_hosts_summary: "已保存的服务器与 SSH 设置",
    nav_sessions: "会话",
    nav_sessions_summary: "所有已打开的终端",
    nav_transfers: "传输",
    nav_transfers_summary: "上传与下载",
    empty_local_title: "还没有打开本地终端",
    empty_local_body: "本地终端在当前机器的当前目录运行，不需要网络。",
    empty_hosts_title: "还没有保存的主机",
    empty_hosts_body: "保存主机后会记住地址、端口和用户名，下次连接不必重新输入。",
    empty_sessions_title: "还没有会话",
    empty_sessions_body: "本地与远程终端会各自显示名称、类型和当前状态。",
    empty_transfers_title: "还没有传输任务",
    empty_transfers_body: "上传与下载会在这里显示源、目标和进度。",
    loading_title: "正在等待真实数据",
    loading_body: "在系统返回实际结果之前，这里不会显示任何内容。",
    failed_title: "这一步没能完成",
    recovery_label: "建议的下一步",
    recovery_retry: "重试",
    recovery_create_host: "新建主机",
    recovery_import_config: "导入 SSH 配置",
    recovery_choose_shell: "选择 Shell",
    next_step: "下一步",
    primary_hosts: "新建主机",
    unavailable_notice: "当前版本没有实现这个操作，因此没有启动任何任务。",
    count_hosts: "台主机",
    count_host_one: "台主机",
    local_shell_fallback: "系统 Shell",
    shell_custom_button: "自定义路径",
    shell_custom_placeholder: "输入程序名或完整路径后按回车",
    shell_none_found: "本机没有找到可用的 Shell。请输入程序路径来启动一个。",
    terminal_live: "运行中",
    terminal_failed: "启动失败",
    terminal_exited: "已退出",
    terminal_terminated: "被终止",
    terminal_disconnected: "连接已断开",
    session_details_show: "展开诊断",
    session_details_hide: "收起诊断",
    terminal_environment_unavailable: "未能读取登录环境：这个 Shell 使用应用继承的环境启动",
    terminal_environment_unreadable: "登录 Shell 没有返回可读的环境：这个 Shell 使用应用继承的环境启动",
    terminal_environment_locale_replaced: "当前 locale 不是 UTF-8：这个 Shell 改用 UTF-8 启动",
    terminal_environment_locale_added: "未继承任何 locale：这个 Shell 使用 UTF-8 启动",
    terminal_copy: "复制",
    terminal_smaller: "缩小字号",
    terminal_larger: "放大字号",
    shell_custom_hint: "本机上的任意程序",
    keys_search_placeholder: "搜索动作或快捷键",
    hosts_view_all: "全部主机",
    hosts_view_recent: "最近连接",
    hosts_recent_empty: "还没有连接记录。主机真正连接成功之后才会出现在这里。",
    hosts_no_match: "没有符合这个搜索条件的主机。",
    host_field_name: "名称",
    host_field_address: "地址",
    host_field_port: "端口",
    host_field_user: "用户名",
    host_field_group: "分组",
    host_field_identity: "密钥文件",
    host_identity_note: "主机记录只保存这台设备上的私钥路径。",
    host_editor_new: "新建主机",
    host_editor_edit: "编辑主机",
    host_save: "保存主机",
    host_cancel: "取消",
    host_edit: "编辑",
    host_delete: "删除",
    host_delete_question: "要删除这台已保存的主机吗？",
    host_delete_confirm: "删除主机",
    host_delete_note: "只移除本机保存的连接，已打开的会话和远端文件不受影响。",
    hosts_saved: "主机已保存，没有打开任何连接。",
    hosts_deleted: "主机已删除。",
    hosts_retry: "重新读取文件",
    host_last_connected: "最近连接",
    host_connection_count: "次连接",

    import_open: "导入 SSH 配置",
    import_title: "导入 SSH 配置",
    import_path_label: "配置文件",
    import_path_placeholder: "SSH 配置文件的路径",
    import_preview: "预览",
    import_source_label: "读取自",
    import_read_only: "只读取这个文件，不会写回原配置。",
    import_limits_title: "导入前的限制",
    import_limits_none: "这个文件里的每台主机都已完整读取。",
    import_outcome_ready: "可直接导入",
    import_outcome_review: "需要复核",
    import_outcome_blocked: "已阻止",
    import_outcome_saved: "已保存",
    import_not_offered: "不导入",
    import_ignored_label: "未应用的指令",
    import_include_label: "没有读取被包含的文件",
    import_match_label: "没有评估 Match 条件块",
    import_unmatched_proxy_label: "没有匹配到任何主机的代理或转发规则",
    import_nothing: "这个文件里还没有可以直接导入的主机。",
    import_all_saved: "这个文件里的主机都已保存。",
    import_apply: "导入主机",
    import_applied: "已导入",
    import_review_count: "需复核",
    import_skipped: "已跳过",
    import_error_title: "没有导入任何内容",
    import_path_required: "请先填写要读取的配置文件路径。",
    auth_password: "密码",
    auth_key: "私钥文件",
    auth_key_passphrase: "带口令的私钥",
    auth_agent: "系统 Agent",
    auth_password_hint: "仅用于本次连接，Shellune 不会保存。",
    auth_key_hint: "服务器已授权、且本账号可读取的私钥。",
    auth_key_passphrase_hint: "口令仅用于本次解密该私钥。",
    auth_agent_hint: "使用系统 Agent 中已有的密钥完成签名。",
    auth_missing_password: "请输入该主机的密码。",
    auth_missing_key: "请选择要使用的私钥文件。",
    auth_missing_passphrase: "请输入该私钥的口令。",
    remote_connect: "连接",
    remote_idle: "尚未连接",
    remote_connecting: "正在连接",
    remote_verifying: "等待你确认服务器身份",
    remote_live: "SSH 会话已连接",
    remote_failed: "连接未建立",
    remote_waiting: "等待你操作",
    remote_wait_identity: "服务器身份",
    remote_cancel_attempt: "取消连接",
    trust_title: "核对服务器身份",
    trust_body: "请向服务器管理员核对下方指纹。接受后将保存密钥，用于验证后续连接。",
    trust_algorithm: "算法",
    trust_fingerprint: "SHA-256 指纹",
    trust_accept: "信任并连接",
    trust_reject: "拒绝",
    trust_rejected_note: "已拒绝该身份，未打开终端，也未写入信任记录。",
    trust_undelivered_note: "连接尝试已结束，该身份既未被接受也未被记录。请重新连接以再次查看。",
    remote_failure_title: "连接没有建立",
    remote_close: "关闭连接面板",
    session_kind_local: "本地",
    session_kind_remote: "SSH 远程",
    session_kind_desktop: "远程桌面",
    session_kind_serial: "串口",
    connection_editor_new: "新建连接",
    connection_editor_edit: "编辑连接",
    connection_field_protocol: "协议",
    connection_field_domain: "域",
    connection_field_certificate: "证书",
    connection_field_security: "安全",
    connection_field_device: "设备",
    connection_field_baud: "波特率",
    connection_field_data_bits: "数据位",
    connection_field_parity: "校验",
    connection_field_stop_bits: "停止位",
    connection_field_flow: "流控",
    connection_field_local_echo: "本地回显",
    connection_field_clipboard: "共享剪贴板",
    connection_field_drive_folder: "映射本机文件夹",
    connection_drive_folder_placeholder: "留空则不映射",
    connection_drive_folder_note: "远端把这个文件夹看作名为 Shellune 的磁盘，无法访问它以外的文件。",
    connection_not_started_note: "保存连接不会打开任何东西：只有你启动会话时才会拨号或打开设备。",
    connection_copy_suffix: "（副本）",
    connection_delete: "删除连接",
    connection_delete_question: "删除这条已保存的连接？",
    connection_duplicate: "复制一份",
    connection_saved: "连接已保存",
    connection_deleted: "连接已删除",
    session_close: "关闭会话",
    session_reconnect: "重新连接",
    session_reconnect_no_shell: "该会话没有记录可启动的程序，无法重新启动。",
    session_reconnect_missing_host: "该会话使用的主机记录已被删除，无法再次连接。",
    session_reconnect_not_wired: "这类会话暂时还不能启动，所以没有启动任何东西。",
    session_no_terminal: "该会话当前没有终端",
    desktop_live: "远程桌面",
    desktop_ended: "远程桌面会话已结束",
    desktop_credentials_title: "登录远程桌面",
    desktop_certificate_remember: "记住这台主机的证书",
    desktop_certificate_changed: "服务器证书已变更。请核实新指纹后再决定是否信任。",
    desktop_certificate_title: "核对服务器证书",
    desktop_certificate_subject: "颁发给",
    desktop_certificate_issuer: "颁发者",
    desktop_certificate_trust: "信任并连接",
    desktop_certificate_reject: "拒绝",
    desktop_stage_connecting: "正在建立连接",
    desktop_stage_certificate: "等待证书确认",
    desktop_stage_signing_in: "正在认证",
    desktop_stage_establishing: "正在等待首屏画面",
    desktop_wait_time: "已等待",
    desktop_hide_controls: "收起桌面工具栏",
    desktop_show_controls: "展开桌面工具栏",
    desktop_fullscreen_enter: "全屏",
    desktop_fullscreen_exit: "退出全屏",
    desktop_zoom_fit: "适应窗口",
    desktop_zoom_in: "放大",
    desktop_zoom_out: "缩小",
    desktop_notice_clipboard_refused: "该服务器不允许剪贴板，复制粘贴不会在本机与远端之间同步。",
    desktop_notice_clipboard_latin1: "该服务器的剪贴板只支持西文字符，含其他字符的文本没有发送。",
    desktop_notice_text_too_large: "剪贴板文本超过 1 MiB，已截断。",
    desktop_notice_image_too_large: "剪贴板图片超过 32 MiB，没有传输。",
    desktop_notice_drive_unavailable: "本机文件夹没有映射（{reason}），会话照常进行。",
    desktop_notice_drive_refused: "服务器没有接受映射的文件夹，会话照常进行。",
    desktop_drive_missing: "文件夹不存在",
    desktop_drive_not_a_folder: "该路径是文件",
    desktop_drive_not_absolute: "不是完整路径",
    desktop_drive_too_long: "路径过长",
    desktop_drive_no_access: "没有读取权限",
    desktop_drive_not_added: "无法建立磁盘",
    desktop_drive_other: "原因未知",
    desktop_notice_dismiss: "知道了",
    desktop_special_keys: "特殊键",
    desktop_special_keys_hint: "发送特殊组合键",
    desktop_key_ctrl_alt_del: "Ctrl+Alt+Del",
    desktop_key_alt_tab: "Alt+Tab（切换窗口）",
    desktop_key_alt_f4: "Alt+F4（关闭窗口）",
    desktop_key_ctrl_shift_esc: "Ctrl+Shift+Esc（任务管理器）",
    desktop_key_lock_screen: "锁屏 (Win+L)",
    desktop_key_win: "Win / Super",
    desktop_key_print_screen: "PrintScreen",
    desktop_type_clipboard: "键入剪贴板",
    desktop_type_clipboard_hint: "将剪贴板文本作为按键逐字输入",
    desktop_typing_clipboard: "正在键入剪贴板…",
    desktop_typing_cancel: "取消",
    desktop_type_clipboard_cancelled: "已停止键入剪贴板",
    desktop_type_clipboard_empty: "剪贴板中没有可输入的文本",
    desktop_type_clipboard_truncated: "剪贴板文本已截断或跳过不支持的控制字符",
    desktop_screenshot: "复制截图",
    desktop_screenshot_save: "保存 PNG 截图",
    desktop_screenshot_copied: "截图已复制到剪贴板",
    desktop_screenshot_saved: "截图已保存为 PNG",
    desktop_screenshot_failed: "无法截取屏幕",
    desktop_enc_rdp: "已加密 TLS/NLA",
    desktop_enc_vnc_tls: "已加密 TLS",
    desktop_enc_vnc_plain: "未加密",
    desktop_drive_badge: "共享盘",
    desktop_drive_badge_tip: "已共享本地目录（点击打开文件夹）",
    desktop_drive_badge_issue: "共享本地目录不可用",
    desktop_reconnect: "重新连接",
    desktop_cancel_connect: "取消",
    desktop_save_credentials: "保存密码到密码库",
    serial_echo: "本地回显",
    serial_echo_on: "开",
    serial_echo_off: "关",
    serial_newline: "换行",
    serial_newline_as_typed: "原样",
    serial_disconnect: "断开端口",
    serial_reconnect: "重连端口",
    serial_send_break: "发送 Break",
    serial_break_sent: "已发送 Break 信号",
    serial_break_failed: "无法发送 Break：{reason}",
    serial_signal_high: "高",
    serial_signal_low: "低",
    serial_dtr_tooltip: "切换 DTR（数据终端就绪）：{state}",
    serial_rts_tooltip: "切换 RTS（请求发送）：{state}",
    serial_rts_hw_flow_tooltip: "RTS 由 RTS/CTS 硬件流控自动管理",
    serial_rts_hw_flow_conflict: "启用 RTS/CTS 硬件流控时无法手动切换 RTS",
    serial_signal_unsupported: "当前端口或驱动不支持控制 {signal} 信号",
    serial_signal_failed: "无法切换 {signal}：{reason}",
    serial_modem_status_tooltip: "调制解调器状态线 — CTS: {cts}、DSR: {dsr}、DCD: {dcd}、RI: {ri}（点击刷新）",
    serial_modem_status_unavailable: "当前端口或驱动不支持读取调制解调器状态线（CTS/DSR/DCD/RI）",
    serial_note_dismiss: "关闭",
    serial_send_incomplete: "设备仅接收 {sent}/{requested} 字节，剩余数据未重发",
    serial_receive_overflow_count: "设备丢失 {lost} 字节：{text}",
    serial_receive_overflow: "设备丢失字节：{text}",
    serial_close_discarded: "{frames} 个待发帧（{bytes} 字节）未发送",
    serial_close_still_held: "驱动在 {ms} ms 内未停止，端口仍被占用",
    serial_or: "或",
    serial_switch_port_hint: "点击切换到 {port} 并重连",
    serial_ports_refresh: "刷新串口",
    serial_ports_failed: "无法读取串口列表",
    serial_ports_empty: "本机没有可用的串口",
    serial_ports_missing: "已保存的设备当前未接入",
    serial_ports_attached: "已接入",
    serial_ports_hint: "接入设备后刷新列表",
    serial_still_held: "端口仍被驱动占用",
    files_open: "文件",
    files_up: "上级",
    files_refresh: "刷新",
    files_parent_row: "上级目录",
    files_loading: "正在读取目录…",
    files_empty: "这个目录是空的。",
    files_empty_hint: "可以在这里新建文件夹，也可以在双栏之间拖动文件进行传输。",
    files_unknown_path: "等待服务器返回",
    files_failed: "无法读取这个目录",
    files_terminal_note: "仍可继续使用终端。",
    files_refresh_source: "刷新会重新读取这个来源，终端保持连接。",
    files_kind_directory: "目录",
    files_kind_file: "文件",
    files_kind_link: "链接",
    files_kind_other: "其他",
    files_new: "新建文件夹",
    files_rename: "重命名",
    files_permissions: "权限",
    files_chmod: "修改权限 (chmod)",
    files_chmod_placeholder: "八进制权限（0000–07777），例如 0755",
    files_chmod_confirm: "应用权限",
    files_delete: "删除",
    files_new_placeholder: "文件夹名称",
    files_rename_placeholder: "新名称",
    files_create: "创建",
    files_rename_confirm: "重命名",
    files_delete_confirm: "删除",
    files_cancel: "取消",
    files_target_label: "目标",
    files_kind_label: "类型",
    files_delete_recursive: "这个目录及其中的全部内容都会在服务器上删除，且无法撤销。",
    files_delete_file: "这个文件会在服务器上删除，且无法撤销。",
    files_change_pending: "等待服务器\u{2026}",
    files_change_done: "服务器已应用这次修改",
    files_change_failed: "服务器没有完成这次修改的全部内容",
    files_change_changed: "已修改",
    files_problem_no_directory: "原目录已关闭或变更，请核对目标后重试。",
    files_problem_empty: "名称不能为空。",
    files_problem_navigation: "“.” 和 “..” 是导航，不是名称。",
    files_problem_separator: "名称不能包含分隔符；请逐级创建目录。",
    files_problem_taken: "这里已经有同名条目。",
    files_problem_missing: "这个项目已变更或不存在，请核对目录后重试。",
    files_problem_unchanged: "名称没有变化。",
    files_problem_invalid_permissions: "请输入 0000 到 07777 之间的有效八进制权限。",
    files_show_remote: "远程",
    files_follow_no_report: "终端还没有报告目录。切换一次目录后会自动跟随，也可以手动浏览。",
    files_follow_manual: "已按你的浏览手动选择目录，跟随已关闭。重新打开可回到终端目录。",
    files_follow_unreadable: "终端报告的目录无法读取，仍在显示上一个可读目录：",
    files_follow_on: "跟随终端目录：开",
    files_follow_off: "跟随终端目录：关",
    files_to_remote: "上传到远程",
    files_to_local: "下载到本地",
    files_delete_recursive_local: "这个目录及其中的全部内容都会从这台电脑删除，且无法撤销。",
    files_delete_file_local: "这个文件会从这台电脑删除，且无法撤销。",
    files_change_pending_local: "正在等待这台电脑\u{2026}",
    files_change_done_local: "这台电脑已应用这次修改",
    files_change_failed_local: "这台电脑没有完成这次修改的全部内容",
    files_local_not_found: "这台电脑上没有这个路径：",
    files_local_denied: "这台电脑拒绝访问",
    files_local_not_directory: "这个路径不是目录：",
    files_local_lost: "无法读取这台电脑：",
    files_local_refused: "这台电脑拒绝了请求：",
    files_local_exists: "这台电脑上已经有这个名称：",
    files_local_unavailable: "无法列出这个文件夹：",
    files_local_root: "这台电脑",
    files_sort_asc: "按名称排序，A→Z；再次点击反向",
    files_sort_desc: "按名称排序，Z→A；再次点击反向",
    files_sort_size_asc: "按大小排序，从小到大；再次点击反向",
    files_sort_size_desc: "按大小排序，从大到小；再次点击反向",
    files_sort_modified_new: "按修改时间排序，最新的在前；再次点击反向",
    files_sort_modified_old: "按修改时间排序，最早的在前；再次点击反向",
    files_filter_placeholder: "按名称筛选",
    files_filter_count: "{shown}/{total} 项",
    files_item_count: "{total} 项",
    files_filter_clear: "清除筛选",
    files_filter_none: "该目录没有名称符合筛选条件。",
    files_marked_count: "已选 {count} 项",
    files_mark_all: "全选",
    files_clear_marks: "清除选择",
    files_upload_selected: "上传 {count} 项",
    files_download_selected: "下载 {count} 项",
    files_delete_selected: "删除 {count} 项",
    files_delete_marked: "删除所选项目",
    files_copy_selected: "复制 {count} 条路径",
    files_marked_hint: "Ctrl 或 ⌘ 加单击可多选，Shift 加单击选择连续范围，空格切换当前项。",
    files_delete_many_note: "{files} 个文件，{folders} 个文件夹。文件夹会连同其中内容一起删除。",
    files_delete_many_target: "删除以下 {count} 项，位置",
    files_mode_dock: "同屏显示终端与文件",
    files_mode_focus: "专注文件",
    files_uploaded_selected: "正在上传 {count} 个文件",
    files_downloaded_selected: "正在下载 {count} 个文件",
    files_batch_folders_skipped: "{count} 个文件夹未启动：批量传输一次复制一个文件，文件夹只有在为它勾选递归复制时才会复制。",
    transfers_heading: "传输",
    transfers_queued_note: "已交给连接排队，还没有开始传字节。",
    transfers_remaining: "剩余 {time}",
    transfers_empty: "这个会话当前没有传输。",
    transfers_upload: "上传",
    transfers_upload_confirm: "上传",
    transfers_upload_placeholder: "选择文件或输入路径",
    transfers_download: "下载",
    transfers_download_confirm: "下载",
    transfers_download_placeholder: "选择目录或输入路径",
    transfers_cancel: "取消",
    transfers_retry: "重试",
    transfers_residue: "残留的部分文件",
    transfers_overwrite_question: "目标已经存在",
    transfers_overwrite_replace: "覆盖",
    transfers_overwrite_keep: "保留原件",
    transfers_problem_empty_path: "请输入路径。",
    transfers_problem_no_name: "路径必须以文件名结尾。",
    transfers_problem_no_source: "源路径没有文件名。",
    transfers_problem_no_directory: "请先打开一个目录。",
    transfers_problem_no_connection: "连接当前无法接受传输。",
    transfers_problem_needs_recursion: "源是一个目录：请先选择递归复制。",
    transfers_protocol: "协议",
    transfers_protocol_sftp: "SFTP",
    transfers_protocol_scp: "SCP",
    transfers_protocol_note: "服务器需提供 scp 命令，传输中断后无法续传。",
    transfers_recursive: "传输整个目录及其内容",
    transfers_remote_directory: "远端目录",
    transfers_remote_path: "远端路径",
    transfers_lands_at: "将保存到 {path}",
    files_sftp_scp_hint: "可尝试用 SCP 上传到远端目录（例如 ~），或下载远端文件（例如 ~/报告.txt）。",
    transfers_close_question: "将取消以下传输",
    transfers_close_cancel: "保持会话打开",
    transfers_close_confirm: "关闭会话",
    transfers_resume: "续传",
    transfers_restart: "从头传输",
    transfers_resume_from: "可从 {size} 处续传",
    transfers_reveal: "在文件夹中显示",
    transfers_remove: "从列表移除",
    transfers_resume_source: "源已变化，没有从部分文件续传。",
    transfers_resume_unverifiable: "无法校验部分文件，因此没有续传。",
    transfers_resume_unsupported: "目标不支持续传，因此没有继续。",
    transfers_resume_damaged: "部分文件已损坏，因此没有续传。",
    transfers_close_app_question: "将停止以下传输",
    transfers_close_app_cancel: "继续工作",
    transfers_close_app_confirm: "停止并关闭",
    transfers_host: "主机",
    transfer_details: "传输详情",
    transfer_source: "来源",
    transfer_destination: "目标",
    transfer_checkpoint: "已确认的断点位置",
    palette_placeholder: "搜索命令、主机、会话或笔记…",
    palette_empty: "没有匹配的结果",
    palette_group_sessions: "已打开的会话",
    palette_group_shells: "新建本地终端",
    palette_group_hosts: "连接到主机",
    palette_group_navigate: "前往",
    palette_group_actions: "操作",
    palette_group_snippets: "快捷命令",
    palette_close_tab: "关闭当前会话",
    palette_language: "切换界面语言",
    palette_text_size: "调整文字大小",
    palette_restore_tab_title: "恢复标签自动标题",
    palette_clear_tab_accent: "不设标签辨识色",
    palette_current: "当前",
    palette_key_move: "选择",
    palette_key_run: "打开",
    palette_key_close: "关闭",
    tab_menu_duplicate: "复制标签",
    tab_menu_close: "关闭标签",
    tab_menu_close_others: "关闭其他标签",
    tab_menu_close_right: "关闭右侧标签",
    session_menu_open: "打开",
    session_menu_reopen: "重新打开",
    session_menu_close: "关闭",
    session_menu_remove: "删除",
    session_menu_remove_closed: "清除所有已关闭",
    session_more: "更多操作",
    session_closed_summary: "已关闭的会话",
    field_cut: "剪切",
    field_copy: "复制",
    field_paste: "粘贴",
    field_select_all: "全选",
    field_reveal: "显示",
    field_conceal: "隐藏",
    field_browse: "浏览…",
    host_auth_title: "登录方式",
    host_secret_passphrase: "私钥口令",
    host_remember_password: "记住密码",
    host_remember_passphrase: "记住口令",
    host_remember_note: "勾选后，密码或口令会保存到密码库，不会写入主机文件。",
    host_secret_saved_placeholder: "已保存；留空则保持不变",
    host_secret_failed: "密码没有保存到密码库",
    host_startup_label: "连接后运行",
    host_startup_placeholder: "例如 cd /srv && tmux attach",
    host_startup_note: "每次连接成功后，在远程 Shell 中自动执行一次。",
    x11_label: "X11 转发",
    x11_off_label: "关闭",
    x11_restricted_label: "受限（-X）",
    x11_trusted_label: "信任（-Y）",
    x11_note: "默认关闭。受限模式与 ssh -X 一样交给 X11 SECURITY 扩展限制远程程序，需要本机有 xauth 才能取得不受信任的 cookie，并且需要显示服务真的执行这个扩展（不执行的显示服务会给出独立的原因与下一步）；信任模式与 ssh -Y 一样去掉这些限制。这台电脑上必须已经运行显示服务。",
    x11_connect_label: "本次连接的 X11 转发",
    x11_trusted_title: "允许信任模式的 X11 转发？",
    x11_trusted_body: "信任模式会让远程程序不受 X11 SECURITY 扩展限制地使用这台电脑的显示服务。服务器上的程序因此可能读取你在该显示其它窗口中输入的内容，包括其它应用的窗口。该选择只对本次连接生效。",
    x11_trusted_confirm: "使用信任模式",
    x11_trusted_restricted: "改用受限模式",
    x11_trusted_cancel: "不连接",
    x11_bar_off: "X11 关",
    x11_bar_enabling: "X11 启用中",
    x11_bar_ready: "X11",
    x11_bar_failed: "X11 失败",
    agent_forward_label: "SSH Agent 转发",
    agent_forward_off_label: "关闭",
    agent_forward_on_label: "启用",
    agent_forward_note: "默认关闭。允许此目标主机上的远程命令使用本机 SSH Agent 中的密钥完成认证；不会向中间跳板机转发。",
    agent_forward_warning: "安全风险：连接期间，此服务器上的管理员或有权访问转发套接字的进程可借用你的本机 SSH Agent 登录其他主机。请仅对受信任的主机启用。",
    agent_forward_bar_off: "Agent 关",
    agent_forward_bar_enabling: "Agent 启用中",
    agent_forward_bar_ready: "Agent 转发",
    agent_forward_bar_failed: "Agent 失败",
    remote_challenge_title: "交互式认证",
    remote_challenge_body: "请回答服务器的验证提示以继续登录。输入内容仅保留在内存中，不会写入磁盘或日志。",
    remote_challenge_submit: "提交",
    remote_challenge_cancel: "取消",
    remote_challenge_waiting: "等待输入验证响应",
    host_save_connect: "保存并连接",
    remote_saved_secret_failed: "无法读取已保存的密码",
    theme_system: "跟随系统",
    theme_light: "浅色",
    theme_dark: "深色",
    palette_theme: "切换主题",
    motion_full: "完整",
    motion_reduced: "减少",
    palette_motion: "减少动态效果",
    quick_connect: "快速连接",
    quick_connect_hint: "先连接，只有你要求时才保存为主机。",
    quick_connect_title: "快速连接",
    quick_save_host: "保存为主机",
    quick_saved: "已保存为主机",
    quick_unsaved_note: "这次连接还没有保存为主机",
    attempt_others: "其他连接",
    attempt_cancel: "取消",
    palette_group_recent: "最近连接",
    quick_port_invalid: "端口“{value}”无效，请输入 1 至 65535 的整数。",
    quick_port_blank: "请填写端口，SSH 默认使用 22。",
    quick_fix_port: "请输入 1 至 65535 之间的端口号。",
    quick_invalid_name: "请填写地址，用于命名本次连接。",
    quick_invalid_address: "请填写主机名或 IP 地址。",
    quick_invalid_address_space: "请去掉主机地址中的空格。",
    quick_invalid_user: "请填写 SSH 用户名。",
    quick_saved_next: "之后可以从主机列表再次打开。当前会话保持连接。",
    quick_save_write_failed: "主机文件没有写入，所以这次连接没有保存成主机。",
    quick_save_write_next: "当前会话保持连接。让主机文件可以写入后，再保存一次。",
    quick_save_duplicate: "已经有一台主机使用了这个标识，所以没有再写入。",
    quick_save_duplicate_next: "打开已保存的那台主机再修改，或者让这次连接保持未保存。",
    quick_save_unknown: "主机文件里没有这一台，所以无法更新它。",
    quick_save_unknown_next: "可以把它另存为一台新主机，或先检查主机文件。当前会话保持连接。",
    quick_save_inconsistent: "已保存的主机记录互相不一致，所以这一台没有写入。",
    quick_save_inconsistent_next: "先修好主机文件，再保存一次。当前会话保持连接。",
    host_jump_title: "跳板主机",
    host_jump_empty: "直接连接。添加已保存的主机，即可经它到达这一台。",
    host_jump_add: "添加跳板",
    host_jump_up: "上移",
    host_jump_down: "下移",
    host_jump_remove: "移除",
    host_proxy_label: "代理命令",
    host_proxy_placeholder: "例如 nc -X connect -x proxy:1080 %h %p",
    host_proxy_note: "只保存命令文本。展开后的命令需要你确认才会执行。",
    host_proxy_conflict: "这台主机同时有跳板链和 ProxyCommand。连接前只保留一种。",
    remote_asking_hop: "登录到",
    remote_proxy_title: "确认代理命令",
    remote_proxy_confirm: "运行命令",
    remote_proxy_refuse: "不运行",
    import_proxy_label: "代理命令",
    import_jump_label: "跳板",
    import_forward_label: "转发",
    import_forwards_failed: "主机已保存，但转发规则没有写入。",
    pane_split_right: "向右拆分",
    pane_split_down: "向下拆分",
    pane_zoom: "放大窗格",
    pane_unzoom: "显示全部分屏",
    pane_active: "活动",
    pane_label: "窗格",
    pane_pending: "待连接",
    pane_pending_body: "这个窗格在等待。没有启动任何进程，之前的输出也不会显示。",
    pane_connect: "连接",
    pane_connect_all: "全部启动",
    pane_remove: "移除窗格",
    pane_close: "关闭窗格",
    pane_resize_less: "缩小窗格",
    pane_resize_more: "放大尺寸",
    tab_menu_move_left: "标签左移",
    tab_menu_move_right: "标签右移",
    tab_menu_move_to_new_window: "移至新窗口",
    tab_menu_move_to_window: "移至窗口 #{number}",
    new_window: "新建窗口",
    new_window_hint: "打开一个新的 Shellune 窗口，共享主机、配置与 Vault",
    tab_drag_tear_off_hint: "松开以在新窗口打开",
    tab_move_blocked_connecting: "请等待连接建立完成后再将该标签页移至其他窗口",
    tab_menu_rename: "重命名标签\u{2026}",
    tab_rename_title: "重命名标签",
    tab_rename_placeholder: "标签名称",
    tab_rename_hint: "此处只修改标签，已保存的连接名称保持不变。",
    tab_rename_save: "保存",
    tab_rename_empty: "留空时使用自动标题。",
    tab_rename_auto: "恢复自动标题",
    tab_rename_limit: "名称最多可用 {max} 个字符。",
    tab_rename_trim: "保留前 {max} 个字符",
    tab_accent_label: "标签辨识色",
    tab_accent_none: "不设颜色",
    tab_accent_iris: "鸢尾蓝",
    tab_accent_violet: "紫罗兰",
    tab_accent_teal: "青绿",
    tab_accent_lime: "黄绿",
    tab_accent_orchid: "兰紫",
    tab_accent_clay: "陶土",
    tab_list_title: "全部标签",
    tabs_scroll_start: "向左滚动标签",
    tabs_scroll_end: "向右滚动标签",
    tab_list_hint: "按顶栏顺序列出全部标签，选择即切换。",
    tab_list_search_placeholder: "搜索标签或窗格的名称、地址、状态",
    tab_list_empty_search: "没有匹配的标签。",
    session_reopen_missing_host: "无法重新打开：原主机记录已被删除。",
    tab_mark_bell: "响铃",
    tab_mark_finished: "结束",
    tab_mark_bell_hint: "后台 Shell 响铃了。打开这个标签即清除标记；响铃字节照常送到了它的程序。",
    tab_mark_finished_hint: "Shell 报告后台的一条命令已结束。打开这个标签即清除标记。",
    pane_missing_host: "这台主机没有保存",
    pane_missing_next: "修复主机或移除这个窗格。没有建立连接。",
    workspace_dangling_tab: "保存的活动标签不在这个工作区里。请另选一个标签，其余标签已保留。",
    workspace_dangling_pane: "保存的活动窗格不在它的标签上。请另选一个窗格，布局已保留。",
    pane_mode_classic: "经典终端",
    pane_mode_integrated: "命令块模式，内容未恢复",
    terminal_mode_blocks: "命令块",
    terminal_block_running: "进行中",
    terminal_block_unknown: "未知",
    terminal_block_exit: "退出码",
    terminal_block_details: "详情",
    terminal_block_copy_command: "复制命令",
    terminal_block_copy_output: "复制输出",
    terminal_block_copy_output_retained: "复制保留的输出",
    terminal_block_copy_both: "复制命令和输出",
    terminal_block_copy_both_retained: "复制命令和保留的输出",
    terminal_block_omitted: "仅保留末尾输出，较早的内容已丢弃。",
    terminal_block_rerun: "重新运行",
    terminal_rerun_running: "命令仍在运行",
    terminal_rerun_empty: "此块没有记录命令",
    terminal_rerun_gone: "此块已不再保留",
    terminal_rerun_not_live: "会话无法接收输入",
    terminal_duration_unknown: "未知",
    terminal_blocks_empty: "没有符合{cause}的命令块。",
    terminal_blocks_cause_query: "查询“{query}”",
    terminal_blocks_cause_filter: "筛选“{filter}”",
    terminal_blocks_cause_both: "查询“{query}”和筛选“{filter}”",
    terminal_blocks_clear: "清除条件",
    terminal_search: "查找终端内容",
    terminal_search_empty: "当前窗格无匹配",
    terminal_search_invalid: "正则表达式无效",
    terminal_search_updating: "正在更新",
    terminal_search_evicted: "所在的匹配已移出回滚记录",
    terminal_search_unavailable: "全屏程序运行时无法搜索历史",
    terminal_search_next: "下一个匹配",
    terminal_search_previous: "上一个匹配",
    terminal_search_case: "区分大小写",
    terminal_search_regex: "正则表达式",
    terminal_search_close: "关闭搜索",
    terminal_search_keys: "Enter 下一个 · Shift+Enter 上一个 · Esc 关闭",
    terminal_search_keyboard_terminal: "键盘已回到终端",
    terminal_paste_title: "确认粘贴",
    terminal_paste_target: "目标会话",
    terminal_paste_confirm: "粘贴",
    terminal_paste_cancel: "取消",
    terminal_paste_lines: "行",
    terminal_paste_runs: "确认后执行",
    terminal_paste_run_confirm: "执行命令",
    terminal_no_blocks: "请在已开启 Shell 集成的终端里运行命令，结果会显示在这里。",
    terminal_blocks_failed: "Shell 集成已失效。经典网格已保留。",
    terminal_filter_all: "全部命令",
    terminal_filter_running: "运行中",
    terminal_filter_unknown: "状态未知",
    terminal_filter_failed: "非零退出",
    terminal_filter_zero: "退出码 0",
    nav_forwards: "转发",
    nav_forwards_summary: "本地、远程与动态隧道",
    empty_forwards_title: "还没有转发规则",
    empty_forwards_body: "规则保存在这里，直到你启动。打开这一页不会监听。",
    forward_saved: "已保存",
    forward_starting: "正在启动",
    forward_listening: "监听中",
    forward_stopped: "已停止",
    forward_failed: "未在监听",
    forward_start: "启动",
    forward_stop: "停止",
    forward_save: "保存规则",
    forward_delete: "删除",
    forward_edit: "编辑",
    forward_exposure_title: "监听地址不是回环",
    forward_exposure_all: "绑定全部网卡后，能访问这台电脑的其他机器都可以连入。确认之前不会启动。",
    forward_exposure_named: "这个地址不是回环。能访问它的机器都可以连入。确认之前不会启动。",
    forward_exposure_confirm: "在这个地址上监听",
    forward_exposure_cancel: "只保留规则",
    forward_close_rules: "将停止以下端口转发",
    forward_close_app: "将停止以下端口转发",
    forward_open: "转发",
    forward_carrier_lost: "连接已关闭，这条转发不再监听。",
    forward_connect_only: "只建立转发连接，不打开终端",
};

/// Localized label for a session lifecycle state.
///
/// English reuses the domain label so the two cannot drift; Chinese is written
/// here because the domain crate stays language-neutral.
pub fn session_state_label(state: &SessionState, locale: Locale) -> String {
    // A process that ended the way it was asked to is not a disconnect: the tab, the
    // session bar, the list row and the notice all say the same word for it, so one
    // session never reports two different things about the same end (R17).
    if let SessionState::Disconnected(failure) = state
        && failure.ended_as_expected()
    {
        return locale.strings().terminal_exited.to_owned();
    }
    match locale {
        Locale::English => state.label().to_owned(),
        Locale::Chinese => match state {
            SessionState::Idle => "未开始",
            SessionState::Connecting => "连接中",
            SessionState::VerifyingHost => "校验主机身份",
            SessionState::Authenticating => "认证中",
            SessionState::Connected => "已连接",
            SessionState::Disconnected(_) => "已断开",
            SessionState::Failed(_) => "失败",
            SessionState::Closed => "已关闭",
        }
        .to_owned(),
    }
}

/// Localized label for a transfer state.
pub fn transfer_state_label(state: &TransferState, locale: Locale) -> String {
    match state {
        TransferState::Queued => match locale {
            Locale::English => "Queued".to_owned(),
            Locale::Chinese => "排队中".to_owned(),
        },
        TransferState::AwaitingOverwrite { .. } => match locale {
            Locale::English => "Waiting for your choice".to_owned(),
            Locale::Chinese => "等待你的选择".to_owned(),
        },
        TransferState::Running { .. } => match locale {
            Locale::English => "Running".to_owned(),
            Locale::Chinese => "进行中".to_owned(),
        },
        TransferState::Paused { .. } => match locale {
            Locale::English => "Paused".to_owned(),
            Locale::Chinese => "已暂停".to_owned(),
        },
        TransferState::Completed { .. } => match locale {
            Locale::English => "Completed".to_owned(),
            Locale::Chinese => "已完成".to_owned(),
        },
        TransferState::Failed { .. } => match locale {
            Locale::English => "Failed".to_owned(),
            Locale::Chinese => "失败".to_owned(),
        },
        TransferState::Cancelled { .. } => match locale {
            Locale::English => "Cancelled".to_owned(),
            Locale::Chinese => "已取消".to_owned(),
        },
    }
}

/// The next step an SSH failure suggests, in the interface language.
///
/// The SSH layer words its advice in English and does not know the interface language;
/// its sentence is the key here. A sentence this table does not know is shown as it
/// came, so a new hint is never hidden, only untranslated until it is added (a test
/// checks that every hint the SSH layer has today is here).
#[must_use]
pub fn next_step_text(english: &str, locale: Locale) -> &str {
    match locale {
        Locale::English => english,
        Locale::Chinese => match english {
            "Check the address and port, then connect again." => "检查地址和端口，然后重新连接。",
            "Check the network and the address, then try again." => "检查网络和地址，然后重试。",
            "Check the address, then try again." => "检查地址，然后重试。",
            "The connection stops here; nothing was stored." => "连接到此为止，没有保存任何内容。",
            "Connect again and accept or refuse the identity while it is shown." => {
                "重新连接，并在身份信息显示时选择接受或拒绝。"
            }
            "Do not continue. Check the server identity before trusting it again." => {
                "不要继续。重新信任之前，先核实服务器身份。"
            }
            "The server key cannot be compared; connect with a client that supports it." => {
                "无法比对这台服务器的密钥；请改用支持它的客户端连接。"
            }
            "Check the credentials, or change the authentication method." => {
                "检查凭据，或者换一种登录方式。"
            }
            "Ensure the remote server runs OpenSSH 10.6+ with this public key authorized, or switch this host to an Ed25519 key." => {
                "请确认远端服务器已运行 OpenSSH 10.6+ 并授权此公钥，或将此主机切换为 Ed25519 密钥。"
            }
            "Upgrade the remote SSH server to support mlkem768x25519-sha256, or set this host's SSH security profile to Modern." => {
                "请升级远端 SSH 服务器以支持 mlkem768x25519-sha256，或将此主机的 SSH 安全档位切换为「现代安全」。"
            }
            "Connect again and complete the interactive authentication prompt." => {
                "重新连接，并完成交互式认证提示。"
            }
            "Connect again and answer the verification prompt before it expires." => {
                "重新连接，并在验证提示过期前作答。"
            }
            "Choose a key file this account can read." => "选择一个本账号可以读取的私钥文件。",
            "Enter the key passphrase to continue." => "输入私钥口令后继续。",
            "Enter the correct passphrase for this key." => "输入这个私钥的正确口令。",
            "Choose a key file Shellune can read." => "选择一个 Shellune 能识别的私钥文件。",
            "Start the system SSH agent, then connect again." => {
                "启动系统 SSH Agent，然后重新连接。"
            }
            "Load a key into the agent, then connect again." => {
                "把私钥加载到 Agent 中，然后重新连接。"
            }
            "Use another identity, or a key file instead." => "换一个身份，或改用私钥文件。",
            "Load an identity the server accepts." => "加载一个服务器接受的身份。",
            "The server refused a terminal; use another account." => {
                "服务器拒绝分配终端；请换一个账号。"
            }
            "Connect again to open a new session." => "重新连接以打开新的会话。",
            "Fix the jump chain or the ProxyCommand, then connect again." => {
                "修正跳板链或 ProxyCommand，然后重新连接。"
            }
            "Connect again to start a new attempt." => "重新连接以开始一次新的尝试。",
            "Confirm the command to run it, or remove the ProxyCommand from the host." => {
                "确认后才会运行这条命令，或者从主机上去掉 ProxyCommand。"
            }
            "Check the proxy address and that the proxy is running, then try again." => {
                "检查代理地址并确认代理正在运行，然后重试。"
            }
            "Check the proxy user and its vault credential, then try again." => {
                "检查代理用户及其保险库凭据，然后重试。"
            }
            "The proxy would not reach the host; check the host address and the proxy's rules." => {
                "代理拒绝连接到目标主机；请检查主机地址和代理的访问规则。"
            }
            other => other,
        },
    }
}

// ---------------------------------------------------------------------------
// Copy of the redesigned shell: hosts home, settings, connection dialogs and the
// host tools (port forwarding, files, transfers).
// ---------------------------------------------------------------------------

/// Strings of the redesigned shell, kept apart from [`Strings`] so the two can be
/// read side by side.
pub struct UxStrings {
    /// Settings
    pub settings_title: &'static str,
    /// Appearance, language and terminal
    pub settings_summary: &'static str,
    /// New tab
    pub new_tab: &'static str,
    /// More ways to open a tab
    pub new_tab_menu: &'static str,
    /// Placeholder of the new-tab launcher's search
    pub launcher_placeholder: &'static str,
    /// Launcher row that connects to a typed address without saving it
    pub launcher_connect: &'static str,
    /// Session menu and pane header: detach a split pane into an independent tab
    pub pane_detach_to_tab: &'static str,
    /// Tab menu: merge another tab into the active tab as a right split
    pub tab_menu_merge_split_right: &'static str,
    /// Tab menu: merge another tab into the active tab as a bottom split
    pub tab_menu_merge_split_down: &'static str,
    /// Host context menu: connect host directly into a right split pane
    pub host_connect_split_right: &'static str,
    /// Host context menu: connect host directly into a bottom split pane
    pub host_connect_split_down: &'static str,
    /// Search hosts and commands
    pub search: &'static str,
    /// The word on the top bar's command palette trigger
    #[allow(dead_code)]
    pub topbar_commands: &'static str,
    /// This computer
    pub home_local_section: &'static str,
    /// Opens in a new tab
    pub home_local_hint: &'static str,
    /// Servers
    pub home_hosts_section: &'static str,
    /// Add your first server
    pub home_welcome_title: &'static str,
    /// Enter the address, user and sign-in once, then connect with one click. Just trying a server? Quick connect does not save anything.
    pub home_welcome_body: &'static str,
    /// Import from SSH config
    pub home_import: &'static str,
    /// No terminal is open
    pub terminals_empty_title: &'static str,
    /// Open a shell on this computer or connect to a server from Hosts.
    pub terminals_empty_body: &'static str,
    /// Appearance
    pub settings_appearance: &'static str,
    /// Theme
    pub settings_theme: &'static str,
    /// Follow the system, or stay light or dark
    pub settings_theme_hint: &'static str,
    /// Language
    pub settings_language: &'static str,
    /// Applies at once, including inside terminals
    pub settings_language_hint: &'static str,
    /// Interface text size
    pub settings_text_size: &'static str,
    /// Scales every label, button and list
    pub settings_text_size_hint: &'static str,
    /// Motion
    pub settings_motion: &'static str,
    /// Reduced skips short fades; so does the system's reduce-motion setting
    pub settings_motion_hint: &'static str,
    /// Notifications about the tabs that are not on screen
    pub settings_notices: &'static str,
    /// Bell reminder
    pub settings_bell_notice: &'static str,
    /// Label of the switch that colours addresses, links and failures in output
    pub settings_highlight: &'static str,
    /// Label of the switch that shows each host's operating system on its tile
    pub settings_os_icons: &'static str,
    /// What that switch does
    pub settings_os_icons_hint: &'static str,
    /// What that switch does
    pub settings_highlight_hint: &'static str,
    /// Marks the tab; the bell byte still reaches the program
    pub settings_bell_notice_hint: &'static str,
    /// Command-end reminder
    pub settings_finished_notice: &'static str,
    /// Marks the tab only when the shell reports the end
    pub settings_finished_notice_hint: &'static str,
    /// A reminder that is on
    pub notice_on: &'static str,
    /// A reminder that is off
    pub notice_off: &'static str,
    /// Terminal
    pub settings_terminal: &'static str,
    /// Font size
    pub settings_font_size: &'static str,
    /// Used by new terminals and the open ones
    pub settings_font_size_hint: &'static str,
    /// Default shell
    pub settings_default_shell: &'static str,
    /// What the + button opens
    pub settings_default_shell_hint: &'static str,
    /// Data
    pub settings_data: &'static str,
    /// Saved hosts
    pub settings_hosts_file: &'static str,
    /// Adds hosts from ~/.ssh/config after a preview
    pub settings_import_hint: &'static str,
    /// Version
    pub settings_version: &'static str,
    /// Connection
    pub settings_connection: &'static str,
    /// Keepalive and timeout
    pub settings_connection_policy: &'static str,
    /// The policy below is what every connection is dialled with
    pub settings_connection_hint: &'static str,
    /// Keepalive interval
    pub settings_keepalive_interval: &'static str,
    /// How long a silent connection waits before a probe
    pub settings_keepalive_interval_hint: &'static str,
    /// Unanswered probes
    pub settings_keepalive_misses: &'static str,
    /// How many probes may go unanswered before the connection is dropped
    pub settings_keepalive_misses_hint: &'static str,
    /// Connect timeout
    pub settings_connect_timeout: &'static str,
    /// How long reaching the host may take
    pub settings_connect_timeout_hint: &'static str,
    /// The policy in one line, with the three numbers filled in
    pub connection_summary: &'static str,
    /// The number of seconds without a reply before the connection counts as lost, with
    /// that number filled in
    pub connection_window: &'static str,
    /// Keepalive is off, so a silent link is not noticed
    pub connection_window_off: &'static str,
    /// What the interval and the probe count add up to
    pub connection_window_hint: &'static str,
    /// The global values are what a host without its own numbers is dialled with
    pub connection_defaults_note: &'static str,
    /// Keepalive
    pub host_connection_title: &'static str,
    /// Inherit the global default
    pub host_connection_inherit: &'static str,
    /// Off
    pub host_connection_off: &'static str,
    /// Override
    pub host_connection_override: &'static str,
    /// What inheriting means, with the values filled in
    pub host_connection_inherits: &'static str,
    /// Inheriting a global policy whose keepalive is off; nothing is probed.
    pub host_connection_inherits_off: &'static str,
    /// What switching keepalive off for one host means
    pub host_connection_off_note: &'static str,
    /// What an override applies to
    pub host_connection_override_note: &'static str,
    /// What an import applied, with the numbers filled in
    pub import_connection: &'static str,
    /// An import that turned keepalive off
    pub import_connection_off: &'static str,
    /// An import that set only part of the policy
    pub import_connection_partial: &'static str,
    /// A field was left empty
    pub connection_problem_missing: &'static str,
    /// The text is not a whole number
    pub connection_problem_number: &'static str,
    /// The text is below zero
    pub connection_problem_negative: &'static str,
    /// The interval is above what this build stores
    pub connection_problem_interval: &'static str,
    /// The probe count is below one or above what this build stores
    pub connection_problem_misses: &'static str,
    /// The connect timeout is below one or above what this build stores
    pub connection_problem_timeout: &'static str,
    /// Connect to
    pub connect_title: &'static str,
    /// Connect without saving. You can save the host afterwards from the session head.
    pub quick_hint: &'static str,
    /// Close
    pub tool_close: &'static str,
    /// Keep connecting in the background
    pub connect_background: &'static str,
    /// Port forwarding
    pub tool_forwards_title: &'static str,
    /// Every saved tunnel
    pub tool_forwards_all: &'static str,
    /// Tunnels through
    pub tool_forwards_host: &'static str,
    /// Transfers
    pub tool_transfers_title: &'static str,
    /// Uploads and downloads of every connection
    pub tool_transfers_subtitle: &'static str,
    /// New tunnel
    pub fwd_new: &'static str,
    /// Edit tunnel
    pub fwd_edit: &'static str,
    /// Type
    pub fwd_type: &'static str,
    /// Local
    pub fwd_kind_local: &'static str,
    /// Remote
    pub fwd_kind_remote: &'static str,
    /// SOCKS proxy
    pub fwd_kind_dynamic: &'static str,
    /// Reach a service the server can see (a database, an admin page) from this computer.
    pub fwd_kind_local_hint: &'static str,
    /// Let the server reach a service running on this computer.
    pub fwd_kind_remote_hint: &'static str,
    /// Send apps through the server: set their SOCKS proxy to the local port.
    pub fwd_kind_dynamic_hint: &'static str,
    /// Through host
    pub fwd_through: &'static str,
    /// Placeholder of the search in the through-host picker.
    pub fwd_host_search: &'static str,
    /// The through-host picker's line when no host matches its search.
    pub fwd_host_no_match: &'static str,
    /// The through-host control before a host is chosen.
    pub fwd_host_choose: &'static str,
    /// On this computer
    pub fwd_listen_local: &'static str,
    /// On the server
    pub fwd_listen_remote: &'static str,
    /// Destination, as the server sees it
    pub fwd_target_remote: &'static str,
    /// Destination on this computer
    pub fwd_target_local: &'static str,
    /// Opening {listen} on this computer reaches {target} through {host}.
    pub fwd_preview_local: &'static str,
    /// Opening {listen} on {host} reaches {target} on this computer.
    pub fwd_preview_remote: &'static str,
    /// Apps whose SOCKS proxy is {listen} go out through {host}.
    pub fwd_preview_dynamic: &'static str,
    /// No port forwarding yet
    pub fwd_empty_title: &'static str,
    /// A tunnel carries one port through an SSH host, so a service on one side can be used from the other.
    pub fwd_empty_body: &'static str,
    /// Save a host first: every tunnel runs through an SSH host.
    pub fwd_no_hosts: &'static str,
    /// Cancel
    pub fwd_cancel: &'static str,
    /// Optional custom label field heading in forward editor
    pub fwd_label: &'static str,
    /// Optional custom label placeholder in forward editor
    pub fwd_label_placeholder: &'static str,
    /// Save and immediately start the tunnel
    pub fwd_save_and_start: &'static str,
    /// Search placeholder in forwards list
    pub fwd_search_placeholder: &'static str,
    /// Status filter: all tunnels
    pub fwd_filter_all: &'static str,
    /// Status filter: active (listening or starting) tunnels
    pub fwd_filter_active: &'static str,
    /// Status filter: inactive (saved or stopped) tunnels
    pub fwd_filter_inactive: &'static str,
    /// Status filter: failed tunnels
    pub fwd_filter_failed: &'static str,
    /// Host filter: all hosts
    pub fwd_filter_all_hosts: &'static str,
    /// Empty state title when search/filters match no tunnels
    pub fwd_filtered_empty_title: &'static str,
    /// Empty state body when search/filters match no tunnels
    pub fwd_filtered_empty_body: &'static str,
    /// Clear active filters in forwards list
    pub fwd_clear_filters: &'static str,
    /// Start all tunnels for a host
    pub fwd_start_all: &'static str,
    /// Stop all active tunnels for a host
    pub fwd_stop_all: &'static str,
    /// Restart dropped tunnels after carrier disconnect
    pub fwd_restart_dropped: &'static str,
    /// Error banner when a list-level forward action fails
    pub fwd_action_failed: &'static str,
    /// Question before a tunnel is deleted
    pub fwd_delete_title: &'static str,
    /// The confirm button's own action, not the question it answers.
    pub fwd_delete_action: &'static str,
    /// What deleting does, with the tunnel and its state filled in
    pub fwd_delete_body: &'static str,
    /// Said in the delete question of a tunnel that is listening now
    pub fwd_delete_running: &'static str,
    /// Said in the delete question of a tunnel that is not listening
    pub fwd_delete_saved: &'static str,
    /// Why a delete that could not be saved left the tunnel as it was
    pub fwd_delete_unsaved: &'static str,
    /// Why a delete that could not be saved left a rule that was not running
    pub fwd_delete_unsaved_idle: &'static str,
    /// Said of the side that holds the listening port of a local forward
    pub fwd_here: &'static str,
    /// Said of the side the connection reaches for a local forward
    pub fwd_there: &'static str,
    /// Failure: the local port belongs to another program
    pub fwd_failure_in_use: &'static str,
    /// Failure: this account may not listen on that port
    pub fwd_failure_denied: &'static str,
    /// Failure: the server refused the tunnel; the reason is filled in
    pub fwd_failure_server: &'static str,
    /// Failure: the target did not accept a connection; the target is filled in
    pub fwd_failure_target: &'static str,
    /// Duplicate
    pub fwd_more: &'static str,
    /// Name
    pub files_name: &'static str,
    /// Size
    pub files_size: &'static str,
    /// Modified
    pub files_modified: &'static str,
    /// This computer
    pub files_this_computer: &'static str,
    /// Ports
    pub session_forwards: &'static str,
    pub custom_shell_title: &'static str,
    pub drop_upload_failed: &'static str,
    pub drop_uploading: &'static str,
    pub toast_uploaded: &'static str,
    pub toast_downloaded: &'static str,
    pub toast_path_copied: &'static str,
    pub files_open: &'static str,
    pub files_copy_path: &'static str,
    /// Tooltip of the box that marks one row of a file column
    pub files_mark_row: &'static str,
    /// Tooltip of the same box once the row is marked
    pub files_unmark_row: &'static str,
    pub drop_uploading_files: &'static str,
    pub settings_scheme: &'static str,
    pub settings_scheme_hint: &'static str,
    pub settings_scheme_app: &'static str,
    pub settings_terminal_group_appearance: &'static str,
    pub settings_terminal_group_typography: &'static str,
    pub settings_terminal_group_cursor_buffer: &'static str,
    pub settings_terminal_group_behavior: &'static str,
    pub settings_terminal_group_history_logs: &'static str,
    pub settings_session_logs: &'static str,
    pub settings_session_logs_hint: &'static str,
    pub settings_session_logs_folder: &'static str,
    pub settings_session_logs_format: &'static str,
    pub settings_session_logs_open: &'static str,
    pub settings_terminal_preview_label: &'static str,
    pub settings_terminal_scheme_base: &'static str,
    pub settings_terminal_scheme_themes: &'static str,
    pub settings_terminal_font_primary_label: &'static str,
    pub settings_terminal_font_presets_label: &'static str,
    pub settings_terminal_cursor_shape_label: &'static str,
    pub settings_terminal_scrollback_unit: &'static str,
    pub settings_terminal_font: &'static str,
    pub settings_terminal_font_hint: &'static str,
    pub settings_terminal_cjk_font_label: &'static str,
    pub settings_terminal_font_missing: &'static str,
    pub settings_terminal_cjk_missing: &'static str,
    pub settings_terminal_font_clear: &'static str,
    pub settings_group_general: &'static str,
    pub settings_group_connections: &'static str,
    pub settings_group_ai_mcp: &'static str,
    pub settings_group_system: &'static str,
    pub settings_monitor: &'static str,
    pub settings_ai_assistant: &'static str,
    pub settings_mcp_server: &'static str,
    pub settings_ext_mcp: &'static str,
    pub settings_sub_appearance: &'static str,
    pub settings_sub_terminal: &'static str,
    pub settings_sub_connection: &'static str,
    pub settings_sub_monitor: &'static str,
    pub settings_sub_workspace: &'static str,
    pub settings_sub_mcp_server: &'static str,
    pub settings_sub_ext_mcp: &'static str,
    pub settings_sub_keys: &'static str,
    pub settings_sub_notices: &'static str,
    pub settings_sub_security: &'static str,
    pub settings_sub_data: &'static str,
    pub settings_sub_sync: &'static str,
    pub settings_sub_about: &'static str,
    pub settings_font_system_default: &'static str,
    pub settings_font_system_default_named: &'static str,
    pub settings_font_cjk_auto: &'static str,
    pub settings_font_search_placeholder: &'static str,
    pub settings_font_group_recommended: &'static str,
    pub settings_font_group_cjk: &'static str,
    pub settings_font_group_other: &'static str,
    pub settings_font_use_custom: &'static str,
    pub settings_font_custom_badge: &'static str,
    pub settings_font_installed_badge: &'static str,
    pub settings_font_not_installed_badge: &'static str,
    pub settings_font_count: &'static str,
    pub settings_font_empty_hint: &'static str,
    pub settings_font_picker_keys: &'static str,
    pub settings_font_ligatures_on_badge: &'static str,
    pub settings_connection_group_security: &'static str,
    pub settings_connection_group_keepalive: &'static str,
    pub settings_auto_reconnect: &'static str,
    pub settings_auto_reconnect_hint: &'static str,
    pub settings_auto_reconnect_attempts: &'static str,
    pub settings_auto_reconnect_attempts_hint: &'static str,
    pub settings_auto_reconnect_delay: &'static str,
    pub settings_auto_reconnect_delay_hint: &'static str,
    pub settings_line_height: &'static str,
    pub settings_line_height_hint: &'static str,
    pub settings_cursor: &'static str,
    pub settings_cursor_hint: &'static str,
    pub settings_cursor_block: &'static str,
    pub settings_cursor_beam: &'static str,
    pub settings_cursor_underline: &'static str,
    pub settings_cursor_blink: &'static str,
    pub settings_scrollback: &'static str,
    pub settings_scrollback_hint: &'static str,
    pub settings_clipboard: &'static str,
    pub settings_clipboard_hint: &'static str,
    pub settings_copy_on_select: &'static str,
    /// Label of the terminal font ligature switch (R9).
    pub settings_terminal_ligatures: &'static str,
    /// What the ligature switch changes, under its label (R9).
    pub settings_terminal_ligatures_hint: &'static str,
    pub settings_right_click_label: &'static str,
    pub settings_right_click_menu: &'static str,
    pub settings_right_click_paste: &'static str,
    pub custom_shell_body: &'static str,
    pub custom_shell_run: &'static str,
    /// Keyboard shortcuts group of the settings page
    pub settings_keys: &'static str,
    pub settings_keys_hint: &'static str,
    /// Shown while the category column has the keyboard.
    pub settings_nav_hint: &'static str,
    pub keys_change: &'static str,
    pub keys_unbind: &'static str,
    pub keys_reset: &'static str,
    pub keys_reset_all: &'static str,
    pub keys_unbound: &'static str,
    pub keys_changed: &'static str,
    pub keys_default: &'static str,
    pub keys_capture_title: &'static str,
    pub keys_capture_hint: &'static str,
    pub keys_capture_cancel: &'static str,
    pub keys_no_match: &'static str,
    pub keys_custom_summary: &'static str,
    pub keys_problem_hint: &'static str,
    pub keys_save_failed: &'static str,
    pub keys_save_failed_next: &'static str,
    /// Label above the scope filter of the shortcut page
    pub keys_scope_label: &'static str,
    /// The scope filter's "every scope" choice
    pub keys_scope_all: &'static str,
    /// What to do about two actions that answer one combination
    pub keys_conflict_next: &'static str,
    /// Non-blocking warning when a Shell-wide action is rebound to Alt+Arrow (R6)
    pub keys_shell_conflict_warning: &'static str,
    /// Title of the shortcut-command manager
    pub snippet_manage_title: &'static str,
    /// What filling in and running do
    pub snippet_manage_hint: &'static str,
    /// Where the commands are stored, and what must not be kept there
    pub snippet_storage_note: &'static str,
    /// Button: write a new command
    pub snippet_new: &'static str,
    /// Title of the editor when changing a command
    pub snippet_edit_title: &'static str,
    /// Label of the name field
    pub snippet_field_name: &'static str,
    /// Label of the command field
    pub snippet_field_body: &'static str,
    /// Placeholder of the name field
    pub snippet_name_placeholder: &'static str,
    /// Placeholder of the command field; names the key that adds a line
    pub snippet_body_placeholder: &'static str,
    /// Editor key hint under the fields
    pub snippet_editor_keys: &'static str,
    /// Button: save the command
    pub snippet_save: &'static str,
    /// Row button: write the command into the terminal without running it
    pub snippet_insert: &'static str,
    /// Row button: write the command and submit it once
    pub snippet_run: &'static str,
    /// Said beside the fill-in action: the text is written and nothing runs
    pub snippet_fill_hint: &'static str,
    /// Said beside the run action: it is written and submitted once
    pub snippet_run_hint: &'static str,
    /// Row button: copy the command to the clipboard
    pub snippet_copy: &'static str,
    /// Tooltip for the copy button of one snippet row
    pub snippet_copy_hint: &'static str,
    /// Row button: change the command
    pub snippet_edit: &'static str,
    /// Row button: remove the command
    pub snippet_delete: &'static str,
    /// Question before a command is removed
    pub snippet_delete_title: &'static str,
    /// What deleting does, with the name filled in
    pub snippet_delete_body: &'static str,
    /// Answer that deletes the command
    pub snippet_delete_yes: &'static str,
    /// Answer that keeps the command
    pub snippet_delete_no: &'static str,
    /// Empty state of the manager
    pub snippet_empty_title: &'static str,
    /// What to do first when nothing is saved
    pub snippet_empty_body: &'static str,
    /// Toast and note: no terminal is open
    pub snippet_no_terminal: &'static str,
    /// Next step after that note
    pub snippet_no_terminal_body: &'static str,
    /// Toast and note: the terminal on screen has no running shell
    pub snippet_terminal_ended: &'static str,
    /// Next step after that note
    pub snippet_terminal_ended_body: &'static str,
    /// Toast: the command was typed into the terminal
    pub snippet_inserted: &'static str,
    /// Toast: the command was sent to the terminal
    pub snippet_sent: &'static str,
    /// Toast: the command is held in the pane's paste prompt, nothing written yet
    pub snippet_waiting: &'static str,
    /// What the prompt asks for next, after the note above
    pub snippet_waiting_body: &'static str,
    /// Toast: the command was saved
    pub snippet_saved: &'static str,
    /// Toast: the command was deleted
    pub snippet_deleted: &'static str,
    /// Title shown when the file could not be read
    pub snippet_unreadable_title: &'static str,
    /// What happens to the unreadable file, with the path filled in
    pub snippet_unreadable_body: &'static str,
    /// Why a save did not happen, with the storage reason filled in
    pub snippet_save_failed_detail: &'static str,
    /// Line count of a command body, with the number filled in
    pub snippet_line_count: &'static str,
    /// How many commands are saved, with the number filled in
    pub snippet_count: &'static str,
    /// Palette action: open the manager
    pub snippet_manage_action: &'static str,
    /// Palette action: start a new command
    pub snippet_new_action: &'static str,
    /// Palette entry for inserting a command, with its name filled in
    pub snippet_insert_action: &'static str,
    /// Palette entry for running a command, with its name filled in
    pub snippet_run_action: &'static str,
    /// Refusal: the name is empty
    pub snippet_problem_name_empty: &'static str,
    /// Refusal: the name is too long, with the limit filled in
    pub snippet_problem_name_long: &'static str,
    /// Refusal: the body is empty
    pub snippet_problem_body_empty: &'static str,
    /// Refusal: the body is too long, with the limit filled in
    pub snippet_problem_body_long: &'static str,
    /// Refusal: the command is no longer in the library
    pub snippet_problem_unknown: &'static str,
    /// Heading of the group column on a wide window
    pub hosts_groups_title: &'static str,
    /// Hover on a host row's connect button: the faster way in
    pub hosts_connect_hint: &'static str,
    /// Example a host form's empty group field shows
    pub host_example_group: &'static str,
    /// Hover on a value that one click copies
    pub copy_click_hint: &'static str,
    /// Toast after a value was copied
    pub toast_copied: &'static str,
    /// Connection progress: reaching the server
    pub connect_step_dial: &'static str,
    /// Connection progress: checking the server's identity
    pub connect_step_identity: &'static str,
    /// Connection progress: signing in
    pub connect_step_login: &'static str,
    /// Connection progress: opening the terminal
    pub connect_step_terminal: &'static str,
    /// Paste dialog: a final line break will run the text as soon as it lands
    pub paste_trailing_break: &'static str,
    /// Paste dialog: drops the final line break so nothing runs on its own
    pub paste_trim_break: &'static str,
    /// Paste dialog: how the text can be changed and confirmed
    pub paste_edit_hint: &'static str,
    /// Paste dialog, while the text is being edited
    pub paste_editing_hint: &'static str,
    /// Changed server identity: the label of the fingerprint trusted before
    pub identity_stored: &'static str,
    /// Changed server identity: the label of the fingerprint presented now
    pub identity_presented: &'static str,
    /// Changed server identity: drop the old record and verify the new one
    pub identity_replace: &'static str,
    /// Sign-in method: try what the computer has
    pub auth_auto: &'static str,
    /// What the automatic sign-in tries
    pub auth_auto_hint: &'static str,
    /// Host dialog: name field, which may stay empty
    pub host_name_optional: &'static str,
    /// Host dialog: group field, which may stay empty
    pub host_group_optional: &'static str,
    /// Host dialog: the password of the automatic method
    pub host_password_optional: &'static str,
    /// Label of the user name a VNC server asks for only sometimes.
    pub host_user_optional: &'static str,
    /// Host dialog: the key file is protected by a passphrase
    pub host_key_has_passphrase: &'static str,
    /// Host dialog: the group of jump hosts and the ProxyCommand
    pub host_group_route: &'static str,
    /// Host dialog: the group of the transfer protocol
    pub host_group_transfer: &'static str,
    /// Connection dialog: the group of what the protocol lets the user choose
    pub host_group_options: &'static str,
    /// Host dialog: the placeholder of the jump host picker's search
    pub host_jump_search: &'static str,
    /// Host dialog: the jump host picker has no saved SSH host left to offer
    pub host_jump_none_left: &'static str,
    /// Host dialog: the jump host picker's search matches no host
    pub host_jump_no_match: &'static str,
    /// Group action: create a group
    pub hosts_group_new: &'static str,
    /// Group action: rename a group
    pub hosts_group_rename: &'static str,
    /// Group action: move the selected hosts into a group
    pub hosts_group_move: &'static str,
    /// Group action: delete a group, moving its hosts somewhere else
    pub hosts_group_delete: &'static str,
    /// Placeholder of the field that narrows an import preview
    pub import_search_placeholder: &'static str,
    /// How many hosts a preview shows of how many it describes
    pub import_count: &'static str,
    /// What an import preview with more rows than it draws says about the rest
    pub import_row_limit: &'static str,
    /// Field label: the group name
    pub hosts_group_name_label: &'static str,
    /// Refusal: the dialog was confirmed with no name
    pub hosts_group_name_required: &'static str,
    /// Which destination means "no group at all"
    pub hosts_group_destination_hint: &'static str,
    /// Button: create the named group
    pub hosts_group_create_action: &'static str,
    /// Button: rename the group
    pub hosts_group_rename_action: &'static str,
    /// Button: move the selected hosts into the group named `{name}`
    pub hosts_group_move_action: &'static str,
    /// Button: take the selected hosts out of every group
    pub hosts_move_ungrouped_action: &'static str,
    /// Destination row that means "no group at all"
    pub hosts_move_none_row: &'static str,
    /// Title of the move dialog for `{count}` hosts
    pub hosts_move_title: &'static str,
    /// Button: delete the group and keep its hosts
    pub hosts_group_delete_action: &'static str,
    /// What deleting a group does to its hosts, with the number filled in
    pub hosts_group_delete_body: &'static str,
    /// Toast: the group was created
    pub hosts_group_created: &'static str,
    /// Toast: the group was renamed, with the number of hosts filled in
    pub hosts_group_renamed: &'static str,
    /// Toast: the group was deleted, with the number of hosts filled in
    pub hosts_group_deleted: &'static str,
    /// Toast: hosts were moved, with the number filled in
    pub hosts_moved: &'static str,
    /// Label of the status filter
    pub hosts_status_label: &'static str,
    /// Status filter: every host
    pub hosts_status_any: &'static str,
    /// Status filter: a host with an open session
    pub hosts_status_connected: &'static str,
    /// Status filter: a host that was reached before
    pub hosts_status_recent: &'static str,
    /// Status filter: a host the book never recorded a connection for
    pub hosts_status_never: &'static str,
    /// Label of the protocol filter
    pub hosts_protocol_label: &'static str,
    /// Protocol filter: every protocol
    pub hosts_protocol_all: &'static str,
    /// Sidebar group locator placeholder
    pub hosts_group_search_placeholder: &'static str,
    /// Sidebar group locator empty result
    pub hosts_group_no_match: &'static str,
    /// Sidebar group locator clear button
    pub hosts_group_search_clear: &'static str,
    /// Multi-select scope boundary note: batch & move apply to SSH hosts only
    pub hosts_selection_ssh_only: &'static str,
    /// Group selector row that keeps a typed path that no saved group has
    pub hosts_group_picker_create: &'static str,
    /// Validation: port is not a number
    pub validation_port_not_number: &'static str,
    /// Validation: port out of range
    pub validation_port_range: &'static str,
    /// Validation: address port conflicts with port field
    pub validation_address_port_conflict: &'static str,
    /// Validation: baud is not a number
    pub validation_baud_not_number: &'static str,
    /// Validation: baud out of range
    pub validation_baud_range: &'static str,
    /// Validation: data bits is not a number
    pub validation_data_bits_not_number: &'static str,
    /// Validation: data bits out of range
    pub validation_data_bits_range: &'static str,
    /// Validation: invalid serial framing (5 data bits + 2 stop bits)
    pub validation_serial_framing: &'static str,
    /// Validation: address is empty
    pub validation_address_empty: &'static str,
    /// Validation: address contains whitespace
    pub validation_address_whitespace: &'static str,
    /// Validation: user is empty
    pub validation_user_empty: &'static str,
    /// Validation: user contains whitespace
    pub validation_user_whitespace: &'static str,
    /// Validation: name is empty
    pub validation_name_empty: &'static str,
    /// Validation: serial device is empty
    pub validation_device_empty: &'static str,
    /// Validation: field contains control characters
    pub validation_control_char: &'static str,
    /// Validation: group path is invalid
    pub validation_group_invalid: &'static str,
    /// Scope: the hosts the current search and filters keep
    pub hosts_scope_current: &'static str,
    /// Scope: every saved host
    pub hosts_scope_all: &'static str,
    /// How many hosts are selected, with the number filled in
    pub hosts_selection_count: &'static str,
    /// Button: select every host the scope names
    pub hosts_select_scope: &'static str,
    /// Button: empty the selection
    pub hosts_select_none: &'static str,
    /// Button: turn on the selection boxes
    pub hosts_select_start: &'static str,
    /// Button: clear the search and every filter
    pub hosts_filter_clear: &'static str,
    /// What a narrowing filter leaves behind when nothing matches
    pub hosts_no_match_hint: &'static str,
    /// The group column when no group has been made yet
    pub hosts_group_empty: &'static str,
    /// Button: open the batch task preview for the selected hosts
    pub hosts_batch_open: &'static str,
    /// Hint: what a batch task does
    pub hosts_batch_open_hint: &'static str,
    /// Title of the batch panel
    pub batch_title: &'static str,
    /// Subtitle of the preview: nothing connects before confirmation
    pub batch_preview_subtitle: &'static str,
    /// Section label: the hosts the task would run on
    pub batch_targets_section: &'static str,
    /// How many hosts would run, with the number filled in
    pub batch_targets_count: &'static str,
    /// Scope label inside the preview
    pub batch_scope_label: &'static str,
    /// Note above the selected hosts that could not be included
    pub batch_targets_refused: &'static str,
    /// How many selected hosts are hidden by the current filter
    pub batch_targets_more: &'static str,
    /// Section label: the commands, in order
    pub batch_steps_section: &'static str,
    /// Button: add one more command step
    pub batch_step_add: &'static str,
    /// Button: remove one command step
    pub batch_step_remove: &'static str,
    /// Placeholder of a command field
    pub batch_step_placeholder: &'static str,
    /// Label of the field that limits how many hosts run at once
    pub batch_concurrency: &'static str,
    /// Hint under that field, with the limit filled in
    pub batch_concurrency_hint: &'static str,
    /// Label of the failure policy control
    pub batch_failure: &'static str,
    /// Failure policy: skip that host, keep the others
    pub batch_failure_skip: &'static str,
    /// Failure policy: stop scheduling new hosts
    pub batch_failure_stop: &'static str,
    /// Label of the optional task name
    pub batch_name: &'static str,
    /// Placeholder of the task name
    pub batch_name_placeholder: &'static str,
    /// Button: confirm the task and start the run
    pub batch_confirm: &'static str,
    /// Button: put the preview away
    pub batch_cancel: &'static str,
    /// Button: close the run page
    pub batch_close: &'static str,
    /// Run state: running
    pub batch_run_running: &'static str,
    /// Run state: paused, and what a pause leaves alone
    pub batch_run_paused: &'static str,
    /// Run state: cancelling, and that the remote command has not ended yet
    pub batch_run_cancelling: &'static str,
    /// Run state: cancelled
    pub batch_run_cancelled: &'static str,
    /// Run state: completed
    pub batch_run_completed: &'static str,
    /// Run state: finished with failures
    pub batch_run_failed: &'static str,
    /// Run state: interrupted by a restart
    pub batch_run_interrupted: &'static str,
    /// Progress line, with finished, total, running and concurrency filled in
    pub batch_run_progress: &'static str,
    /// Button: pause the run
    pub batch_run_pause: &'static str,
    /// Button: continue a paused run
    pub batch_run_resume: &'static str,
    /// Button: ask the run to stop
    pub batch_run_cancel: &'static str,
    /// Button: retry the hosts that did not succeed
    pub batch_run_retry: &'static str,
    /// Section label above a host's output
    pub batch_run_output: &'static str,
    /// What the output pane says before a host printed anything
    pub batch_run_output_empty: &'static str,
    /// Note above a bounded output log, with the number of dropped lines filled in
    pub batch_run_output_dropped: &'static str,
    /// Section label above the per-step times
    pub batch_run_timeline: &'static str,
    /// One step of the timeline, with the one-based number filled in
    pub batch_run_step: &'static str,
    /// What a retry does not do, said where the retry is offered
    pub batch_no_rollback: &'static str,
    /// Note on a preview that is a retry
    pub batch_retry_note: &'static str,
    /// The question asked about an unknown host identity
    pub batch_trust_question: &'static str,
    /// Button: accept the presented identity
    pub batch_trust_accept: &'static str,
    /// Button: decline the presented identity
    pub batch_trust_decline: &'static str,
    /// The question asked about a local ProxyCommand
    pub batch_proxy_question: &'static str,
    /// How many steps the task has, with the number filled in
    pub batch_count_steps: &'static str,
    /// One step result, with the exit status filled in
    pub batch_exit: &'static str,
    /// A host that starts at a later step, with the number filled in
    pub batch_from_step: &'static str,
    /// Prompt shown when a preview has no target at all
    pub batch_no_targets: &'static str,
    /// Why a host has no route: no saved sign-in
    pub batch_reason_no_credential: &'static str,
    /// Why a host has no route: the saved host is gone
    pub batch_reason_missing_host: &'static str,
    /// The task definition could not be saved, with the reason filled in
    pub batch_save_failed: &'static str,
    /// A line of the run log could not be written
    pub batch_log_failed: &'static str,
    /// Step state: waiting
    pub batch_step_pending: &'static str,
    /// Step state: running
    pub batch_step_running: &'static str,
    /// Step state: succeeded
    pub batch_step_succeeded: &'static str,
    /// Step state: failed
    pub batch_step_failed: &'static str,
    /// Step state: skipped
    pub batch_step_skipped: &'static str,
    /// Step state: cancelled
    pub batch_step_cancelled: &'static str,
    /// Step state: already done by the run this one retries
    pub batch_step_already_done: &'static str,
    /// Step state: interrupted by a restart
    pub batch_step_interrupted: &'static str,
    /// Host state: queued
    pub batch_host_queued: &'static str,
    /// Host state: connecting
    pub batch_host_connecting: &'static str,
    /// Host state: running
    pub batch_host_running: &'static str,
    /// Host state: waiting for the user's answer
    pub batch_host_waiting: &'static str,
    /// Host state: succeeded
    pub batch_host_succeeded: &'static str,
    /// Host state: failed
    pub batch_host_failed: &'static str,
    /// Host state: cancelled
    pub batch_host_cancelled: &'static str,
    /// Host state: skipped
    pub batch_host_skipped: &'static str,
    /// Host state: interrupted
    pub batch_host_interrupted: &'static str,
    /// Segmented switch: the saved tasks
    pub batch_switch_library: &'static str,
    /// Segmented switch: the run this window is driving
    pub batch_switch_run: &'static str,
    /// Segmented switch: the stored runs
    pub batch_switch_history: &'static str,
    /// Segmented switch: the definition being edited
    pub batch_switch_editor: &'static str,
    /// The top bar control that opens the task centre
    pub batch_center_open: &'static str,
    /// Hint under the top bar control
    pub batch_center_open_hint: &'static str,
    /// Title of the saved tasks
    pub batch_library_title: &'static str,
    /// Empty state of the saved tasks: title
    pub batch_library_empty_title: &'static str,
    /// Empty state of the saved tasks: body
    pub batch_library_empty_body: &'static str,
    /// Button: a new definition from the current selection
    pub batch_library_new: &'static str,
    /// Button: edit one saved definition
    pub batch_library_edit: &'static str,
    /// Button: delete one saved definition
    pub batch_library_delete: &'static str,
    /// Question: delete this saved task?
    pub batch_library_delete_ask: &'static str,
    /// Answer: delete it
    pub batch_library_delete_yes: &'static str,
    /// Answer: keep it
    pub batch_library_delete_no: &'static str,
    /// Toast: a saved task was deleted
    pub batch_library_deleted: &'static str,
    /// Row meta: the hosts, steps and concurrency of a saved task
    pub batch_library_row_meta: &'static str,
    /// How many saved tasks the library does not list, with the number filled in
    #[allow(dead_code)]
    pub batch_library_more: &'static str,
    /// A saved task that has no name
    pub batch_untitled: &'static str,
    /// Toast: the definition was saved and nothing ran
    pub batch_saved: &'static str,
    /// Button: save the definition without running it
    pub batch_save_draft: &'static str,
    /// Tooltip of the button that moves one step earlier
    pub batch_step_up: &'static str,
    /// Tooltip of the button that moves one step later
    pub batch_step_down: &'static str,
    /// Title of the stored runs
    pub batch_history_title: &'static str,
    /// Subtitle of the stored runs
    pub batch_history_subtitle: &'static str,
    /// Empty state of the stored runs
    pub batch_history_empty: &'static str,
    /// Label of the status filter
    pub batch_history_filter: &'static str,
    /// Filter value: every status
    pub batch_history_filter_any: &'static str,
    /// How many older runs are not listed
    pub batch_history_omitted: &'static str,
    /// A stored record that could not be read
    pub batch_history_damaged: &'static str,
    /// Button: open one stored run
    pub batch_history_open: &'static str,
    /// Button: back to the list of runs
    pub batch_history_back: &'static str,
    /// Hint: choose a host to read its output
    pub batch_history_no_host: &'static str,
    /// When one stored run started
    pub batch_history_when: &'static str,
    /// How many hosts of one stored run finished, out of how many
    pub batch_history_hosts: &'static str,
    /// The output of a host whose log was not read
    pub batch_history_output_unread: &'static str,
    /// The same, with the reason the log could not be read
    pub batch_history_output_unread_reason: &'static str,
    /// No complete event could be recovered from the stored log.
    pub batch_history_incomplete_log: &'static str,
    /// Button: copy the diagnostics of one run
    pub batch_diagnostics_copy: &'static str,
    /// Toast: the diagnostics were copied
    pub batch_diagnostics_copied: &'static str,
    /// Button: leave the run page and keep the run going
    pub batch_run_background: &'static str,
    /// Hint: what the background indicator does
    pub batch_run_background_hint: &'static str,
    /// The top bar indicator of a run that is still going
    pub batch_indicator_running: &'static str,
    /// The top bar indicator of a run that ended with failures
    pub batch_indicator_failed: &'static str,
    /// The run record under runs/ could not be written
    pub batch_run_save_failed: &'static str,
    /// A retry confirmation: what it will and will not do
    pub batch_retry_confirm: &'static str,
    /// Tooltip for clearing a text field
    pub field_clear: &'static str,
    /// Floating pill in a scrolled-back terminal
    pub terminal_jump_bottom: &'static str,
    /// Context-menu action to return to the live terminal prompt
    pub terminal_jump_bottom_short: &'static str,
    /// Context-menu action to select the entire terminal buffer
    pub terminal_select_all: &'static str,
    /// Tooltip on the font-size badge to reset to the default size
    pub terminal_font_reset: &'static str,
    /// Context-menu action to copy a host or connection address
    pub host_copy_target: &'static str,
    /// The placeholder of the home page's quick-connect bar
    pub home_quick_placeholder: &'static str,
    /// A quick-connect result that dials an unsaved address
    pub home_quick_temporary: &'static str,
    /// Detail of that result: nothing is saved
    pub home_quick_temporary_hint: &'static str,
    /// Keycap beside the result Enter opens
    pub home_quick_enter: &'static str,
    /// Tooltip of the keycap on the search's first match: what Enter does there
    pub home_enter_first_hint: &'static str,
    /// The heading over the starting points a small book offers under its list.
    pub home_more_ways: &'static str,
    /// What an import from the SSH config does, under its tile.
    pub home_more_import_hint: &'static str,
    /// What a restore does, under its tile.
    pub home_more_restore_hint: &'static str,
    /// What the quick-connect tile says: typing an address into the search connects.
    pub home_more_quick: &'static str,
    /// The line under the quick-connect tile.
    pub home_more_quick_hint: &'static str,
    /// The toolbar switch that lays the hosts out as cards.
    pub home_layout_grid: &'static str,
    /// The toolbar switch that lays the hosts out as dense rows.
    pub home_layout_list: &'static str,
    /// The home page's menu of local terminals
    pub home_local_button: &'static str,
    /// Heading of the serial connections in that menu
    pub home_serial_section: &'static str,
    /// Menu entry: a new serial connection
    pub home_serial_new: &'static str,
    /// The sidebar entry of the favourite records
    pub home_favorites_section: &'static str,
    /// Tooltip of the toolbar's "⋯" menu
    pub home_card_more: &'static str,
    /// Heading of the orders in the filter menu
    pub home_sort_label: &'static str,
    /// Order: as saved
    pub home_sort_saved: &'static str,
    /// Order: by name
    pub home_sort_name: &'static str,
    /// Order: most recently reached first
    pub home_sort_recent: &'static str,
    /// Tooltip of the toolbar's filter menu
    pub home_filter: &'static str,
    /// Tooltip: fold the sidebar to its icons
    pub home_sidebar_collapse: &'static str,
    /// Tooltip: unfold the sidebar
    pub home_sidebar_expand: &'static str,
    /// The favourites view when nothing is marked
    pub home_favorites_empty: &'static str,
    /// The line under it: how a record gets there
    pub home_favorites_empty_hint: &'static str,
    /// Action: mark a record as a favourite
    pub favorite_add: &'static str,
    /// Action: clear a record's favourite mark
    pub favorite_remove: &'static str,
    /// Palette entry: mark the named record as a favourite
    pub favorite_add_named: &'static str,
    /// Palette entry: clear the named record's mark
    pub favorite_remove_named: &'static str,
    /// Toast after a record was marked
    pub favorite_added: &'static str,
    /// Toast after a mark was cleared
    pub favorite_removed: &'static str,
    /// Tooltip of the terminal bar's menu that holds the tools a narrow bar folded
    pub terminal_more: &'static str,
    /// The line under it: the attempt's own steps are behind the tab
    pub session_connecting_card_hint: &'static str,
    /// The banner over a terminal whose session is coming back: `{target}` (ADR-6)
    pub banner_reconnecting: &'static str,
    /// The banner's command that stops a reconnect and keeps the last screen
    pub banner_cancel: &'static str,
    /// Tooltip of the banner's close button
    pub banner_dismiss: &'static str,
    /// The title of the banner's unfolded diagnostic
    pub banner_diagnostic: &'static str,
    /// The command that copies the whole diagnostic
    pub banner_copy_diagnostic: &'static str,
    /// Palette detail suffix when a host connects through jump hosts: `{count}`
    pub palette_host_jumps: &'static str,
    /// Palette detail suffix when a host connects through a single jump host
    pub palette_host_jumps_one: &'static str,
    /// Palette detail suffix when a host uses a ProxyCommand
    pub palette_host_proxy_command: &'static str,
    /// Empty group state body when no search is active
    pub hosts_group_empty_body: &'static str,
    /// Action in selection bar to delete all selected hosts
    pub hosts_delete_selected: &'static str,
    /// Confirmation dialog title when deleting multiple selected hosts
    pub hosts_delete_selected_title: &'static str,
    /// Confirmation dialog body when deleting multiple selected hosts
    pub hosts_delete_selected_body: &'static str,
    /// Toast after deleting multiple selected hosts
    pub hosts_deleted_many: &'static str,
    /// Keyboard legend inside jump host picker
    pub host_jump_keys: &'static str,
    /// Keyboard legend under the chosen jump hosts while they hold the keyboard;
    /// `{alt}` is the platform's Alt or Option modifier
    pub host_jump_list_keys: &'static str,
    /// The jump host picker has no saved SSH host to offer at all
    pub host_jump_none_saved: &'static str,
    /// Badge shown in split-pane header while a pane fills its tab
    pub pane_zoomed: &'static str,
    /// Tooltip / label to enter cross-session focus mode
    pub focus_mode_enter: &'static str,
    /// Tooltip / label to leave cross-session focus mode
    pub focus_mode_exit: &'static str,
    /// Tooltip on split divider drag band
    pub pane_divider_reset_hint: &'static str,
    /// Tooltip hint on remote desktop zoom bar explaining Shift+scroll panning
    pub desktop_pan_hint: &'static str,
    /// Tooltip on toast dismiss button
    pub toast_dismiss: &'static str,
    /// File browser toolbar button to jump directly to a path
    pub files_go_to_path: &'static str,
    /// Inline form heading for Go to folder
    pub files_go_to_title: &'static str,
    /// Confirm button for Go to folder
    pub files_go_to_action: &'static str,
    /// Action to clear completed and cancelled transfers
    pub transfers_clear_finished: &'static str,
    /// Action to cancel all active transfers in the strip
    pub transfers_cancel_all: &'static str,
    /// Action to retry all failed transfers in the strip
    pub transfers_retry_failed: &'static str,
    /// Batch overwrite choice: keep existing for all conflicts
    pub transfers_overwrite_keep_all: &'static str,
    /// Batch overwrite choice: replace for all conflicts
    pub transfers_overwrite_replace_all: &'static str,
    /// File browser toolbar toggle to show dotfiles
    pub files_show_hidden: &'static str,
    /// File browser toolbar toggle to hide dotfiles
    pub files_hide_hidden: &'static str,
    /// Drag label when dragging multiple marked file entries
    pub files_drag_items: &'static str,
    /// Tooltip on the divider between terminal and docked files rail
    pub files_dock_divider_hint: &'static str,
    /// Warning toast when some dropped paths could not be uploaded
    pub drop_unsupported_items: &'static str,
    /// Error shown when the tunnel's host was deleted
    pub fwd_missing_host: &'static str,
    /// Button in batch run / history output header to copy stdout/stderr
    pub batch_output_copy: &'static str,
    /// Toast after batch output was copied
    pub batch_output_copied: &'static str,
    /// Refusal tooltip when another batch run is already active
    pub batch_run_in_progress_refusal: &'static str,
    /// Batch host filter: all hosts
    pub batch_filter_all: &'static str,
    /// Batch host filter: failed hosts
    pub batch_filter_failed: &'static str,
    /// Batch host filter: waiting for user answer
    pub batch_filter_waiting: &'static str,
    /// Batch host filter: running / connecting
    pub batch_filter_running: &'static str,
    /// Batch host filter: succeeded
    pub batch_filter_done: &'static str,
    /// Batch host filter: pending host-key trust
    pub batch_filter_trust: &'static str,
    /// Quick-jump badge for hosts awaiting host-key trust
    pub batch_pending_trust_jump: &'static str,
    /// Search placeholder in batch library
    pub batch_library_search: &'static str,
    /// Search placeholder in batch history
    pub batch_history_search: &'static str,
    /// Search placeholder in batch run hosts list
    pub batch_run_search: &'static str,
    /// Empty state when batch search/filters match nothing
    pub batch_filtered_empty: &'static str,
    /// Clear active batch search/filters
    pub batch_clear_filters: &'static str,
    /// Expand batch output pane
    pub batch_output_expand: &'static str,
    /// Collapse batch output pane
    pub batch_output_collapse: &'static str,
    /// Insert command from saved snippet in batch step editor
    pub batch_step_from_snippet: &'static str,
    /// Placeholder for shortcut command search box
    pub snippet_search_placeholder: &'static str,
    /// Empty state when shortcut command search matches nothing
    pub snippet_search_empty: &'static str,
    /// Keyboard hint in shortcut command dialog footer
    pub snippet_keys_hint: &'static str,
    /// Placeholder for Quick Connect address field
    pub quick_address_placeholder: &'static str,
    /// Reset button for modified settings
    pub settings_reset_default: &'static str,
    /// Unsaved edits notice on WebDAV sync card
    pub sync_unsaved_changes: &'static str,
    /// Context-menu action to move a single saved record into a group
    pub host_move_to_group: &'static str,
    /// Dialog title when moving a single saved record into a group
    pub hosts_move_single_title: &'static str,
    /// Context-menu action on an SSH host to connect and open the SFTP file browser
    pub host_open_files: &'static str,
    /// Sidebar group menu action to create a new host inside that group
    pub hosts_group_new_host_here: &'static str,
    /// Sidebar group menu action to create a subgroup under that group
    pub hosts_group_new_subgroup: &'static str,
    /// Floating scroll-to-bottom pill label when new output arrived while scrolled back
    pub terminal_jump_bottom_new: &'static str,
    /// Terminal context menu action to open an http(s) URL
    pub terminal_open_link: &'static str,
    /// Terminal context menu action to copy an http(s) URL
    pub terminal_copy_link: &'static str,
    /// Toast when an OSC 8 link with a disallowed scheme was not opened; {scheme}
    pub terminal_link_refused_scheme: &'static str,
    /// Toast when an OSC 8 link target was malformed and not opened
    pub terminal_link_refused_malformed: &'static str,
    /// Toast when an OSC 8 file link named another computer and was not opened; {host}
    pub terminal_link_refused_remote_file: &'static str,
    /// Terminal menu/palette: start logging with the current preferences
    pub terminal_log_start: &'static str,
    /// Terminal menu/palette: browse the local index and recording preferences
    pub terminal_log_history: &'static str,
    /// Terminal menu/palette: stop the running session log
    pub terminal_log_stop: &'static str,
    /// Toast when a session log starts; {name}
    pub terminal_log_started: &'static str,
    /// Toast when a session log stops; {name}
    pub terminal_log_stopped: &'static str,
    /// Toast when writing a session log failed; {name}
    pub terminal_log_failed: &'static str,
    /// Toast when a session log could not be created
    pub terminal_log_start_failed: &'static str,
    /// Toast detail when output was dropped because the disk fell behind; {bytes}
    pub terminal_log_dropped: &'static str,
    /// Badge on a terminal whose output is being logged
    pub terminal_log_indicator: &'static str,
    /// Desktop notification title when a long command succeeded; {session}
    pub notify_command_done: &'static str,
    /// Desktop notification title when a long command failed; {session}, {code}
    pub notify_command_failed: &'static str,
    /// Desktop notification title when a long command ended without an exit code; {session}
    pub notify_command_ended: &'static str,
    /// Stands in for a finished command whose text is unknown
    pub notify_command_unnamed: &'static str,
    /// Desktop notification body for a long command; {command}, {seconds}
    pub notify_command_body: &'static str,
    /// Appended to a notification when earlier ones were held back; {count}
    pub notify_held_back: &'static str,
    /// Settings item: desktop notifications from background terminals
    pub settings_desktop_notify: &'static str,
    /// Hint under the desktop notification settings
    pub settings_desktop_notify_hint: &'static str,
    /// Switch label: programs' OSC 9 / OSC 777 notifications
    pub settings_notify_program: &'static str,
    /// Switch label: long command finished notifications
    pub settings_notify_long: &'static str,
    /// Segment label for the long-command threshold; {seconds}
    pub settings_notify_threshold: &'static str,
    /// Terminal context menu action to clear visible screen and scrollback buffer
    pub terminal_clear_scrollback: &'static str,
    /// Menu action to open the snippets / shortcut commands dialog
    pub terminal_snippets_menu: &'static str,
    /// Searchable alias prefix for snippets in the command palette
    pub snippet_palette_aliases: &'static str,
    /// Session menu action to open global port forwarding rules
    pub session_global_forwards: &'static str,
    /// Prompt shown when closing a host/connection dialog with unsaved edits
    pub host_discard_prompt: &'static str,
    /// Action to remain in the host/connection dialog after attempting to close
    pub host_discard_keep: &'static str,
    /// Action to discard unsaved edits and close the host/connection dialog
    pub host_discard_confirm: &'static str,
    /// Search placeholder in the host dialog's managed key picker
    pub picker_search_keys: &'static str,
    /// Search placeholder in the host/connection dialog's shared credential picker
    pub picker_search_credentials: &'static str,
    /// Empty search result message inside a key/credential picker
    pub picker_no_match: &'static str,
    /// Generic "Clear filter" button label for empty search states
    pub clear_filter: &'static str,
    /// Empty-state top-bar trigger label to open a new terminal session
    pub new_terminal: &'static str,
    /// Tooltip for the terminal-mode top-bar button that returns to Hosts and reveals the rail
    pub workspace_return: &'static str,
}

impl UxStrings {
    /// Every string, for the completeness test.
    #[cfg(test)]
    #[must_use]
    pub fn all(&self) -> Vec<&'static str> {
        vec![
            self.settings_title,
            self.settings_summary,
            self.new_tab,
            self.new_tab_menu,
            self.launcher_placeholder,
            self.launcher_connect,
            self.pane_detach_to_tab,
            self.tab_menu_merge_split_right,
            self.tab_menu_merge_split_down,
            self.host_connect_split_right,
            self.host_connect_split_down,
            self.search,
            self.home_local_section,
            self.home_local_hint,
            self.home_hosts_section,
            self.home_welcome_title,
            self.home_welcome_body,
            self.home_import,
            self.terminals_empty_title,
            self.terminals_empty_body,
            self.settings_appearance,
            self.settings_theme,
            self.settings_theme_hint,
            self.settings_language,
            self.settings_language_hint,
            self.settings_text_size,
            self.settings_text_size_hint,
            self.settings_motion,
            self.settings_motion_hint,
            self.settings_notices,
            self.settings_bell_notice,
            self.settings_highlight,
            self.settings_os_icons,
            self.settings_os_icons_hint,
            self.settings_highlight_hint,
            self.settings_bell_notice_hint,
            self.settings_finished_notice,
            self.settings_finished_notice_hint,
            self.notice_on,
            self.notice_off,
            self.settings_terminal,
            self.settings_font_size,
            self.settings_font_size_hint,
            self.settings_default_shell,
            self.settings_default_shell_hint,
            self.settings_data,
            self.settings_hosts_file,
            self.settings_import_hint,
            self.settings_version,
            self.settings_connection,
            self.settings_connection_policy,
            self.settings_connection_hint,
            self.settings_keepalive_interval,
            self.settings_keepalive_interval_hint,
            self.settings_keepalive_misses,
            self.settings_keepalive_misses_hint,
            self.settings_connect_timeout,
            self.settings_connect_timeout_hint,
            self.connection_summary,
            self.connection_window,
            self.connection_window_off,
            self.connection_window_hint,
            self.connection_defaults_note,
            self.host_connection_title,
            self.host_connection_inherit,
            self.host_connection_off,
            self.host_connection_override,
            self.host_connection_inherits,
            self.host_connection_inherits_off,
            self.host_connection_off_note,
            self.host_connection_override_note,
            self.import_connection,
            self.import_connection_off,
            self.import_connection_partial,
            self.connection_problem_missing,
            self.connection_problem_number,
            self.connection_problem_negative,
            self.connection_problem_interval,
            self.connection_problem_misses,
            self.connection_problem_timeout,
            self.connect_title,
            self.quick_hint,
            self.tool_close,
            self.connect_background,
            self.tool_forwards_title,
            self.tool_forwards_all,
            self.tool_forwards_host,
            self.tool_transfers_title,
            self.tool_transfers_subtitle,
            self.fwd_new,
            self.fwd_edit,
            self.fwd_type,
            self.fwd_kind_local,
            self.fwd_kind_remote,
            self.fwd_kind_dynamic,
            self.fwd_kind_local_hint,
            self.fwd_kind_remote_hint,
            self.fwd_kind_dynamic_hint,
            self.fwd_through,
            self.fwd_host_search,
            self.fwd_host_no_match,
            self.fwd_host_choose,
            self.fwd_listen_local,
            self.fwd_listen_remote,
            self.fwd_target_remote,
            self.fwd_target_local,
            self.fwd_preview_local,
            self.fwd_preview_remote,
            self.fwd_preview_dynamic,
            self.fwd_empty_title,
            self.fwd_empty_body,
            self.fwd_no_hosts,
            self.fwd_cancel,
            self.fwd_label,
            self.fwd_label_placeholder,
            self.fwd_save_and_start,
            self.fwd_search_placeholder,
            self.fwd_filter_all,
            self.fwd_filter_active,
            self.fwd_filter_inactive,
            self.fwd_filter_failed,
            self.fwd_filter_all_hosts,
            self.fwd_filtered_empty_title,
            self.fwd_filtered_empty_body,
            self.fwd_clear_filters,
            self.fwd_start_all,
            self.fwd_stop_all,
            self.fwd_restart_dropped,
            self.fwd_action_failed,
            self.fwd_delete_title,
            self.fwd_delete_action,
            self.fwd_delete_body,
            self.fwd_delete_running,
            self.fwd_delete_saved,
            self.fwd_delete_unsaved,
            self.fwd_delete_unsaved_idle,
            self.fwd_here,
            self.fwd_there,
            self.fwd_failure_in_use,
            self.fwd_failure_denied,
            self.fwd_failure_server,
            self.fwd_failure_target,
            self.fwd_more,
            self.files_name,
            self.files_size,
            self.files_modified,
            self.files_this_computer,
            self.session_forwards,
            self.custom_shell_title,
            self.drop_upload_failed,
            self.drop_uploading,
            self.toast_uploaded,
            self.toast_downloaded,
            self.toast_path_copied,
            self.files_open,
            self.files_copy_path,
            self.files_mark_row,
            self.files_unmark_row,
            self.drop_uploading_files,
            self.settings_scheme,
            self.settings_scheme_hint,
            self.settings_scheme_app,
            self.settings_terminal_group_appearance,
            self.settings_terminal_group_typography,
            self.settings_terminal_group_cursor_buffer,
            self.settings_terminal_group_behavior,
            self.settings_terminal_group_history_logs,
            self.settings_session_logs,
            self.settings_session_logs_hint,
            self.settings_session_logs_folder,
            self.settings_session_logs_format,
            self.settings_session_logs_open,
            self.settings_terminal_preview_label,
            self.settings_terminal_scheme_base,
            self.settings_terminal_scheme_themes,
            self.settings_terminal_font_primary_label,
            self.settings_terminal_font_presets_label,
            self.settings_terminal_cursor_shape_label,
            self.settings_terminal_scrollback_unit,
            self.settings_terminal_font,
            self.settings_terminal_font_hint,
            self.settings_terminal_cjk_font_label,
            self.settings_terminal_font_missing,
            self.settings_terminal_cjk_missing,
            self.settings_terminal_font_clear,
            self.settings_group_general,
            self.settings_group_connections,
            self.settings_group_ai_mcp,
            self.settings_group_system,
            self.settings_monitor,
            self.settings_ai_assistant,
            self.settings_mcp_server,
            self.settings_ext_mcp,
            self.settings_sub_appearance,
            self.settings_sub_terminal,
            self.settings_sub_connection,
            self.settings_sub_monitor,
            self.settings_sub_workspace,
            self.settings_sub_mcp_server,
            self.settings_sub_ext_mcp,
            self.settings_sub_keys,
            self.settings_sub_notices,
            self.settings_sub_security,
            self.settings_sub_data,
            self.settings_sub_sync,
            self.settings_sub_about,
            self.settings_font_system_default,
            self.settings_font_system_default_named,
            self.settings_font_cjk_auto,
            self.settings_font_search_placeholder,
            self.settings_font_group_recommended,
            self.settings_font_group_cjk,
            self.settings_font_group_other,
            self.settings_font_use_custom,
            self.settings_font_custom_badge,
            self.settings_font_installed_badge,
            self.settings_font_not_installed_badge,
            self.settings_font_count,
            self.settings_font_empty_hint,
            self.settings_font_picker_keys,
            self.settings_font_ligatures_on_badge,
            self.settings_connection_group_security,
            self.settings_connection_group_keepalive,
            self.settings_auto_reconnect,
            self.settings_auto_reconnect_hint,
            self.settings_auto_reconnect_attempts,
            self.settings_auto_reconnect_attempts_hint,
            self.settings_auto_reconnect_delay,
            self.settings_auto_reconnect_delay_hint,
            self.settings_line_height,
            self.settings_line_height_hint,
            self.settings_cursor,
            self.settings_cursor_hint,
            self.settings_cursor_block,
            self.settings_cursor_beam,
            self.settings_cursor_underline,
            self.settings_cursor_blink,
            self.settings_scrollback,
            self.settings_scrollback_hint,
            self.settings_clipboard,
            self.settings_clipboard_hint,
            self.settings_copy_on_select,
            self.settings_terminal_ligatures,
            self.settings_terminal_ligatures_hint,
            self.settings_right_click_label,
            self.settings_right_click_menu,
            self.settings_right_click_paste,
            self.custom_shell_body,
            self.custom_shell_run,
            self.settings_keys,
            self.settings_keys_hint,
            self.settings_nav_hint,
            self.keys_change,
            self.keys_unbind,
            self.keys_reset,
            self.keys_reset_all,
            self.keys_unbound,
            self.keys_changed,
            self.keys_default,
            self.keys_capture_title,
            self.keys_capture_hint,
            self.keys_capture_cancel,
            self.keys_no_match,
            self.keys_custom_summary,
            self.keys_problem_hint,
            self.keys_save_failed,
            self.keys_save_failed_next,
            self.keys_scope_label,
            self.keys_scope_all,
            self.keys_conflict_next,
            self.keys_shell_conflict_warning,
            self.snippet_manage_title,
            self.snippet_manage_hint,
            self.snippet_storage_note,
            self.snippet_new,
            self.snippet_edit_title,
            self.snippet_field_name,
            self.snippet_field_body,
            self.snippet_name_placeholder,
            self.snippet_body_placeholder,
            self.snippet_editor_keys,
            self.snippet_save,
            self.snippet_insert,
            self.snippet_run,
            self.snippet_fill_hint,
            self.snippet_run_hint,
            self.snippet_copy,
            self.snippet_copy_hint,
            self.snippet_edit,
            self.snippet_delete,
            self.snippet_delete_title,
            self.snippet_delete_body,
            self.snippet_delete_yes,
            self.snippet_delete_no,
            self.snippet_empty_title,
            self.snippet_empty_body,
            self.snippet_no_terminal,
            self.snippet_no_terminal_body,
            self.snippet_terminal_ended,
            self.snippet_terminal_ended_body,
            self.snippet_inserted,
            self.snippet_sent,
            self.snippet_waiting,
            self.snippet_waiting_body,
            self.snippet_saved,
            self.snippet_deleted,
            self.snippet_unreadable_title,
            self.snippet_unreadable_body,
            self.snippet_save_failed_detail,
            self.snippet_line_count,
            self.snippet_count,
            self.snippet_manage_action,
            self.snippet_new_action,
            self.snippet_insert_action,
            self.snippet_run_action,
            self.snippet_problem_name_empty,
            self.snippet_problem_name_long,
            self.snippet_problem_body_empty,
            self.snippet_problem_body_long,
            self.snippet_problem_unknown,
            self.hosts_groups_title,
            self.hosts_connect_hint,
            self.host_example_group,
            self.copy_click_hint,
            self.toast_copied,
            self.connect_step_dial,
            self.connect_step_identity,
            self.connect_step_login,
            self.connect_step_terminal,
            self.paste_trailing_break,
            self.paste_trim_break,
            self.paste_edit_hint,
            self.paste_editing_hint,
            self.identity_stored,
            self.identity_presented,
            self.identity_replace,
            self.auth_auto,
            self.auth_auto_hint,
            self.host_name_optional,
            self.host_group_optional,
            self.host_password_optional,
            self.host_user_optional,
            self.host_key_has_passphrase,
            self.host_group_route,
            self.host_group_transfer,
            self.host_group_options,
            self.host_jump_search,
            self.host_jump_none_left,
            self.host_jump_no_match,
            self.hosts_group_new,
            self.hosts_group_rename,
            self.hosts_group_move,
            self.hosts_group_delete,
            self.import_search_placeholder,
            self.import_count,
            self.import_row_limit,
            self.hosts_group_name_label,
            self.hosts_group_name_required,
            self.hosts_group_destination_hint,
            self.hosts_group_create_action,
            self.hosts_group_rename_action,
            self.hosts_move_ungrouped_action,
            self.hosts_move_none_row,
            self.hosts_move_title,
            self.hosts_group_move_action,
            self.hosts_group_delete_action,
            self.hosts_group_delete_body,
            self.hosts_group_created,
            self.hosts_group_renamed,
            self.hosts_group_deleted,
            self.hosts_moved,
            self.hosts_status_label,
            self.hosts_status_any,
            self.hosts_status_connected,
            self.hosts_status_recent,
            self.hosts_status_never,
            self.hosts_protocol_label,
            self.hosts_protocol_all,
            self.hosts_group_search_placeholder,
            self.hosts_group_no_match,
            self.hosts_group_search_clear,
            self.hosts_selection_ssh_only,
            self.hosts_group_picker_create,
            self.validation_port_not_number,
            self.validation_port_range,
            self.validation_address_port_conflict,
            self.validation_baud_not_number,
            self.validation_baud_range,
            self.validation_data_bits_not_number,
            self.validation_data_bits_range,
            self.validation_serial_framing,
            self.validation_address_empty,
            self.validation_address_whitespace,
            self.validation_user_empty,
            self.validation_user_whitespace,
            self.validation_name_empty,
            self.validation_device_empty,
            self.validation_control_char,
            self.validation_group_invalid,
            self.hosts_scope_current,
            self.hosts_scope_all,
            self.hosts_selection_count,
            self.hosts_select_scope,
            self.hosts_select_none,
            self.hosts_select_start,
            self.hosts_filter_clear,
            self.hosts_no_match_hint,
            self.hosts_group_empty,
            self.hosts_batch_open,
            self.hosts_batch_open_hint,
            self.batch_title,
            self.batch_preview_subtitle,
            self.batch_targets_section,
            self.batch_targets_count,
            self.batch_scope_label,
            self.batch_targets_refused,
            self.batch_targets_more,
            self.batch_steps_section,
            self.batch_step_add,
            self.batch_step_remove,
            self.batch_step_placeholder,
            self.batch_concurrency,
            self.batch_concurrency_hint,
            self.batch_failure,
            self.batch_failure_skip,
            self.batch_failure_stop,
            self.batch_name,
            self.batch_name_placeholder,
            self.batch_confirm,
            self.batch_cancel,
            self.batch_close,
            self.batch_run_running,
            self.batch_run_paused,
            self.batch_run_cancelling,
            self.batch_run_cancelled,
            self.batch_run_completed,
            self.batch_run_failed,
            self.batch_run_interrupted,
            self.batch_run_progress,
            self.batch_run_pause,
            self.batch_run_resume,
            self.batch_run_cancel,
            self.batch_run_retry,
            self.batch_run_output,
            self.batch_run_output_empty,
            self.batch_run_output_dropped,
            self.batch_run_timeline,
            self.batch_run_step,
            self.batch_no_rollback,
            self.batch_retry_note,
            self.batch_trust_question,
            self.batch_trust_accept,
            self.batch_trust_decline,
            self.batch_proxy_question,
            self.batch_count_steps,
            self.batch_exit,
            self.batch_from_step,
            self.batch_no_targets,
            self.batch_reason_no_credential,
            self.batch_reason_missing_host,
            self.batch_save_failed,
            self.batch_log_failed,
            self.batch_switch_library,
            self.batch_switch_run,
            self.batch_switch_history,
            self.batch_switch_editor,
            self.batch_center_open,
            self.batch_center_open_hint,
            self.batch_library_title,
            self.batch_library_empty_title,
            self.batch_library_empty_body,
            self.batch_library_new,
            self.batch_library_edit,
            self.batch_library_delete,
            self.batch_library_delete_ask,
            self.batch_library_delete_yes,
            self.batch_library_delete_no,
            self.batch_library_deleted,
            self.batch_library_row_meta,
            self.batch_library_more,
            self.batch_untitled,
            self.batch_saved,
            self.batch_save_draft,
            self.batch_step_up,
            self.batch_step_down,
            self.batch_history_title,
            self.batch_history_subtitle,
            self.batch_history_empty,
            self.batch_history_filter,
            self.batch_history_filter_any,
            self.batch_history_omitted,
            self.batch_history_damaged,
            self.batch_history_open,
            self.batch_history_back,
            self.batch_history_no_host,
            self.batch_history_when,
            self.batch_history_hosts,
            self.batch_history_output_unread,
            self.batch_history_output_unread_reason,
            self.batch_history_incomplete_log,
            self.batch_diagnostics_copy,
            self.batch_diagnostics_copied,
            self.batch_run_background,
            self.batch_run_background_hint,
            self.batch_indicator_running,
            self.batch_indicator_failed,
            self.batch_run_save_failed,
            self.batch_retry_confirm,
            self.batch_step_pending,
            self.batch_step_running,
            self.batch_step_succeeded,
            self.batch_step_failed,
            self.batch_step_skipped,
            self.batch_step_cancelled,
            self.batch_step_already_done,
            self.batch_step_interrupted,
            self.batch_host_queued,
            self.batch_host_connecting,
            self.batch_host_running,
            self.batch_host_waiting,
            self.batch_host_succeeded,
            self.batch_host_failed,
            self.batch_host_cancelled,
            self.batch_host_skipped,
            self.batch_host_interrupted,
            self.field_clear,
            self.terminal_jump_bottom,
            self.terminal_jump_bottom_short,
            self.terminal_select_all,
            self.terminal_font_reset,
            self.host_copy_target,
            self.home_quick_placeholder,
            self.home_quick_temporary,
            self.home_quick_temporary_hint,
            self.home_quick_enter,
            self.home_enter_first_hint,
            self.home_more_ways,
            self.home_more_import_hint,
            self.home_more_restore_hint,
            self.home_more_quick,
            self.home_more_quick_hint,
            self.home_layout_grid,
            self.home_layout_list,
            self.home_local_button,
            self.home_serial_section,
            self.home_serial_new,
            self.home_favorites_section,
            self.home_card_more,
            self.home_sort_label,
            self.home_sort_saved,
            self.home_sort_name,
            self.home_sort_recent,
            self.home_filter,
            self.home_sidebar_collapse,
            self.home_sidebar_expand,
            self.home_favorites_empty,
            self.home_favorites_empty_hint,
            self.favorite_add,
            self.favorite_remove,
            self.favorite_add_named,
            self.favorite_remove_named,
            self.favorite_added,
            self.favorite_removed,
            self.terminal_more,
            self.session_connecting_card_hint,
            self.banner_reconnecting,
            self.banner_cancel,
            self.banner_dismiss,
            self.banner_diagnostic,
            self.banner_copy_diagnostic,
            self.palette_host_jumps,
            self.palette_host_jumps_one,
            self.palette_host_proxy_command,
            self.hosts_group_empty_body,
            self.hosts_delete_selected,
            self.hosts_delete_selected_title,
            self.hosts_delete_selected_body,
            self.hosts_deleted_many,
            self.host_jump_keys,
            self.host_jump_list_keys,
            self.host_jump_none_saved,
            self.pane_zoomed,
            self.focus_mode_enter,
            self.focus_mode_exit,
            self.pane_divider_reset_hint,
            self.desktop_pan_hint,
            self.toast_dismiss,
            self.files_go_to_path,
            self.files_go_to_title,
            self.files_go_to_action,
            self.transfers_clear_finished,
            self.transfers_cancel_all,
            self.transfers_retry_failed,
            self.transfers_overwrite_keep_all,
            self.transfers_overwrite_replace_all,
            self.files_show_hidden,
            self.files_hide_hidden,
            self.files_drag_items,
            self.files_dock_divider_hint,
            self.drop_unsupported_items,
            self.fwd_missing_host,
            self.batch_output_copy,
            self.batch_output_copied,
            self.batch_run_in_progress_refusal,
            self.batch_filter_all,
            self.batch_filter_failed,
            self.batch_filter_waiting,
            self.batch_filter_running,
            self.batch_filter_done,
            self.batch_filter_trust,
            self.batch_pending_trust_jump,
            self.batch_library_search,
            self.batch_history_search,
            self.batch_run_search,
            self.batch_filtered_empty,
            self.batch_clear_filters,
            self.batch_output_expand,
            self.batch_output_collapse,
            self.batch_step_from_snippet,
            self.snippet_search_placeholder,
            self.snippet_search_empty,
            self.snippet_keys_hint,
            self.quick_address_placeholder,
            self.settings_reset_default,
            self.sync_unsaved_changes,
            self.host_move_to_group,
            self.hosts_move_single_title,
            self.host_open_files,
            self.hosts_group_new_host_here,
            self.hosts_group_new_subgroup,
            self.terminal_jump_bottom_new,
            self.terminal_open_link,
            self.terminal_copy_link,
            self.terminal_link_refused_scheme,
            self.terminal_link_refused_malformed,
            self.terminal_link_refused_remote_file,
            self.terminal_log_start,
            self.terminal_log_history,
            self.terminal_log_stop,
            self.terminal_log_started,
            self.terminal_log_stopped,
            self.terminal_log_failed,
            self.terminal_log_start_failed,
            self.terminal_log_dropped,
            self.terminal_log_indicator,
            self.notify_command_done,
            self.notify_command_failed,
            self.notify_command_ended,
            self.notify_command_unnamed,
            self.notify_command_body,
            self.notify_held_back,
            self.settings_desktop_notify,
            self.settings_desktop_notify_hint,
            self.settings_notify_program,
            self.settings_notify_long,
            self.settings_notify_threshold,
            self.terminal_clear_scrollback,
            self.terminal_snippets_menu,
            self.snippet_palette_aliases,
            self.session_global_forwards,
            self.host_discard_prompt,
            self.host_discard_keep,
            self.host_discard_confirm,
            self.picker_search_keys,
            self.picker_search_credentials,
            self.picker_no_match,
            self.clear_filter,
            self.new_terminal,
            self.workspace_return,
        ]
    }
}

/// English.
pub static ENGLISH_UX: UxStrings = UxStrings {
    settings_title: "Settings",
    settings_summary: "Appearance, terminal, shortcuts and data",
    new_tab: "New tab",
    new_tab_menu: "New tab: a shell or a host",
    launcher_placeholder: "Search shells and hosts, or type user@host:port",
    launcher_connect: "Connect to {target}",
    pane_detach_to_tab: "Detach pane to tab",
    tab_menu_merge_split_right: "Merge into active tab (Split right)",
    tab_menu_merge_split_down: "Merge into active tab (Split down)",
    host_connect_split_right: "Connect in split right",
    host_connect_split_down: "Connect in split down",
    search: "Search hosts and commands",
    topbar_commands: "Commands",
    home_local_section: "This computer",
    home_local_hint: "Opens in a new tab",
    home_hosts_section: "Servers",
    home_welcome_title: "Add your first host",
    home_welcome_body: "Save SSH, remote desktop and serial connections here. For a one-time session, choose Quick connect.",
    home_import: "Import from SSH config",
    terminals_empty_title: "No terminal is open",
    terminals_empty_body: "Open a shell on this computer or connect to a server from Hosts.",
    settings_appearance: "Appearance",
    settings_theme: "Theme",
    settings_theme_hint: "Follow the system, or stay light or dark",
    settings_language: "Language",
    settings_language_hint: "Applies at once, including inside terminals",
    settings_text_size: "Interface text size",
    settings_text_size_hint: "Scales every label, button and list",
    settings_motion: "Motion",
    settings_motion_hint: "Reduced skips short fades; the system's reduce-motion setting does too",
    settings_notices: "Background notices",
    settings_bell_notice: "Bell",
    settings_highlight: "Highlight output",
    settings_os_icons: "Operating system icons",
    settings_os_icons_hint: "Shows the system a host runs on its tile, read from the server when you connect; turned off, the tiles show letters and servers are not asked",
    settings_highlight_hint: "Colours IP/MAC addresses, links, paths, timestamps, UUIDs/hashes, HTTP statuses, metrics and log levels (error, warning, ok) in plain output; a program's own colours and full-screen programs are left as they are",
    settings_bell_notice_hint: "Marks the tab of a shell that rang while you were elsewhere; the bell byte still reaches the program",
    settings_finished_notice: "Command ended",
    settings_finished_notice_hint: "Marks the tab only when the shell itself reports the end; a shell without integration never marks one",
    notice_on: "On",
    notice_off: "Off",
    settings_terminal: "Terminal",
    settings_font_size: "Font size",
    settings_font_size_hint: "Used by new terminals and the open ones",
    settings_default_shell: "Default shell",
    settings_default_shell_hint: "What the + button opens",
    settings_data: "Data",
    settings_hosts_file: "Saved hosts",
    settings_import_hint: "Adds hosts from ~/.ssh/config after a preview",
    settings_version: "Version",
    settings_connection: "Connection",
    settings_connection_policy: "Keepalive and timeout",
    settings_connection_hint: "Every host is dialled with these numbers unless it sets its own. \
Nothing here is applied to a connection that is already open.",
    settings_keepalive_interval: "Keepalive interval",
    settings_keepalive_interval_hint: "A connection silent for this long sends one probe",
    settings_keepalive_misses: "Unanswered probes",
    settings_keepalive_misses_hint: "How many probes may go unanswered before the connection is \
dropped",
    settings_connect_timeout: "Connect timeout",
    settings_connect_timeout_hint: "How long reaching the host may take, DNS and authentication \
included",
    connection_summary: "A probe every {interval} s, dropped after {misses} unanswered, connect timeout {timeout} s",
    connection_window: "{seconds} s without a reply before the connection is treated as lost",
    connection_window_off: "Keepalive is off: Shellune will not notice a link that went silent",
    connection_window_hint: "Disconnect after the configured number of consecutive unanswered probes.",
    connection_defaults_note: "Hosts that do not override these numbers are dialled with them. An interval of 0 turns keepalive off.",
    host_connection_title: "Keepalive",
    host_connection_inherit: "Inherit",
    host_connection_off: "Off",
    host_connection_override: "Override",
    host_connection_inherits: "Inherits the global default: {summary}",
    host_connection_inherits_off: "Inherits the global default, where keepalive is off for every host and a connection is given up after {timeout}s without a reply.",
    host_connection_off_note: "No keepalive probe is sent for this host, so a link that goes silent is not noticed. The connect timeout still follows the global default.",
    host_connection_override_note: "These numbers apply to this host only; the global default is unchanged.",
    import_connection: "Keepalive: a probe every {interval} s, dropped after {misses} unanswered",
    import_connection_off: "Keepalive: the file turns it off for this host",
    import_connection_partial: "Keepalive: the file sets only part of it, the rest follows the global default",
    connection_problem_missing: "Type a whole number; a keepalive interval of 0 turns the probe off",
    connection_problem_number: "{text} is not a whole number",
    connection_problem_negative: "{text} is below zero; use 0 to turn keepalive off",
    connection_problem_interval: "{value} s is above the {max} s Shellune keeps; 0 turns keepalive off",
    connection_problem_misses: "{value} unanswered probes is outside 1-{max}; 0 would never notice a dead link",
    connection_problem_timeout: "{value} s is outside 1-{max} for the connect timeout",
    connect_title: "Connect to",
    quick_hint: "Save as a host after connecting.",
    tool_close: "Close",
    connect_background: "Continue in background",
    tool_forwards_title: "Port forwarding",
    tool_forwards_all: "Every saved tunnel",
    tool_forwards_host: "Tunnels through",
    tool_transfers_title: "Transfers",
    tool_transfers_subtitle: "Uploads and downloads of every connection",
    fwd_new: "New tunnel",
    fwd_edit: "Edit tunnel",
    fwd_type: "Type",
    fwd_kind_local: "Local",
    fwd_kind_remote: "Remote",
    fwd_kind_dynamic: "SOCKS proxy",
    fwd_kind_local_hint: "Reach a service the server can see (a database, an admin page) from this computer.",
    fwd_kind_remote_hint: "Let the server reach a service running on this computer.",
    fwd_kind_dynamic_hint: "Send apps through the server: set their SOCKS proxy to the local port.",
    fwd_through: "Through host",
    fwd_host_search: "Search names, addresses, users or ports",
    fwd_host_no_match: "No saved host matches this search.",
    fwd_host_choose: "Choose a host",
    fwd_listen_local: "On this computer",
    fwd_listen_remote: "On the server",
    fwd_target_remote: "Destination, as the server sees it",
    fwd_target_local: "Destination on this computer",
    fwd_preview_local: "Opening {listen} on this computer reaches {target} through {host}.",
    fwd_preview_remote: "Opening {listen} on {host} reaches {target} on this computer.",
    fwd_preview_dynamic: "Apps whose SOCKS proxy is {listen} go out through {host}.",
    fwd_empty_title: "No port forwarding yet",
    fwd_empty_body: "A tunnel carries one port through an SSH host, so a service on one side can be used from the other.",
    fwd_no_hosts: "Save a host first: every tunnel runs through an SSH host.",
    fwd_cancel: "Cancel",
    fwd_label: "Label (optional)",
    fwd_label_placeholder: "e.g. Prod Postgres",
    fwd_save_and_start: "Save & start",
    fwd_search_placeholder: "Search tunnels by label, host or port\u{2026}",
    fwd_filter_all: "All",
    fwd_filter_active: "Active",
    fwd_filter_inactive: "Inactive",
    fwd_filter_failed: "Failed",
    fwd_filter_all_hosts: "All hosts",
    fwd_filtered_empty_title: "No matching tunnels",
    fwd_filtered_empty_body: "Try another keyword or clear the active filters.",
    fwd_clear_filters: "Clear filters",
    fwd_start_all: "Start all",
    fwd_stop_all: "Stop all",
    fwd_restart_dropped: "Restart dropped ({count})",
    fwd_action_failed: "Action failed: {reason}",
    fwd_delete_title: "Delete this tunnel?",
    fwd_delete_action: "Delete rule",
    fwd_delete_body: "This will delete {rule}. {running}",
    fwd_delete_running: "The tunnel will stop and its connections will close.",
    fwd_delete_saved: "The tunnel is currently inactive.",
    fwd_delete_unsaved: "The tunnel was not deleted and keeps running. {reason}",
    fwd_delete_unsaved_idle: "The rule was not deleted. {reason}",
    fwd_here: "This computer",
    fwd_there: "Server",
    fwd_failure_in_use: "Port {port} on {host} is already in use by another program. The tunnel was not started; pick another port, or stop what holds this one.",
    fwd_failure_denied: "This account may not listen on {host}:{port}. The tunnel was not started.",
    fwd_failure_server: "The server refused this tunnel: {detail}",
    fwd_failure_target: "Nothing accepted a connection at {host}:{port}: {detail}",
    fwd_more: "Duplicate",
    files_name: "Name",
    files_size: "Size",
    files_modified: "Modified",
    files_this_computer: "This computer",
    session_forwards: "Ports",
    custom_shell_title: "Open a program",
    drop_upload_failed: "Could not upload to the server:",
    drop_uploading: "Uploading {count} file(s); the path is typed at the prompt",
    toast_uploaded: "Uploaded",
    toast_downloaded: "Downloaded",
    toast_path_copied: "Path copied",
    files_open: "Open",
    files_copy_path: "Copy path",
    files_mark_row: "Add this row to the selection",
    files_unmark_row: "Take this row out of the selection",
    drop_uploading_files: "Uploading {count} file(s)",
    settings_scheme: "Terminal colours",
    settings_scheme_hint: "Many command-line programs are made for a dark terminal. Text too close to its background is always made legible.",
    settings_scheme_app: "Match app",
    settings_terminal_group_appearance: "Appearance & palette",
    settings_terminal_group_typography: "Typography",
    settings_terminal_group_cursor_buffer: "Cursor & scrollback",
    settings_terminal_group_behavior: "Interaction & shell",
    settings_terminal_group_history_logs: "History, completion & session logs",
    settings_session_logs: "Session logs",
    settings_session_logs_hint: "Default recording format and storage folder for terminal session logs.",
    settings_session_logs_folder: "Storage folder",
    settings_session_logs_format: "Recording format",
    settings_session_logs_open: "Open Session Logs",
    settings_terminal_preview_label: "Live preview",
    settings_terminal_scheme_base: "System & basic",
    settings_terminal_scheme_themes: "Built-in themes",
    settings_terminal_font_primary_label: "Primary monospace",
    settings_terminal_font_presets_label: "Quick presets",
    settings_terminal_cursor_shape_label: "Cursor shape",
    settings_terminal_scrollback_unit: "lines",
    settings_terminal_font: "Terminal font",
    settings_terminal_font_hint: "Custom monospace or Nerd Font family with optional CJK fallback. Missing fonts fall back safely to the system default.",
    settings_terminal_cjk_font_label: "CJK fallback",
    settings_terminal_font_missing: "Font \"{font}\" is not installed on this computer; using {fallback}.",
    settings_terminal_cjk_missing: "CJK fallback font \"{font}\" is not installed on this computer.",
    settings_terminal_font_clear: "Reset to default",
    settings_group_general: "General",
    settings_group_connections: "Connections",
    settings_group_ai_mcp: "AI & MCP",
    settings_group_system: "System",
    settings_monitor: "System monitor",
    settings_ai_assistant: "AI Assistant",
    settings_mcp_server: "Local MCP Server",
    settings_ext_mcp: "External MCP servers",
    settings_sub_appearance: "Theme presets, light/dark mode, language, density, text size, and motion.",
    settings_sub_terminal: "Colors, fonts, cursor, highlights, history, completion, and session logs.",
    settings_sub_connection: "SSH security profile, automatic reconnect, keepalive defaults, and global triggers.",
    settings_sub_monitor: "Choose monitor tabs, polling interval, and bottom-bar telemetry pill.",
    settings_sub_workspace: "Models, tool permissions, rules, terminal linkage, and Runbook toggles.",
    settings_sub_mcp_server: "Expose Shellune terminals and SFTP locally to external AI IDEs.",
    settings_sub_ext_mcp: "Connect third-party stdio or Streamable HTTP MCP servers to built-in AI.",
    settings_sub_keys: "Unbind a shortcut to let terminal programs receive the combination.",
    settings_sub_notices: "Background tab indicators and desktop alerts for bells and long commands.",
    settings_sub_security: "Vault keys and passwords, SSH host trust, and lock policy.",
    settings_sub_data: "Hosts storage location, SSH config import, and encrypted backups.",
    settings_sub_sync: "Keep hosts, snippets, notes, and preferences synced over WebDAV.",
    settings_sub_about: "Application version, release channel, and automatic updates.",
    settings_font_system_default: "System default",
    settings_font_system_default_named: "System default ({font})",
    settings_font_cjk_auto: "Automatic system fallback",
    settings_font_search_placeholder: "Search installed fonts or type a custom name\u{2026}",
    settings_font_group_recommended: "Recommended monospace & Nerd Fonts",
    settings_font_group_cjk: "Installed CJK fonts",
    settings_font_group_other: "Other installed fonts",
    settings_font_use_custom: "Use custom font \"{font}\"",
    settings_font_custom_badge: "Custom",
    settings_font_installed_badge: "Installed",
    settings_font_not_installed_badge: "Not installed",
    settings_font_count: "{count} installed",
    settings_font_empty_hint: "Type any font family name above and press Enter to apply it.",
    settings_font_picker_keys: "↑↓ select · Enter apply · Esc close",
    settings_font_ligatures_on_badge: "Ligatures on",
    settings_connection_group_security: "Security & reconnect",
    settings_connection_group_keepalive: "Keepalive & timeouts",
    settings_auto_reconnect: "Automatic reconnect",
    settings_auto_reconnect_hint: "Reconnects dropped SSH sessions with exponential backoff; never loops on host key change, auth rejection, locked vault, or manual disconnect.",
    settings_auto_reconnect_attempts: "Max reconnect attempts",
    settings_auto_reconnect_attempts_hint: "Stops retrying after this many consecutive failed attempts.",
    settings_auto_reconnect_delay: "Initial backoff delay",
    settings_auto_reconnect_delay_hint: "Doubles on each consecutive retry up to the maximum backoff cap.",
    settings_line_height: "Line height",
    settings_line_height_hint: "Row spacing relative to font size (1.00–1.80, default 1.25).",
    settings_cursor: "Cursor",
    settings_cursor_hint: "Default cursor shape and blinking behaviour when the running program has not set its own.",
    settings_cursor_block: "Block",
    settings_cursor_beam: "Beam",
    settings_cursor_underline: "Underline",
    settings_cursor_blink: "Blink cursor",
    settings_scrollback: "Scrollback buffer",
    settings_scrollback_hint: "Lines of output kept above the screen (1,000–100,000). Changing this keeps the visible screen intact.",
    settings_clipboard: "Selection & right-click",
    settings_clipboard_hint: "Control whether mouse selection copies automatically and what right-clicking in the terminal does.",
    settings_copy_on_select: "Copy on select",
    settings_terminal_ligatures: "Font ligatures",
    settings_terminal_ligatures_hint: "Draw sequences such as -> != => as one glyph when the font has them. Cursor, selection and search still work cell by cell.",
    settings_right_click_label: "Right-click",
    settings_right_click_menu: "Context menu",
    settings_right_click_paste: "Paste",
    custom_shell_body: "Any program on this computer that runs in a terminal, by name or full path. It opens in a new tab.",
    custom_shell_run: "Open",
    settings_keys: "Keyboard shortcuts",
    settings_keys_hint: "↑↓ Select action   ←→ Choose control   Enter Apply   Esc Categories",
    settings_nav_hint: "↑↓ choose a category, ←→ choose a setting, Enter opens it, Esc returns to the page.",
    keys_change: "Change",
    keys_unbind: "Unbind",
    keys_reset: "Restore",
    keys_reset_all: "Restore every shortcut",
    keys_unbound: "Unbound",
    keys_changed: "Changed",
    keys_default: "Default",
    keys_capture_title: "Press the new shortcut",
    keys_capture_hint: "Esc cancels. The combination needs Ctrl, Alt or ⌘ so the terminal keeps its own keys.",
    keys_capture_cancel: "Cancel",
    keys_no_match: "No action matches that search",
    keys_custom_summary: "{} changed",
    keys_problem_hint: "Some saved shortcuts could not be applied and were skipped; valid custom shortcuts were kept.",
    keys_save_failed: "This shortcut works for now but could not be written to the preferences file.",
    keys_save_failed_next: "The next change tries again; a restart shows what was saved.",
    keys_scope_label: "Scope",
    keys_scope_all: "Every scope",
    keys_conflict_next: "The conflicting assignments were skipped. Select an action below to change its shortcut.",
    keys_shell_conflict_warning: "{key} may intercept shell word or line navigation inside terminals.",
    snippet_manage_title: "Shortcut commands",
    snippet_manage_hint: "Browsing and editing change nothing on screen. Fill in writes the command and runs nothing; Run writes it and submits it once, after a confirmation.",
    snippet_storage_note: "Saved as plain text in snippets.json on this computer. Keep passwords, keys and tokens out of shortcut commands.",
    snippet_new: "New shortcut command",
    snippet_edit_title: "Edit shortcut command",
    snippet_field_name: "Name",
    snippet_field_body: "Command",
    snippet_name_placeholder: "Deploy the service",
    snippet_body_placeholder: "make deploy && obsctl status",
    snippet_editor_keys: "Enter for a new line  ·  {save_key} to save",
    snippet_save: "Save command",
    snippet_insert: "Fill in",
    snippet_run: "Run",
    snippet_fill_hint: "Writes the command into the terminal and runs nothing",
    snippet_run_hint: "Writes the command and submits it once, after a confirmation",
    snippet_copy: "Copy command",
    snippet_copy_hint: "Copy the command to the clipboard",
    snippet_edit: "Edit",
    snippet_delete: "Delete",
    snippet_delete_title: "Delete this shortcut command?",
    snippet_delete_body: "“{name}” is removed from this computer. Nothing already in a terminal changes.",
    snippet_delete_yes: "Delete it",
    snippet_delete_no: "Keep it",
    snippet_empty_title: "No shortcut commands yet",
    snippet_empty_body: "Save a command you run often, then insert it from the command palette.",
    snippet_no_terminal: "Open a terminal first",
    snippet_no_terminal_body: "Inserting and running need an active terminal. Open a local shell or connect a server, then choose the command again.",
    snippet_terminal_ended: "This terminal has no shell running",
    snippet_terminal_ended_body: "Nothing was written. Start a shell in this tab, or open another terminal, then choose the command again.",
    snippet_inserted: "Filled in; nothing was run",
    snippet_sent: "Command sent to the terminal",
    snippet_waiting: "Waiting in the paste dialog",
    snippet_waiting_body: "Nothing is written yet. Confirm it in the dialog; choosing “{cancel}” or pressing Esc writes nothing.",
    snippet_saved: "Shortcut command saved",
    snippet_deleted: "Shortcut command deleted",
    snippet_unreadable_title: "The saved commands could not be read",
    snippet_unreadable_body: "Repair {path}, then retry. Your original file is unchanged.",
    snippet_save_failed_detail: "Nothing was saved: {reason}",
    snippet_line_count: "{count} lines",
    snippet_count: "{count} saved",
    snippet_manage_action: "Shortcut commands…",
    snippet_new_action: "New shortcut command…",
    snippet_insert_action: "Fill in “{name}”",
    snippet_run_action: "Run “{name}”",
    snippet_problem_name_empty: "A shortcut command needs a name.",
    snippet_problem_name_long: "The name is limited to {max} characters.",
    snippet_problem_body_empty: "A shortcut command needs a command body; nothing would be inserted or run.",
    snippet_problem_body_long: "The command body is limited to {max} characters.",
    snippet_problem_unknown: "That command is no longer in the library; reopen the list.",
    hosts_groups_title: "Groups",
    hosts_connect_hint: "Connect (or double-click the row)",
    host_example_group: "Production/Web",
    copy_click_hint: "Click to copy",
    toast_copied: "Copied",
    connect_step_dial: "Reach the server",
    connect_step_identity: "Verify the server",
    connect_step_login: "Sign in",
    connect_step_terminal: "Open the terminal",
    paste_trailing_break: "A final line break may submit the last command immediately.",
    paste_trim_break: "Trim final breaks",
    paste_edit_hint: "Tab to edit · Enter to confirm · Esc to cancel",
    paste_editing_hint: "Enter for a new line · {confirm} to confirm · Esc to cancel",
    identity_stored: "Trusted",
    identity_presented: "Now",
    identity_replace: "Remove old fingerprint and verify…",
    auth_auto: "Automatic",
    host_name_optional: "Name (optional)",
    host_group_optional: "Group (optional)",
    host_password_optional: "Password (optional)",
    host_user_optional: "User (optional)",
    host_key_has_passphrase: "This key has a passphrase",
    host_group_route: "Jump hosts and proxy",
    host_group_transfer: "File transfer",
    host_group_options: "Options",
    host_jump_search: "Search by name or address",
    host_jump_none_left: "Every other saved SSH host is already in the chain.",
    host_jump_no_match: "No saved SSH host matches this search.",
    auth_auto_hint: "Tries the system SSH agent, then your keys in ~/.ssh (id_ed25519, id_ecdsa, id_rsa), then the password below if you give one.",
    hosts_group_new: "New group",
    hosts_group_rename: "Rename group",
    hosts_group_move: "Move to group…",
    hosts_group_delete: "Delete group",
    import_search_placeholder: "Search the hosts this file describes",
    import_count: "{shown} of {total} host(s)",
    import_row_limit: "Showing the first {shown} of {total} rows; use the search to narrow them.",
    hosts_group_name_label: "Group name",
    hosts_group_name_required: "Type a group name first.",
    hosts_group_destination_hint: "Search groups, or type a new one",
    hosts_group_create_action: "Create group",
    hosts_group_rename_action: "Rename",
    hosts_group_move_action: "Move to {name}",
    hosts_move_ungrouped_action: "Remove from group",
    hosts_move_none_row: "No group",
    hosts_move_title: "Move {count} host(s)",
    hosts_group_delete_action: "Delete group, keep hosts",
    hosts_group_delete_body: "Its {count} connection(s) move to the group chosen below; none is deleted.",
    hosts_group_created: "Group created",
    hosts_group_renamed: "Group renamed; {count} connection(s) moved with it",
    hosts_group_deleted: "Group deleted; {count} connection(s) kept",
    hosts_moved: "{count} host(s) moved",
    hosts_status_label: "Status",
    hosts_status_any: "Any status",
    hosts_status_connected: "Connected now",
    hosts_status_recent: "Reached before",
    hosts_status_never: "Never reached",
    hosts_protocol_label: "Protocol",
    hosts_protocol_all: "All protocols",
    hosts_group_search_placeholder: "Filter groups…",
    hosts_group_no_match: "No matching groups",
    hosts_group_search_clear: "Clear",
    hosts_selection_ssh_only: "SSH hosts only",
    hosts_group_picker_create: "New group “{name}”",
    validation_port_not_number: "{text} is not a port number; use 1-65535",
    validation_port_range: "{raw} is outside the valid range 1-65535",
    validation_address_port_conflict: "The address names port {typed} but the port field says {field}; keep one of them",
    validation_baud_not_number: "{text} is not a baud rate; use 1-4000000",
    validation_baud_range: "{value} is outside the range 1-4000000 this build accepts",
    validation_data_bits_not_number: "{text} is not a number of data bits; use 5-8",
    validation_data_bits_range: "{value} is outside the range 5-8 this build accepts",
    validation_serial_framing: "5 data bits cannot be paired with 2 stop bits",
    validation_address_empty: "Address is required",
    validation_address_whitespace: "Address cannot contain whitespace",
    validation_user_empty: "User is required",
    validation_user_whitespace: "User cannot contain whitespace",
    validation_name_empty: "Name is required",
    validation_device_empty: "Serial device is required",
    validation_control_char: "Cannot contain control characters",
    validation_group_invalid: "Group path is invalid",
    hosts_scope_current: "Current results",
    hosts_scope_all: "All hosts",
    hosts_selection_count: "{count} selected",
    hosts_select_scope: "Select all",
    hosts_select_none: "Clear",
    hosts_select_start: "Select",
    hosts_filter_clear: "Clear filters",
    hosts_no_match_hint: "Change the search or drop a filter to see more hosts.",
    hosts_group_empty: "No groups yet. Use + to make one.",
    hosts_batch_open: "Batch task",
    hosts_batch_open_hint: "Run ordered commands on the selected hosts, after you confirm the list",
    batch_title: "Batch task",
    batch_preview_subtitle: "Nothing connects until you confirm: this is the list, the commands and the limits a run would use.",
    batch_targets_section: "Targets",
    batch_targets_count: "{count} hosts will run these commands",
    batch_scope_label: "Targets from",
    batch_targets_refused: "Not included",
    batch_targets_more: "{count} other selected hosts hidden by this filter",
    batch_steps_section: "Commands, in order",
    batch_step_add: "Add step",
    batch_step_remove: "Remove step",
    batch_step_placeholder: "Command to run on every host",
    batch_concurrency: "Hosts at once",
    batch_concurrency_hint: "1 to {max}, counted per connection",
    batch_failure: "When a host fails",
    batch_failure_skip: "Skip that host, keep the others",
    batch_failure_stop: "Stop scheduling new hosts",
    batch_name: "Task name (optional)",
    batch_name_placeholder: "Nightly check",
    batch_confirm: "Confirm and run",
    batch_cancel: "Cancel",
    batch_close: "Close",
    batch_run_running: "Running",
    batch_run_paused: "Running commands continue. No new steps will start until you resume.",
    batch_run_cancelling: "Stop requested. Waiting for the remote command to exit.",
    batch_run_cancelled: "Cancelled",
    batch_run_completed: "Completed",
    batch_run_failed: "Finished with failures",
    batch_run_interrupted: "Interrupted by a restart",
    batch_run_progress: "{done} of {total} hosts finished · {running} running · {concurrency} at once",
    batch_run_pause: "Pause",
    batch_run_resume: "Resume",
    batch_run_cancel: "Cancel run",
    batch_run_retry: "Retry failed hosts",
    batch_run_output: "Output",
    batch_run_output_empty: "This host has printed nothing yet.",
    batch_run_output_dropped: "{count} earlier lines are not kept on screen",
    batch_run_timeline: "Timeline",
    batch_run_step: "Step {index}",
    batch_no_rollback: "A retry runs unfinished steps only. Completed changes stay in place.",
    batch_retry_note: "Retry: only the hosts and steps that did not succeed.",
    batch_trust_question: "The host presented {algorithm} {fingerprint}. Accept it for this run?",
    batch_trust_accept: "Accept",
    batch_trust_decline: "Decline",
    batch_proxy_question: "A ProxyCommand would run on this machine: {command}",
    batch_count_steps: "{count} steps",
    batch_exit: "exit {code}",
    batch_from_step: "starts at step {step}",
    batch_no_targets: "Select hosts, or choose a scope that covers some, before confirming.",
    batch_reason_no_credential: "{host} has no saved sign-in; add one on the host form",
    batch_reason_missing_host: "the saved host is gone",
    batch_save_failed: "The task definition was not saved",
    batch_log_failed: "The run log could not be written",
    batch_switch_library: "Saved tasks",
    batch_switch_run: "This run",
    batch_switch_history: "History",
    batch_switch_editor: "Editor",
    batch_center_open: "Batch tasks",
    batch_center_open_hint: "Edit a task, watch the run this window is driving, or read past runs",
    batch_library_title: "Saved tasks",
    batch_library_empty_title: "No saved task yet",
    batch_library_empty_body: "Select hosts on the host page and open the batch editor; Save keeps the definition, and a confirmation runs it.",
    batch_library_new: "New task",
    batch_library_edit: "Edit",
    batch_library_delete: "Delete",
    batch_library_delete_ask: "Delete this task? Its past runs stay in the history.",
    batch_library_delete_yes: "Delete it",
    batch_library_delete_no: "Keep it",
    batch_library_deleted: "Task deleted",
    batch_library_row_meta: "{hosts} hosts · {steps} steps · {concurrency} at once",
    batch_library_more: "and {count} more task(s), not listed",
    batch_untitled: "Untitled task",
    batch_saved: "Saved; nothing was run",
    batch_save_draft: "Save task",
    batch_step_up: "Move this step earlier",
    batch_step_down: "Move this step later",
    batch_history_title: "Run history",
    batch_history_subtitle: "Summaries kept on this computer. A run cut off by an exit is marked interrupted, never replayed.",
    batch_history_empty: "No stored run yet",
    batch_history_filter: "Run status",
    batch_history_filter_any: "Every status",
    batch_history_omitted: "{count} older runs are not listed",
    batch_history_damaged: "This record could not be read",
    batch_history_open: "Details",
    batch_history_back: "All runs",
    batch_history_no_host: "Choose a host to read its output and timeline.",
    batch_history_when: "Started {time}",
    batch_history_hosts: "{done}/{total} hosts finished",
    batch_history_incomplete_log: "The log contains no complete events. Try reading it again.",
    batch_history_output_unread: "This host's output was not read.",
    batch_history_output_unread_reason: "This host's output could not be read: {reason}",
    batch_diagnostics_copy: "Copy diagnostics",
    batch_diagnostics_copied: "Diagnostics copied; no credential is in them",
    batch_run_background: "Keep running in background",
    batch_run_background_hint: "The run keeps going; the indicator in the top bar brings this page back.",
    batch_indicator_running: "Batch {done}/{total}",
    batch_indicator_failed: "Batch: {failed} failed",
    batch_run_save_failed: "The run record was not written",
    batch_retry_confirm: "A retry runs only the hosts and steps that did not succeed; nothing that already ran is undone.",
    batch_step_pending: "waiting",
    batch_step_running: "running",
    batch_step_succeeded: "succeeded",
    batch_step_failed: "failed",
    batch_step_skipped: "skipped",
    batch_step_cancelled: "cancelled",
    batch_step_already_done: "done earlier",
    batch_step_interrupted: "interrupted",
    batch_host_queued: "waiting",
    batch_host_connecting: "connecting",
    batch_host_running: "running",
    batch_host_waiting: "needs your answer",
    batch_host_succeeded: "succeeded",
    batch_host_failed: "failed",
    batch_host_cancelled: "cancelled",
    batch_host_skipped: "skipped",
    batch_host_interrupted: "interrupted",
    field_clear: "Clear",
    terminal_jump_bottom: "Jump to bottom ({lines})",
    terminal_jump_bottom_short: "Jump to bottom",
    terminal_select_all: "Select all",
    terminal_font_reset: "Reset font size ({size}px)",
    host_copy_target: "Copy address",
    home_quick_placeholder: "Search saved hosts, or type user@host:port to connect",
    home_quick_temporary: "Connect to {target}",
    home_quick_temporary_hint: "Not saved · opens the sign-in",
    home_quick_enter: "Enter",
    home_enter_first_hint: "Enter connects to this host · ↑↓ to choose another",
    home_more_ways: "More ways to start",
    home_more_import_hint: "Read ~/.ssh/config",
    home_more_restore_hint: "Hosts, keys and settings",
    home_more_quick: "Quick connect",
    home_more_quick_hint: "Connect without saving",
    home_layout_grid: "Show as cards",
    home_layout_list: "Show as list",
    home_local_button: "Local terminal",
    home_serial_section: "Serial",
    home_serial_new: "New serial connection",
    home_favorites_section: "Favorites",
    home_card_more: "More actions",
    home_sort_label: "Sort",
    home_sort_saved: "Saved order",
    home_sort_name: "Name",
    home_sort_recent: "Last connected",
    home_filter: "Filter and sort",
    home_sidebar_collapse: "Collapse sidebar",
    home_sidebar_expand: "Expand sidebar",
    home_favorites_empty: "No favorites yet",
    home_favorites_empty_hint: "Star a host and it is kept here.",
    favorite_add: "Add to favorites",
    favorite_remove: "Remove from favorites",
    favorite_add_named: "Add {name} to favorites",
    favorite_remove_named: "Remove {name} from favorites",
    favorite_added: "Added to favorites",
    favorite_removed: "Removed from favorites",
    terminal_more: "More terminal tools",
    session_connecting_card_hint: "The terminal opens here as soon as the connection is up.",
    banner_reconnecting: "Reconnecting to {target}\u{2026}",
    banner_cancel: "Cancel",
    banner_dismiss: "Dismiss (Esc)",
    banner_diagnostic: "Diagnostics",
    banner_copy_diagnostic: "Copy diagnostics",
    palette_host_jumps: "{count} jumps",
    palette_host_jumps_one: "1 jump",
    palette_host_proxy_command: "ProxyCommand",
    hosts_group_empty_body: "This group has no saved connections yet.",
    hosts_delete_selected: "Delete selected",
    hosts_delete_selected_title: "Delete {count} selected connections?",
    hosts_delete_selected_body: "This removes the selected connections from this device. Open sessions and remote files are unaffected.",
    hosts_deleted_many: "Deleted {count} connections",
    host_jump_keys: "↑↓ select · Enter add · Esc close",
    host_jump_list_keys: "↑↓ select · {alt}↑↓ move · Delete remove",
    host_jump_none_saved: "No saved SSH host to add.",
    pane_zoomed: "Zoomed",
    focus_mode_enter: "Focus mode",
    focus_mode_exit: "Exit focus mode",
    pane_divider_reset_hint: "Drag to resize · Double-click to equalize",
    desktop_pan_hint: "Shift+scroll to pan",
    toast_dismiss: "Dismiss notification",
    files_go_to_path: "Go to folder\u{2026}",
    files_go_to_title: "Go to folder",
    files_go_to_action: "Open folder",
    transfers_clear_finished: "Clear finished",
    transfers_cancel_all: "Cancel all",
    transfers_retry_failed: "Retry failed",
    transfers_overwrite_keep_all: "Keep all",
    transfers_overwrite_replace_all: "Replace all",
    files_show_hidden: "Show hidden files",
    files_hide_hidden: "Hide hidden files",
    files_drag_items: "{count} items",
    files_dock_divider_hint: "Drag to resize · Double-click to reset",
    drop_unsupported_items: "Some dropped items could not be uploaded.",
    fwd_missing_host: "rule {rule}: host {host} is not saved, so this rule was not started",
    batch_output_copy: "Copy output",
    batch_output_copied: "Output copied",
    batch_run_in_progress_refusal: "A batch run is already active in this window; wait for it to finish or return to it.",
    batch_filter_all: "All",
    batch_filter_failed: "Failed",
    batch_filter_waiting: "Needs answer",
    batch_filter_running: "Running",
    batch_filter_done: "Succeeded",
    batch_filter_trust: "Pending trust",
    batch_pending_trust_jump: "{count} awaiting trust",
    batch_library_search: "Search saved tasks\u{2026}",
    batch_history_search: "Task, ID, host or address\u{2026}",
    batch_run_search: "Search hosts by name or address\u{2026}",
    batch_filtered_empty: "No matching items.",
    batch_clear_filters: "Clear filters",
    batch_output_expand: "Expand",
    batch_output_collapse: "Collapse",
    batch_step_from_snippet: "Insert command",
    snippet_search_placeholder: "Filter shortcut commands\u{2026}",
    snippet_search_empty: "No matching shortcut commands.",
    snippet_keys_hint: "↑↓ select · Enter fill in · {run_key} run · {new_key} new · F2 edit · Esc close",
    quick_address_placeholder: "host.example.com or deploy@host:2222",
    settings_reset_default: "Reset",
    sync_unsaved_changes: "Unsaved changes — click Save before syncing",
    host_move_to_group: "Move to group\u{2026}",
    hosts_move_single_title: "Move “{name}” to group",
    host_open_files: "Open files (SFTP)",
    hosts_group_new_host_here: "New host in this group",
    hosts_group_new_subgroup: "New subgroup",
    terminal_jump_bottom_new: "New output \u{00b7} Jump to bottom ({lines})",
    terminal_open_link: "Open link",
    terminal_copy_link: "Copy link",
    terminal_link_refused_scheme: "Didn't open a {scheme}: link",
    terminal_link_refused_malformed: "Didn't open a link with an unusable address",
    terminal_link_refused_remote_file: "Didn't open a file on another computer ({host})",
    terminal_log_start: "Start session log",
    terminal_log_history: "Session logs…",
    terminal_log_stop: "Stop session log",
    terminal_log_started: "Logging to {name}",
    terminal_log_stopped: "Session log saved: {name}",
    terminal_log_failed: "Session log stopped: couldn't write {name}",
    terminal_log_start_failed: "Couldn't start the session log",
    terminal_log_dropped: "{bytes} bytes were not written because the disk could not keep up.",
    terminal_log_indicator: "Logging",
    notify_command_done: "Command finished · {session}",
    notify_command_failed: "Command failed (exit {code}) · {session}",
    notify_command_ended: "Command ended · {session}",
    notify_command_unnamed: "A command",
    notify_command_body: "{command}\nRan for {seconds} s",
    notify_held_back: "\n({count} more held back)",
    settings_desktop_notify: "Desktop notifications",
    settings_desktop_notify_hint: "Shown only while the terminal is not in front, at most 3 per terminal every 10 seconds. They include the program's text or the command line.",
    settings_notify_program: "Program requests",
    settings_notify_long: "Long commands",
    settings_notify_threshold: "{seconds} s",
    terminal_clear_scrollback: "Clear terminal & scrollback",
    terminal_snippets_menu: "Snippets\u{2026}",
    snippet_palette_aliases: "Snippets",
    session_global_forwards: "All port forwards\u{2026}",
    host_discard_prompt: "Discard unsaved changes?",
    host_discard_keep: "Keep editing",
    host_discard_confirm: "Discard",
    picker_search_keys: "Search keys\u{2026}",
    picker_search_credentials: "Search shared passwords\u{2026}",
    picker_no_match: "No matching items",
    clear_filter: "Clear filter",
    new_terminal: "New terminal",
    workspace_return: "Hosts & workspaces",
};

/// Simplified Chinese.
pub static CHINESE_UX: UxStrings = UxStrings {
    settings_title: "设置",
    settings_summary: "外观、终端、快捷键与数据",
    new_tab: "新建标签",
    new_tab_menu: "新建标签：Shell 或主机",
    launcher_placeholder: "搜索 Shell 和主机，或输入 user@host:port",
    launcher_connect: "连接 {target}",
    pane_detach_to_tab: "拆出为独立标签",
    tab_menu_merge_split_right: "并入当前标签（右侧分屏）",
    tab_menu_merge_split_down: "并入当前标签（下方分屏）",
    host_connect_split_right: "右侧分屏连接",
    host_connect_split_down: "下方分屏连接",
    search: "搜索主机与命令",
    topbar_commands: "命令",
    home_local_section: "本机",
    home_local_hint: "在新标签中打开",
    home_hosts_section: "服务器",
    home_welcome_title: "添加第一台主机",
    home_welcome_body: "在这里保存常用的 SSH、远程桌面和串口连接。临时访问可以使用「快速连接」。",
    home_import: "从 SSH 配置导入",
    terminals_empty_title: "没有打开的终端",
    terminals_empty_body: "在“主机”中打开本机终端或连接服务器。",
    settings_appearance: "外观",
    settings_theme: "主题",
    settings_theme_hint: "跟随系统，或固定为浅色 / 深色",
    settings_language: "语言",
    settings_language_hint: "立即生效，终端内也一样",
    settings_text_size: "界面文字大小",
    settings_text_size_hint: "缩放所有文字、按钮和列表",
    settings_motion: "动态效果",
    settings_motion_hint: "“减少”会跳过短暂的淡入效果；系统开启减少动态效果时同样跳过",
    settings_notices: "后台提醒",
    settings_bell_notice: "响铃",
    settings_highlight: "高亮输出内容",
    settings_os_icons: "操作系统图标",
    settings_os_icons_hint: "在主机图标上显示它运行的操作系统，连接时向服务器读取；关闭后图标显示字母，也不再向服务器读取",
    settings_highlight_hint: "为普通输出中的 IP/MAC 地址、链接、路径、时间戳、UUID/哈希、HTTP 状态与方法、指标数值以及 error、warning、ok 等状态词着色；程序自己设置的颜色和全屏程序（如 vim、htop）保持不变",
    settings_bell_notice_hint: "你在别处时响铃的 Shell，其标签会被标记；响铃字节仍照常送到程序",
    settings_finished_notice: "命令结束",
    settings_finished_notice_hint: "只有 Shell 自己报告命令结束时才标记标签；没有 Shell 集成不会产生该标记",
    notice_on: "开",
    notice_off: "关",
    settings_terminal: "终端",
    settings_font_size: "字号",
    settings_font_size_hint: "新终端和已打开的终端都会使用",
    settings_default_shell: "默认 Shell",
    settings_default_shell_hint: "点击 + 时打开的 Shell",
    settings_data: "数据",
    settings_hosts_file: "主机文件",
    settings_import_hint: "预览后从 ~/.ssh/config 添加主机",
    settings_version: "版本",
    settings_connection: "连接",
    settings_connection_policy: "保活与超时",
    settings_connection_hint: "没有单独设置的主机都按这里的数字连接。改动不会影响已经打开的连接。",
    settings_keepalive_interval: "保活间隔",
    settings_keepalive_interval_hint: "连接静默这么久之后就发一次探测",
    settings_keepalive_misses: "未响应探测",
    settings_keepalive_misses_hint: "多少次探测没有回应就判定连接已断开",
    settings_connect_timeout: "连接超时",
    settings_connect_timeout_hint: "连到主机最多可以用多久，包含 DNS 与认证",
    connection_summary: "每 {interval} 秒探测一次，{misses} 次无回应即判定断开，连接超时 {timeout} 秒",
    connection_window: "{seconds} 秒没有任何回应就判定连接断开",
    connection_window_off: "保活已关闭：Shellune 不会主动发现静默断开的连接",
    connection_window_hint: "按间隔发送探测，连续未响应达到设定次数时断开连接。",
    connection_defaults_note: "没有单独设置的主机都按这里的数字连接。间隔填 0 表示关闭保活。",
    host_connection_title: "保活",
    host_connection_inherit: "继承全局",
    host_connection_off: "禁用",
    host_connection_override: "覆盖",
    host_connection_inherits: "继承全局默认：{summary}",
    host_connection_inherits_off: "继承全局默认：所有主机都关闭保活，连接在 {timeout} 秒没有响应后放弃。",
    host_connection_off_note: "本主机不发送保活探测，因此静默断开的连接不会被发现。连接超时仍沿用全局默认。",
    host_connection_override_note: "这些数字只用于本主机，全局默认不受影响。",
    import_connection: "保活：每 {interval} 秒探测一次，{misses} 次无回应即断开",
    import_connection_off: "保活：文件对本主机关闭了保活",
    import_connection_partial: "保活：文件只设置了其中一部分，其余沿用全局默认",
    connection_problem_missing: "请填写整数；保活间隔填 0 表示关闭探测",
    connection_problem_number: "{text} 不是整数",
    connection_problem_negative: "{text} 是负数；想关闭保活请填 0",
    connection_problem_interval: "{value} 秒超过了 Shellune 支持的 {max} 秒；想关闭保活请填 0",
    connection_problem_misses: "{value} 次不在 1-{max} 之间；填 0 就永远不会判定断开",
    connection_problem_timeout: "{value} 秒不在连接超时允许的 1-{max} 秒之间",
    connect_title: "连接到",
    quick_hint: "连接后可另存为主机。",
    tool_close: "关闭",
    connect_background: "转到后台",
    tool_forwards_title: "端口转发",
    tool_forwards_all: "所有已保存的端口转发",
    tool_forwards_host: "经由此主机的端口转发：",
    tool_transfers_title: "传输",
    tool_transfers_subtitle: "所有连接的上传与下载",
    fwd_new: "新建端口转发",
    fwd_edit: "编辑端口转发",
    fwd_type: "类型",
    fwd_kind_local: "本地转发",
    fwd_kind_remote: "远程转发",
    fwd_kind_dynamic: "SOCKS 代理",
    fwd_kind_local_hint: "在本机访问服务器能访问到的服务，例如数据库、管理后台。",
    fwd_kind_remote_hint: "让服务器访问本机上运行的服务。",
    fwd_kind_dynamic_hint: "让应用经由服务器上网：把应用的 SOCKS 代理设置为本机这个端口。",
    fwd_through: "经由主机",
    fwd_host_search: "按名称、地址、用户名或端口搜索",
    fwd_host_no_match: "没有与搜索匹配的已保存主机。",
    fwd_host_choose: "选择主机",
    fwd_listen_local: "本机监听",
    fwd_listen_remote: "服务器监听",
    fwd_target_remote: "目标（从服务器看）",
    fwd_target_local: "目标（本机上）",
    fwd_preview_local: "在本机访问 {listen}，即经由 {host} 访问 {target}。",
    fwd_preview_remote: "在 {host} 上访问 {listen}，即访问本机的 {target}。",
    fwd_preview_dynamic: "SOCKS 代理设为 {listen} 的应用会经由 {host} 访问网络。",
    fwd_empty_title: "还没有端口转发",
    fwd_empty_body: "端口转发经由一台 SSH 主机传递一个端口，让一侧的服务可以在另一侧使用。",
    fwd_no_hosts: "请先保存一台主机：每条端口转发都要经由 SSH 主机。",
    fwd_cancel: "取消",
    fwd_label: "名称标签（可选）",
    fwd_label_placeholder: "例如：生产库 Postgres",
    fwd_save_and_start: "保存并启动",
    fwd_search_placeholder: "按标签、主机或端口搜索转发\u{2026}",
    fwd_filter_all: "全部",
    fwd_filter_active: "运行中",
    fwd_filter_inactive: "未运行",
    fwd_filter_failed: "失败",
    fwd_filter_all_hosts: "全部主机",
    fwd_filtered_empty_title: "没有匹配的端口转发",
    fwd_filtered_empty_body: "请尝试其他关键词，或清除当前筛选条件。",
    fwd_clear_filters: "清除筛选",
    fwd_start_all: "全部启动",
    fwd_stop_all: "全部停止",
    fwd_restart_dropped: "一键重启已掉线 ({count})",
    fwd_action_failed: "操作失败：{reason}",
    fwd_delete_title: "删除这条隧道？",
    fwd_delete_action: "删除规则",
    fwd_delete_body: "将删除规则「{rule}」。{running}",
    fwd_delete_running: "隧道将停止，现有连接也会断开。",
    fwd_delete_saved: "该隧道当前未运行。",
    fwd_delete_unsaved: "隧道未删除，仍在运行。{reason}",
    fwd_delete_unsaved_idle: "规则未删除。{reason}",
    fwd_here: "本机",
    fwd_there: "服务器",
    fwd_failure_in_use: "端口 {port}（{host}）已被其它程序占用，这条隧道没有启动；请换一个端口，或先停止占用它的程序。",
    fwd_failure_denied: "没有权限在 {host}:{port} 上监听，这条隧道没有启动。",
    fwd_failure_server: "服务器拒绝了这条隧道：{detail}",
    fwd_failure_target: "无法连接到 {host}:{port}：{detail}",
    fwd_more: "复制一份",
    files_name: "名称",
    files_size: "大小",
    files_modified: "修改时间",
    files_this_computer: "本机",
    session_forwards: "端口转发",
    custom_shell_title: "打开程序",
    drop_upload_failed: "无法上传到服务器：",
    drop_uploading: "正在上传 {count} 个文件，路径已填入命令行",
    toast_uploaded: "上传完成",
    toast_downloaded: "下载完成",
    toast_path_copied: "已复制路径",
    files_open: "打开",
    files_copy_path: "复制路径",
    files_mark_row: "把这一行加入选择",
    files_unmark_row: "把这一行移出选择",
    drop_uploading_files: "正在上传 {count} 个文件",
    settings_scheme: "终端配色",
    settings_scheme_hint: "很多命令行程序按深色终端设计。与背景过于接近的文字始终会自动调整到可读。",
    settings_scheme_app: "跟随应用",
    settings_terminal_group_appearance: "外观与配色",
    settings_terminal_group_typography: "字体与排版",
    settings_terminal_group_cursor_buffer: "光标与缓冲区",
    settings_terminal_group_behavior: "交互与行为",
    settings_terminal_group_history_logs: "历史、补全与会话日志",
    settings_session_logs: "会话日志",
    settings_session_logs_hint: "配置终端会话日志的默认录制格式与本地存储目录。",
    settings_session_logs_folder: "存储目录",
    settings_session_logs_format: "录制格式",
    settings_session_logs_open: "打开会话日志",
    settings_terminal_preview_label: "实时预览",
    settings_terminal_scheme_base: "基础模式",
    settings_terminal_scheme_themes: "经典配色方案",
    settings_terminal_font_primary_label: "主等宽字体",
    settings_terminal_font_presets_label: "常用预设",
    settings_terminal_cursor_shape_label: "光标形态",
    settings_terminal_scrollback_unit: "行",
    settings_terminal_font: "终端字体",
    settings_terminal_font_hint: "自定义等宽或 Nerd Font 字体及可选 CJK 回退字体。未安装时自动安全回退到系统默认字体。",
    settings_terminal_cjk_font_label: "CJK 回退字体",
    settings_terminal_font_missing: "本机未安装字体「{font}」，已回退至 {fallback}。",
    settings_terminal_cjk_missing: "本机未安装 CJK 回退字体「{font}」。",
    settings_terminal_font_clear: "恢复默认",
    settings_group_general: "常规",
    settings_group_connections: "连接",
    settings_group_ai_mcp: "AI 与 MCP",
    settings_group_system: "系统",
    settings_monitor: "系统监控",
    settings_ai_assistant: "AI 助手",
    settings_mcp_server: "本地 MCP 服务器",
    settings_ext_mcp: "外部 MCP 服务",
    settings_sub_appearance: "联动主题预设、深浅外观、语言、界面密度、文字缩放与动效。",
    settings_sub_terminal: "终端配色、字体、光标、高亮、命令历史、补全与会话日志。",
    settings_sub_connection: "SSH 安全策略、断线自动重连、默认保活超时与全局触发器。",
    settings_sub_monitor: "配置监控子模块开关、采样刷新间隔与底栏遥测胶囊。",
    settings_sub_workspace: "管理模型提供方、工具权限、规则、终端联动与运维手册开关。",
    settings_sub_mcp_server: "通过本机回环向 Claude、Cursor、Zed 等外部客户端暴露终端与 SFTP。",
    settings_sub_ext_mcp: "为内置 AI 助手接入第三方 stdio 或 Streamable HTTP MCP 工具服务。",
    settings_sub_keys: "解除绑定后，终端程序就能收到对应的组合键。",
    settings_sub_notices: "后台标签页提醒与响铃、长命令完成的系统桌面通知。",
    settings_sub_security: "保险库密钥与密码、SSH 主机信任指纹与锁定策略。",
    settings_sub_data: "主机存储路径、SSH 配置导入与加密便携备份。",
    settings_sub_sync: "通过 WebDAV 跨设备同步主机、快捷命令、笔记与偏好设置。",
    settings_sub_about: "应用版本信息、更新检查与自动更新策略。",
    settings_font_system_default: "跟随系统默认",
    settings_font_system_default_named: "跟随系统默认（{font}）",
    settings_font_cjk_auto: "系统自动回退",
    settings_font_search_placeholder: "搜索本机已安装字体或输入自定义字体名\u{2026}",
    settings_font_group_recommended: "推荐等宽与 Nerd Font 字体",
    settings_font_group_cjk: "本机已安装 CJK 字体",
    settings_font_group_other: "其他本机已安装字体",
    settings_font_use_custom: "使用自定义字体名「{font}」",
    settings_font_custom_badge: "自定义",
    settings_font_installed_badge: "已安装",
    settings_font_not_installed_badge: "未安装",
    settings_font_count: "本机 {count} 款字体",
    settings_font_empty_hint: "在上方输入任意字体族名称并按 Enter 即可应用。",
    settings_font_picker_keys: "↑↓ 选择 · Enter 应用 · Esc 关闭",
    settings_font_ligatures_on_badge: "连字开",
    settings_connection_group_security: "安全策略与自动重连",
    settings_connection_group_keepalive: "保活探测与超时",
    settings_auto_reconnect: "断线自动重连",
    settings_auto_reconnect_hint: "SSH 意外断开时按指数退避重连。主机密钥变更、认证失败、密码库锁定或主动断开时不重试。",
    settings_auto_reconnect_attempts: "自动重连最大次数",
    settings_auto_reconnect_attempts_hint: "连续失败达到上限后停止自动重试并保留手动重连入口。",
    settings_auto_reconnect_delay: "初始退避间隔",
    settings_auto_reconnect_delay_hint: "每次重试间隔翻倍，直至达到最大退避上限。",
    settings_line_height: "行高",
    settings_line_height_hint: "相对字号的行高倍率（1.00–1.80，默认 1.25）。",
    settings_cursor: "光标样式",
    settings_cursor_hint: "程序未显式指定时的默认光标形态与闪烁开关。",
    settings_cursor_block: "块状",
    settings_cursor_beam: "竖线",
    settings_cursor_underline: "下划线",
    settings_cursor_blink: "光标闪烁",
    settings_scrollback: "回滚缓冲行数",
    settings_scrollback_hint: "屏幕上方保留的历史输出行数（1,000–100,000），调整时不会丢失当前屏幕内容。",
    settings_clipboard: "划词与右键",
    settings_clipboard_hint: "控制鼠标拖选是否自动复制，以及在终端内右键时的行为。",
    settings_copy_on_select: "选中自动复制",
    settings_terminal_ligatures: "字体连字",
    settings_terminal_ligatures_hint: "字体支持时，将 -> != => 等符号组合显示为一个字形。光标、选区和搜索仍按单元格定位。",
    settings_right_click_label: "右键行为",
    settings_right_click_menu: "上下文菜单",
    settings_right_click_paste: "直接粘贴",
    custom_shell_body: "本机上任何可以在终端里运行的程序，填名称或完整路径，会在新标签里打开。",
    custom_shell_run: "打开",
    settings_keys: "键盘快捷键",
    settings_keys_hint: "↑↓ 选择动作   ←→ 选择操作   Enter 执行   Esc 返回分类",
    settings_nav_hint: "↑↓ 选择分类，←→ 选择设置项，Enter 打开，Esc 返回当前页。",
    keys_change: "修改",
    keys_unbind: "解除绑定",
    keys_reset: "恢复默认",
    keys_reset_all: "恢复全部快捷键",
    keys_unbound: "未绑定",
    keys_changed: "已修改",
    keys_default: "默认",
    keys_capture_title: "按下新的组合键",
    keys_capture_hint: "Esc 取消。组合键需要带上 Ctrl、Alt 或 ⌘，否则终端就收不到自己的按键。",
    keys_capture_cancel: "取消",
    keys_no_match: "没有匹配的动作",
    keys_custom_summary: "已修改 {} 项",
    keys_problem_hint: "部分保存的快捷键无法生效已跳过，其余有效的自定义快捷键已保留。",
    keys_save_failed: "快捷键本次已生效，但没能写入偏好文件。",
    keys_save_failed_next: "再改一次会重试；重启后显示的是已保存的状态。",
    keys_scope_label: "作用范围",
    keys_scope_all: "全部范围",
    keys_conflict_next: "已跳过冲突的绑定。选择下方动作即可重新设置。",
    keys_shell_conflict_warning: "{key} 可能与终端内 Shell 按词移动或行编辑快捷键冲突。",
    snippet_manage_title: "快捷命令",
    snippet_manage_hint: "浏览和编辑不会改动终端。「填入」只把命令写进当前终端，不执行；「执行」写入后提交一次，且先要确认。",
    snippet_storage_note: "以明文保存在本机 snippets.json 中。不要在快捷命令里写密码、私钥或令牌。",
    snippet_new: "新建快捷命令",
    snippet_edit_title: "编辑快捷命令",
    snippet_field_name: "名称",
    snippet_field_body: "命令正文",
    snippet_name_placeholder: "部署服务",
    snippet_body_placeholder: "例如 make deploy && obsctl status",
    snippet_editor_keys: "Enter 换行  ·  {save_key} 保存",
    snippet_save: "保存命令",
    snippet_insert: "填入",
    snippet_run: "执行",
    snippet_fill_hint: "只把命令写进终端，不执行",
    snippet_run_hint: "写入命令后提交一次，提交前需要确认",
    snippet_copy: "复制命令",
    snippet_copy_hint: "复制命令到剪贴板",
    snippet_edit: "编辑",
    snippet_delete: "删除",
    snippet_delete_title: "删除这条快捷命令？",
    snippet_delete_body: "「{name}」将从本机删除。终端中已有的内容会保留。",
    snippet_delete_yes: "删除",
    snippet_delete_no: "保留",
    snippet_empty_title: "还没有快捷命令",
    snippet_empty_body: "把经常重复的命令存下来，之后从命令面板插入。",
    snippet_no_terminal: "请先打开终端",
    snippet_no_terminal_body: "插入和执行都需要当前终端。先打开本地 Shell 或连接主机，再选这条命令。",
    snippet_terminal_ended: "这条终端没有正在运行的 Shell",
    snippet_terminal_ended_body: "没有写入任何内容。在这个标签里重新启动 Shell，或换一个终端，再选这条命令。",
    snippet_inserted: "已填入，未执行",
    snippet_sent: "命令已发往终端",
    snippet_waiting: "已在粘贴弹窗中等待确认",
    snippet_waiting_body: "还没有写入。请在弹窗里确认；选「{cancel}」或按 Esc 不会写入任何内容。",
    snippet_saved: "已保存快捷命令",
    snippet_deleted: "已删除快捷命令",
    snippet_unreadable_title: "快捷命令文件读取失败",
    snippet_unreadable_body: "请修复 {path} 后重试。原文件已保留。",
    snippet_save_failed_detail: "没有保存：{reason}",
    snippet_line_count: "{count} 行",
    snippet_count: "已保存 {count} 条",
    snippet_manage_action: "快捷命令…",
    snippet_new_action: "新建快捷命令…",
    snippet_insert_action: "填入「{name}」",
    snippet_run_action: "执行「{name}」",
    snippet_problem_name_empty: "快捷命令需要名称。",
    snippet_problem_name_long: "名称最多 {max} 个字符。",
    snippet_problem_body_empty: "快捷命令需要命令正文，否则插入或执行都是空的。",
    snippet_problem_body_long: "命令正文最多 {max} 个字符。",
    snippet_problem_unknown: "这条命令已不在库中，请重新打开列表。",
    hosts_groups_title: "分组",
    hosts_connect_hint: "连接（也可以双击这一行）",
    host_example_group: "生产/Web",
    copy_click_hint: "点击复制",
    toast_copied: "已复制",
    connect_step_dial: "连接服务器",
    connect_step_identity: "验证服务器身份",
    connect_step_login: "登录",
    connect_step_terminal: "打开终端",
    paste_trailing_break: "末尾的换行可能会直接提交最后一条命令。",
    paste_trim_break: "去掉末尾换行",
    paste_edit_hint: "Tab 编辑 · Enter 确认 · Esc 取消",
    paste_editing_hint: "Enter 换行 · {confirm} 确认 · Esc 取消",
    identity_stored: "原指纹",
    identity_presented: "现指纹",
    identity_replace: "移除旧指纹并重新核验…",
    auth_auto: "自动",
    host_name_optional: "名称（可选）",
    host_group_optional: "分组（可选）",
    host_password_optional: "密码（可选）",
    host_user_optional: "用户名（可选）",
    host_key_has_passphrase: "这个私钥设置了口令",
    host_group_route: "跳板与代理",
    host_group_transfer: "文件传输",
    host_group_options: "选项",
    host_jump_search: "按名称或地址搜索",
    host_jump_none_left: "其余已保存的 SSH 主机都已在跳板链中。",
    host_jump_no_match: "没有与搜索匹配的 SSH 主机。",
    auth_auto_hint: "依次尝试系统 SSH Agent、~/.ssh 里的私钥（id_ed25519、id_ecdsa、id_rsa），最后用下面的密码（可不填）。",
    hosts_group_new: "新建分组",
    hosts_group_rename: "重命名分组",
    hosts_group_move: "移动到分组…",
    hosts_group_delete: "删除分组",
    import_search_placeholder: "在这个文件描述的主机里搜索",
    import_count: "共 {total} 台，当前显示 {shown} 台",
    import_row_limit: "只绘制前 {shown} 行（共 {total} 行），用上面的搜索收窄。",
    hosts_group_name_label: "分组名称",
    hosts_group_name_required: "请先填写分组名称。",
    hosts_group_destination_hint: "搜索分组，或输入新分组名",
    hosts_group_create_action: "创建分组",
    hosts_group_rename_action: "重命名",
    hosts_group_move_action: "移动到 {name}",
    hosts_move_ungrouped_action: "移出分组",
    hosts_move_none_row: "不属于任何分组",
    hosts_move_title: "移动 {count} 台主机",
    hosts_group_delete_action: "删除分组并保留主机",
    hosts_group_delete_body: "其中 {count} 个连接会移到下面选中的分组，不会删除任何连接。",
    hosts_group_created: "已创建分组",
    hosts_group_renamed: "已重命名分组，{count} 个连接一起移动",
    hosts_group_deleted: "已删除分组，{count} 个连接保留",
    hosts_moved: "已移动 {count} 台主机",
    hosts_status_label: "状态",
    hosts_status_any: "所有状态",
    hosts_status_connected: "当前已连接",
    hosts_status_recent: "曾经连接过",
    hosts_status_never: "从未连接",
    hosts_protocol_label: "协议",
    hosts_protocol_all: "全部协议",
    hosts_group_search_placeholder: "定位分组…",
    hosts_group_no_match: "没有匹配的分组",
    hosts_group_search_clear: "清除",
    hosts_selection_ssh_only: "仅限 SSH 主机",
    hosts_group_picker_create: "新建分组“{name}”",
    validation_port_not_number: "{text} 不是有效端口号，请填写 1-65535",
    validation_port_range: "{raw} 超出有效端口范围 1-65535",
    validation_address_port_conflict: "地址中指定了端口 {typed}，但端口栏为 {field}，请只保留一个",
    validation_baud_not_number: "{text} 不是有效波特率，请填写 1-4000000",
    validation_baud_range: "{value} 超出支持的波特率范围 1-4000000",
    validation_data_bits_not_number: "{text} 不是有效数据位，请填写 5-8",
    validation_data_bits_range: "{value} 超出支持的数据位范围 5-8",
    validation_serial_framing: "5 位数据位不能与 2 位停止位组合使用",
    validation_address_empty: "请填写地址",
    validation_address_whitespace: "地址不能包含空白字符",
    validation_user_empty: "请填写用户名",
    validation_user_whitespace: "用户名不能包含空白字符",
    validation_name_empty: "请填写名称",
    validation_device_empty: "请填写串口设备路径",
    validation_control_char: "不能包含控制字符",
    validation_group_invalid: "分组路径格式无效",
    hosts_scope_current: "当前结果",
    hosts_scope_all: "全部主机",
    hosts_selection_count: "已选 {count} 台",
    hosts_select_scope: "全选",
    hosts_select_none: "清空",
    hosts_select_start: "选择",
    hosts_filter_clear: "清除筛选",
    hosts_no_match_hint: "改一下搜索词，或去掉一个筛选条件，就能看到更多主机。",
    hosts_group_empty: "还没有分组，点 + 新建",
    hosts_batch_open: "批量任务",
    hosts_batch_open_hint: "确认清单后，在选中的主机上按顺序执行命令",
    batch_title: "批量任务",
    batch_preview_subtitle: "确认之前不会建立任何连接：这里列出的就是运行会用到的目标、命令和限制。",
    batch_targets_section: "目标主机",
    batch_targets_count: "将在 {count} 台主机上执行这些命令",
    batch_scope_label: "目标来源",
    batch_targets_refused: "未纳入",
    batch_targets_more: "另有 {count} 台已选主机被筛选隐藏",
    batch_steps_section: "命令步骤（按顺序执行）",
    batch_step_add: "添加步骤",
    batch_step_remove: "删除步骤",
    batch_step_placeholder: "在每台主机上执行的命令",
    batch_concurrency: "并发主机数",
    batch_concurrency_hint: "1 到 {max}，按连接数计算",
    batch_failure: "主机失败时",
    batch_failure_skip: "跳过该主机，其他继续",
    batch_failure_stop: "停止调度新主机",
    batch_name: "任务名称（可选）",
    batch_name_placeholder: "例行检查",
    batch_confirm: "确认并运行",
    batch_cancel: "取消",
    batch_close: "关闭",
    batch_run_running: "运行中",
    batch_run_paused: "当前命令会继续执行，恢复后才会启动新步骤。",
    batch_run_cancelling: "已请求停止，正在等待远端命令退出。",
    batch_run_cancelled: "已取消",
    batch_run_completed: "已完成",
    batch_run_failed: "已结束，存在失败",
    batch_run_interrupted: "应用重启导致中断",
    batch_run_progress: "{done}/{total} 台已结束 · {running} 台运行中 · 并发 {concurrency}",
    batch_run_pause: "暂停",
    batch_run_resume: "继续",
    batch_run_cancel: "取消任务",
    batch_run_retry: "重试失败项",
    batch_run_output: "输出",
    batch_run_output_empty: "该主机暂无输出。",
    batch_run_output_dropped: "较早的 {count} 行未保留在界面上",
    batch_run_timeline: "时间线",
    batch_run_step: "第 {index} 步",
    batch_no_rollback: "只重试未完成的步骤，已执行的更改会保留。",
    batch_retry_note: "重试：只包含未成功的主机与步骤。",
    batch_trust_question: "该主机出示了 {algorithm} {fingerprint}。本次运行是否接受？",
    batch_trust_accept: "接受",
    batch_trust_decline: "拒绝",
    batch_proxy_question: "将要在本机执行 ProxyCommand：{command}",
    batch_count_steps: "{count} 个步骤",
    batch_exit: "退出码 {code}",
    batch_from_step: "从第 {step} 步开始",
    batch_no_targets: "请先选择主机，或选择一个包含主机的范围，再确认。",
    batch_reason_no_credential: "{host} 没有保存的登录信息，请先在主机表单中补上",
    batch_reason_missing_host: "保存的主机已不存在",
    batch_save_failed: "任务定义未能保存",
    batch_log_failed: "运行日志未能写入",
    batch_switch_library: "任务库",
    batch_switch_run: "本次运行",
    batch_switch_history: "历史",
    batch_switch_editor: "编辑中",
    batch_center_open: "批量任务",
    batch_center_open_hint: "编辑任务、查看本窗口的运行，或翻阅历史运行",
    batch_library_title: "已保存的任务",
    batch_library_empty_title: "还没有保存的任务",
    batch_library_empty_body: "在主机页选择主机并打开批量编辑器；保存会留下定义，确认后才会运行。",
    batch_library_new: "新建任务",
    batch_library_edit: "编辑",
    batch_library_delete: "删除",
    batch_library_delete_ask: "删除这个任务？它的历史运行仍会保留。",
    batch_library_delete_yes: "删除",
    batch_library_delete_no: "保留",
    batch_library_deleted: "任务已删除",
    batch_library_row_meta: "{hosts} 台主机 · {steps} 个步骤 · 并发 {concurrency}",
    batch_library_more: "还有 {count} 个任务未列出",
    batch_untitled: "未命名任务",
    batch_saved: "已保存，未运行任何命令",
    batch_save_draft: "保存任务",
    batch_step_up: "上移这一步",
    batch_step_down: "下移这一步",
    batch_history_title: "运行历史",
    batch_history_subtitle: "保存在本机的运行摘要。上次退出时未结束的运行会标为中断，且不会重放。",
    batch_history_empty: "还没有运行记录",
    batch_history_filter: "运行状态",
    batch_history_filter_any: "全部状态",
    batch_history_omitted: "另有 {count} 条较早运行未列出",
    batch_history_damaged: "这条记录无法读取",
    batch_history_open: "详情",
    batch_history_back: "全部运行",
    batch_history_no_host: "选择一台主机查看它的输出与时间线。",
    batch_history_when: "开始于 {time}",
    batch_history_hosts: "{done}/{total} 台主机已结束",
    batch_history_incomplete_log: "日志中暂无完整记录，请重新读取。",
    batch_history_output_unread: "这个主机的输出没有读到。",
    batch_history_output_unread_reason: "这个主机的输出没有读到：{reason}",
    batch_diagnostics_copy: "复制诊断",
    batch_diagnostics_copied: "诊断已复制，其中不含凭据",
    batch_run_background: "转入后台继续运行",
    batch_run_background_hint: "运行会继续；点击顶栏的活动指示可回到本页。",
    batch_indicator_running: "批量 {done}/{total}",
    batch_indicator_failed: "批量：{failed} 台失败",
    batch_run_save_failed: "运行记录未能写入",
    batch_retry_confirm: "重试只执行未成功的主机与步骤，不撤销已执行的内容。",
    batch_step_pending: "等待",
    batch_step_running: "执行中",
    batch_step_succeeded: "成功",
    batch_step_failed: "失败",
    batch_step_skipped: "跳过",
    batch_step_cancelled: "已取消",
    batch_step_already_done: "此前已完成",
    batch_step_interrupted: "已中断",
    batch_host_queued: "排队中",
    batch_host_connecting: "连接中",
    batch_host_running: "执行中",
    batch_host_waiting: "等待你确认",
    batch_host_succeeded: "成功",
    batch_host_failed: "失败",
    batch_host_cancelled: "已取消",
    batch_host_skipped: "已跳过",
    batch_host_interrupted: "已中断",
    field_clear: "清空",
    terminal_jump_bottom: "回到底部（{lines} 行）",
    terminal_jump_bottom_short: "回到底部",
    terminal_select_all: "全选",
    terminal_font_reset: "恢复默认字号（{size}px）",
    host_copy_target: "复制地址",
    home_quick_placeholder: "搜索已保存的主机，或输入 user@host:port 直接连接",
    home_quick_temporary: "连接到 {target}",
    home_quick_temporary_hint: "不保存 · 打开登录",
    home_quick_enter: "回车",
    home_enter_first_hint: "按回车连接这台主机 · ↑↓ 选择其他主机",
    home_more_ways: "更多开始方式",
    home_more_import_hint: "导入 ~/.ssh/config 中的主机",
    home_more_restore_hint: "从备份文件恢复主机、密钥和设置",
    home_more_quick: "快速连接",
    home_more_quick_hint: "仅连接一次，不保存主机",
    home_layout_grid: "卡片视图",
    home_layout_list: "列表视图",
    home_local_button: "本地终端",
    home_serial_section: "串口",
    home_serial_new: "新建串口连接",
    home_favorites_section: "收藏",
    home_card_more: "更多操作",
    home_sort_label: "排序",
    home_sort_saved: "保存顺序",
    home_sort_name: "名称",
    home_sort_recent: "最近连接时间",
    home_filter: "筛选与排序",
    home_sidebar_collapse: "收起侧栏",
    home_sidebar_expand: "展开侧栏",
    home_favorites_empty: "还没有收藏",
    home_favorites_empty_hint: "在主机上点星标，它就会出现在这里。",
    favorite_add: "加入收藏",
    favorite_remove: "取消收藏",
    favorite_add_named: "收藏 {name}",
    favorite_remove_named: "取消收藏 {name}",
    favorite_added: "已加入收藏",
    favorite_removed: "已取消收藏",
    terminal_more: "更多终端工具",
    session_connecting_card_hint: "连接建立后，终端会在这里打开。",
    banner_reconnecting: "正在重新连接 {target}\u{2026}",
    banner_cancel: "取消",
    banner_dismiss: "关闭（Esc）",
    banner_diagnostic: "诊断信息",
    banner_copy_diagnostic: "复制诊断",
    palette_host_jumps: "{count} 个跳板",
    palette_host_jumps_one: "1 个跳板",
    palette_host_proxy_command: "代理命令",
    hosts_group_empty_body: "这个分组下还没有保存的连接。",
    hosts_delete_selected: "删除所选",
    hosts_delete_selected_title: "删除所选的 {count} 条连接？",
    hosts_delete_selected_body: "只移除本机保存的这些连接，已打开的会话和远端文件不受影响。",
    hosts_deleted_many: "已删除 {count} 条连接",
    host_jump_keys: "↑↓ 选择 · Enter 添加 · Esc 关闭",
    host_jump_list_keys: "↑↓ 选择 · {alt}↑↓ 移动 · Delete 移除",
    host_jump_none_saved: "没有可添加的已保存 SSH 主机。",
    pane_zoomed: "已放大",
    focus_mode_enter: "专注视图",
    focus_mode_exit: "退出专注视图",
    pane_divider_reset_hint: "拖动调整比例 · 双击平分窗格",
    desktop_pan_hint: "按住 Shift 滚动可平移画面",
    toast_dismiss: "关闭通知",
    files_go_to_path: "前往路径\u{2026}",
    files_go_to_title: "前往文件夹",
    files_go_to_action: "打开文件夹",
    transfers_clear_finished: "清理记录",
    transfers_cancel_all: "全部取消",
    transfers_retry_failed: "重试全部失败",
    transfers_overwrite_keep_all: "全部保留",
    transfers_overwrite_replace_all: "全部替换",
    files_show_hidden: "显示隐藏文件",
    files_hide_hidden: "不显示隐藏文件",
    files_drag_items: "{count} 项",
    files_dock_divider_hint: "拖拽调整宽度 · 双击重置",
    drop_unsupported_items: "部分拖入条目无法上传。",
    fwd_missing_host: "规则 {rule}：主机 {host} 未保存，因此该规则未启动",
    batch_output_copy: "复制输出",
    batch_output_copied: "输出已复制",
    batch_run_in_progress_refusal: "当前窗口已有正在运行的批量任务；请等待结束或返回查看。",
    batch_filter_all: "全部",
    batch_filter_failed: "失败",
    batch_filter_waiting: "待确认",
    batch_filter_running: "运行中",
    batch_filter_done: "已完成",
    batch_filter_trust: "待信任",
    batch_pending_trust_jump: "{count} 台待信任",
    batch_library_search: "搜索已保存任务\u{2026}",
    batch_history_search: "搜索任务名、ID、主机名或地址\u{2026}",
    batch_run_search: "按主机名或地址搜索主机\u{2026}",
    batch_filtered_empty: "没有匹配项。",
    batch_clear_filters: "清除筛选",
    batch_output_expand: "展开",
    batch_output_collapse: "收起",
    batch_step_from_snippet: "插入快捷命令",
    snippet_search_placeholder: "搜索快捷命令\u{2026}",
    snippet_search_empty: "没有匹配的快捷命令。",
    snippet_keys_hint: "↑↓ 选择 · Enter 填入 · {run_key} 执行 · {new_key} 新建 · F2 编辑 · Esc 关闭",
    quick_address_placeholder: "host.example.com 或 deploy@host:2222",
    settings_reset_default: "重置",
    sync_unsaved_changes: "有未保存的修改——请先点击保存再同步",
    host_move_to_group: "移动到分组\u{2026}",
    hosts_move_single_title: "将“{name}”移动到分组",
    host_open_files: "打开文件（SFTP）",
    hosts_group_new_host_here: "在此分组新建主机",
    hosts_group_new_subgroup: "新建子分组",
    terminal_jump_bottom_new: "有新输出 \u{00b7} 回到底部（{lines} 行）",
    terminal_open_link: "打开链接",
    terminal_copy_link: "复制链接",
    terminal_link_refused_scheme: "未打开 {scheme}: 链接",
    terminal_link_refused_malformed: "链接地址无法使用，未打开",
    terminal_link_refused_remote_file: "未打开其他计算机（{host}）上的文件",
    terminal_log_start: "开始记录",
    terminal_log_history: "会话记录…",
    terminal_log_stop: "停止记录",
    terminal_log_started: "正在记录到 {name}",
    terminal_log_stopped: "会话日志已保存：{name}",
    terminal_log_failed: "会话日志已停止：无法写入 {name}",
    terminal_log_start_failed: "无法开始记录会话",
    terminal_log_dropped: "磁盘写入跟不上，有 {bytes} 字节未写入。",
    terminal_log_indicator: "记录中",
    notify_command_done: "命令已完成 · {session}",
    notify_command_failed: "命令失败（退出码 {code}）· {session}",
    notify_command_ended: "命令已结束 · {session}",
    notify_command_unnamed: "一条命令",
    notify_command_body: "{command}\n运行了 {seconds} 秒",
    notify_held_back: "\n（另有 {count} 条未显示）",
    settings_desktop_notify: "桌面通知",
    settings_desktop_notify_hint: "仅在终端不在前台时显示，每个终端 10 秒内最多 3 条。通知会包含程序给出的文字或命令行。",
    settings_notify_program: "程序请求的通知",
    settings_notify_long: "长命令完成",
    settings_notify_threshold: "{seconds} 秒",
    terminal_clear_scrollback: "清空终端与回滚",
    terminal_snippets_menu: "代码片段\u{2026}",
    snippet_palette_aliases: "代码片段",
    session_global_forwards: "全部端口转发\u{2026}",
    host_discard_prompt: "放弃未保存的修改？",
    host_discard_keep: "继续编辑",
    host_discard_confirm: "放弃",
    picker_search_keys: "搜索密钥\u{2026}",
    picker_search_credentials: "搜索共享密码\u{2026}",
    picker_no_match: "无匹配项",
    clear_filter: "清除筛选",
    new_terminal: "新建终端",
    workspace_return: "返回主机与工作区",
};

/// The redesigned-shell strings of the current language.
#[must_use]
pub fn ux() -> &'static UxStrings {
    ux_for(Locale::current())
}

/// The redesigned-shell strings of one language, for wording that has to be produced
/// for a language the caller names rather than for the one on screen.
#[must_use]
pub fn ux_for(locale: Locale) -> &'static UxStrings {
    match locale {
        Locale::English => &ENGLISH_UX,
        Locale::Chinese => &CHINESE_UX,
    }
}

// ---------------------------------------------------------------------------
// Backup export and import (R5, R6, R9)
// ---------------------------------------------------------------------------

/// Declares [`BackupStrings`] and its two tables from one list, so a phrase cannot be
/// added in one language and forgotten in the other.
macro_rules! backup_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the backup export and import in the settings' data category.
        pub struct BackupStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl BackupStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The backup strings in English.
        pub static ENGLISH_BACKUP: BackupStrings = BackupStrings { $($field: $en,)* };
        /// The backup strings in Chinese.
        pub static CHINESE_BACKUP: BackupStrings = BackupStrings { $($field: $zh,)* };
    };
}

backup_strings! {
    /// Settings row: export a backup
    settings_export: "Export backup", "导出备份";
    /// Under that row
    settings_export_hint: "Saves hosts, groups, forwards, commands and preferences to one file",
        "把主机、分组、转发、常用命令和偏好保存到一个文件";
    /// Settings row: import a backup
    settings_import: "Import backup", "导入备份";
    /// Under that row
    settings_import_hint: "Previews a backup file, then merges it or replaces this computer's data",
        "先预览备份文件，再合并或覆盖本机数据";
    /// The button of the export row
    export_open: "Export…", "导出…";
    /// The button of the import row
    import_open: "Choose file…", "选择文件…";
    /// Home first-run card: restore from a backup
    home_restore: "Restore from backup", "从备份恢复";
    /// Title of the export dialog
    export_title: "Export backup", "导出备份";
    /// What the export holds
    export_intro: "Includes connections, groups, port forwards, commands, notes, AI provider settings, trusted hosts and preferences. External key files are referenced by path.",
        "包含连接、分组、端口转发、常用命令、笔记、AI 提供商设置、已信任主机和偏好设置。外部私钥文件仅记录路径。";
    /// The three mutually exclusive export scopes
    export_data_only: "Data only", "仅数据";
    export_include_secrets: "With passwords", "含连接密码";
    /// About exporting remembered passwords
    export_secrets_hint: "Saved connection passwords are encrypted with this passphrase. Keep it for restoring the backup. Shellune can’t recover it.",
        "已保存的连接密码将使用以下口令加密。恢复备份时需要输入该口令，丢失后无法找回。";
    /// About the data-only option
    export_no_secrets: "Saved passwords and the vault will be left out.", "不导出已保存的密码和密码库。";
    /// Label of the passphrase field
    passphrase: "Passphrase", "口令";
    /// Label of the confirmation field
    passphrase_confirm: "Confirm passphrase", "确认口令";
    /// Export refused: no passphrase
    passphrase_required: "Enter a passphrase to protect the passwords", "请输入用于保护密码的口令";
    /// Export refused: the two differ
    passphrase_mismatch: "The two passphrases are not the same", "两次输入的口令不一致";
    /// The export button
    export_choose: "Choose where to save…", "选择保存位置…";
    /// Export finished
    export_done: "Backup saved", "备份已保存";
    /// Where it went
    export_done_path: "Saved to {path}", "已保存到 {path}";
    /// How many passwords it holds
    export_done_secrets: "{count} saved passwords are in the file, encrypted", "文件中包含 {count} 个已加密的密码";
    /// It holds none
    export_done_no_secrets: "The file holds no password", "文件中不含任何密码";
    /// The passwords that could not be read
    export_unreadable: "The credential store could not read the passwords of these connections, so they are not in the file:",
        "凭据库无法读取以下连接的密码，因此未写入文件：";
    /// The passwords the credential store does not have
    export_missing: "These connections are marked as remembering a password, but the credential store has none for them, so it is not in the file:",
        "以下连接标记为记住密码，但凭据库中没有对应的密码，因此未写入文件：";
    /// Export failed
    export_failed: "The backup could not be saved", "备份未能保存";
    /// Close a finished dialog
    close: "Close", "关闭";
    /// Leave a dialog
    cancel: "Cancel", "取消";
    /// Title of the import dialog
    import_title: "Import backup", "导入备份";
    /// The file was refused
    import_refused: "This file cannot be imported. Nothing on this computer was changed.",
        "无法导入这个文件，本机数据没有任何改动。";
    /// Ask for the passphrase
    import_locked: "This backup holds encrypted passwords. Enter the passphrase it was exported with.",
        "这个备份包含加密的密码，请输入导出时设置的口令。";
    /// Open the passwords
    import_unlock: "Unlock", "解锁";
    /// Go on without them
    import_skip_secrets: "Import without passwords", "不导入密码";
    /// Wrong passphrase
    wrong_passphrase: "The passphrase is wrong, or the file was changed after it was exported.",
        "口令错误，或文件在导出后被改动过。";
    /// Where the file came from
    import_source: "Made on {platform} by Shellune {version}, {date}", "由 {platform} 上的 Shellune {version} 于 {date} 生成";
    /// Count row: connections
    preview_hosts: "Connections", "连接";
    /// Count row: groups
    preview_groups: "Groups", "分组";
    /// Count row: forwards
    preview_forwards: "Port forwards", "端口转发";
    /// Count row: saved commands
    preview_snippets: "Saved commands", "常用命令";
    /// Count row: runbook notes
    preview_notes: "Runbook notes", "运维笔记";
    /// Count row: AI providers
    preview_ai_providers: "AI providers", "AI 提供商";
    /// Count row: trusted keys
    preview_known_hosts: "Trusted server keys", "已信任的服务器指纹";
    /// Count row: preferences
    preview_preferences: "Preferences", "偏好设置";
    /// Count row: passwords
    preview_secrets: "Saved passwords", "已保存的密码";
    /// One count row's changes
    preview_change: "{added} new · {updated} changed · {removed} removed", "新增 {added} · 更新 {updated} · 删除 {removed}";
    /// Nothing of this kind changes
    preview_unchanged: "No change", "无变化";
    /// Preferences change
    preview_preferences_changed: "Will change", "将会更改";
    /// Including the keys
    preview_keymap_changed: "Will change, including this computer's shortcuts", "将会更改，包括本机快捷键";
    /// Passwords to save
    preview_secrets_count: "{count} will be saved on this computer", "将在本机保存 {count} 个";
    /// No password in the file
    preview_secrets_none: "None in the file", "文件中没有";
    /// Passwords skipped
    preview_secrets_skipped: "Not imported", "不导入";
    /// Private keys missing here
    preview_missing_keys: "These private key files are not on this computer. The connections are imported; choose the key again before connecting:",
        "以下私钥文件在本机不存在。连接仍会导入，连接前请重新选择私钥：";
    /// The path came from another machine
    preview_key_from: "path from {platform}", "{platform} 上的路径";
    /// The passwords a plan removes, counted
    preview_secrets_forget: "{count} saved on this computer will be removed", "将从本机移除 {count} 个";
    /// The passwords a plan removes, named
    preview_forget_names: "Passwords that will be removed from this computer, because their connection is removed or no longer signs in with one:",
        "以下连接的密码将从本机移除，因为连接被删除或不再使用密码登录：";
    /// One server whose trusted key differs
    preview_trust_line: "{server}: this computer {local}, file {file}", "{server}：本机 {local}，文件 {file}";
    /// Paths taken from another platform
    preview_fallbacks: "The file has no paths of this computer for these connections, so the ones from {platform} are used. Check them before connecting:",
        "文件中没有这些连接在本机的路径，因此沿用 {platform} 上的路径。连接前请确认：";
    /// Trusted keys that differ
    preview_trust_conflicts: "{count} servers have a different trusted key in the file. Merge keeps this computer's, replace uses the file's.",
        "{count} 台服务器在文件中的已信任指纹与本机不同。合并时保留本机的，覆盖时使用文件中的。";
    /// Label of the mode choice
    mode_label: "How to apply", "应用方式";
    /// Merge
    mode_merge: "Merge", "合并";
    /// Replace
    mode_replace: "Replace", "覆盖";
    /// What merge does
    mode_merge_hint: "The file's version of a record wins; records only on this computer are kept.",
        "同一条记录以文件为准，只在本机存在的记录会保留。";
    /// What replace does
    mode_replace_hint: "Use the backup as the new local data. Check the removals above before continuing.",
        "用备份数据替换本地记录。请先核对上方将要删除的内容。";
    /// The second question of a replace
    replace_confirm: "Replace local data? Records missing from the backup will be removed. Shellune will save a snapshot first.",
        "确认覆盖本机数据？备份中没有的本地记录将被删除。Shellune 会先保存当前数据的快照。";
    /// Apply a merge
    apply_merge: "Merge and import", "合并导入";
    /// Impact on AI credentials shown alongside the data changes.
    preview_ai_forget: "{count} saved provider API key(s) will be removed from this device.", "将从本机移除 {count} 个已保存的提供商 API 密钥。";
    /// Ask to replace
    apply_replace: "Replace…", "覆盖…";
    /// Really replace
    apply_replace_confirm: "Confirm replace", "确认覆盖";
    /// The file changes nothing
    preview_nothing: "This computer already has everything in the file.", "本机已包含文件中的全部内容。";
    /// Import finished
    import_done: "Backup imported", "备份已导入";
    /// The passwords saved by the import
    import_done_secrets: "{count} passwords were saved on this computer.", "已在本机保存 {count} 个密码。";
    /// The passwords the credential store would not remove
    import_not_forgotten: "The credential store would not remove the passwords of these connections. Nothing uses them any more:",
        "凭据库未能移除以下连接的密码，它们已不再被使用：";
    /// What it did
    import_done_body: "The lists and preferences now show the imported data. The previous data was copied to {path}.",
        "列表和偏好已更新为导入后的数据。原数据已复制到 {path}。";
    /// It did nothing
    import_done_nothing: "Nothing needed to change.", "无需任何更改。";
    /// Not a backup
    error_not_backup: "This is not a Shellune backup file.", "这不是 Shellune 备份文件。";
    /// A newer build made it
    error_newer: "A newer Shellune made this backup (format {found}; this version reads up to {supported}). Update Shellune to import it.",
        "这个备份由更新版本的 Shellune 生成（格式 {found}，当前版本最多支持 {supported}），请先更新 Shellune。";
    /// A newer build made one data set inside it (R7)
    error_newer_dataset: "A newer Shellune wrote the {dataset} in this backup (format {found}; this version reads up to {supported}). Update Shellune to import it.",
        "这个备份中的{dataset}由更新版本的 Shellune 生成（格式 {found}，当前版本最多支持 {supported}），请先更新 Shellune。";
    /// A data file on this computer was written by a newer build (R7)
    error_local_newer: "The {dataset} on this computer were written by a newer Shellune (format {found}; this version reads up to {supported}). Nothing was changed; update Shellune first.",
        "本机的{dataset}由更新版本的 Shellune 生成（格式 {found}，当前版本最多支持 {supported}）。没有做任何修改，请先更新 Shellune。";
    /// Damaged
    error_corrupt: "The backup file is damaged.", "备份文件已损坏。";
    /// Could not read the file
    error_read: "The file could not be read.", "无法读取这个文件。";
    /// Could not write the file
    error_write: "The file could not be written.", "无法写入这个文件。";
    /// This machine's data could not be read
    error_local: "The data on this computer could not be read.", "无法读取本机数据。";
    /// The data changed after the preview
    error_changed: "The data on this computer changed after the preview. The preview was refreshed; check it and apply again.",
        "预览之后本机数据发生了变化。预览已刷新，请确认后再次应用。";
    /// The snapshot failed
    error_snapshot: "A copy of the current data could not be made, so nothing was changed.",
        "无法先保存当前数据的副本，因此没有做任何更改。";
    /// Applying stopped
    error_apply: "Applying stopped part way.", "应用中途失败。";
    /// And was undone
    error_apply_restored: "The previous data was put back.", "已恢复原来的数据。";
    /// And was not fully undone
    error_apply_not_restored: "The previous data could not be put back completely; a copy is in {path}.",
        "原来的数据未能完全恢复，副本在 {path}。";
    /// Encrypting failed
    error_encrypt: "The passwords could not be encrypted.", "无法加密密码。";
    /// What went wrong, in the storage layer's words
    error_detail: "Details: {reason}", "详情：{reason}";
    /// Unlocking an import with an empty passphrase
    import_passphrase_required: "Enter the passphrase this backup was exported with",
        "请输入导出这个备份时设置的口令";
    /// A host whose private key file is not on this computer (list row chip)
    host_key_missing: "Key file not found on this computer", "本机未找到该私钥文件";
    /// The chip's tooltip, naming the path
    host_key_missing_tip: "{path} does not exist on this computer. Choose the key again before connecting.",
        "本机不存在 {path}，连接前请重新选择私钥。";
    /// Exporting is running in the background
    export_running: "Saving the backup…", "正在保存备份…";
    /// Unlocking or applying is running in the background
    import_running: "Working…", "正在处理…";
    /// Include the vault in the export
    export_include_vault: "With vault", "含完整密码库";
    /// Why the sync passphrase is asked for
    export_vault_hint: "Keys, passwords and trust records are protected by the sync passphrase. Keep it for restoring this backup.",
        "密钥、密码和信任记录将使用同步口令加密。请妥善保管口令，恢复备份时需要用到。";
    /// The saved sync passphrase is used, no field is drawn
    export_vault_saved: "Using the saved sync passphrase.", "使用已保存的同步口令。";
    /// Field label when no sync passphrase is saved yet
    export_vault_passphrase: "Sync passphrase", "同步口令";
    /// Confirmation field label
    export_vault_confirm: "Repeat the sync passphrase", "重复输入同步口令";
    /// Refusal: the two fields differ
    export_vault_mismatch: "The two passphrases do not match.", "两次输入的口令不一致。";
    /// Refusal: no passphrase and none saved
    export_vault_required: "Enter the sync passphrase; it also becomes the one your other devices use.",
        "请输入同步口令；它也会成为其他设备使用的口令。";
    /// What the export wrote, with the vault in it
    export_done_vault: "The backup carries the encrypted vault.", "备份已包含加密的密码库。";
    /// The vault could not be opened for the export
    export_vault_locked: "The vault could not be opened on this device, so it could not be included.",
        "无法在此设备上打开密码库，因此无法包含它。";
    /// Import stage: the file carries the encrypted vault and asks for the passphrase
    import_vault_locked: "This backup carries the encrypted vault. Enter the sync passphrase it was sealed with.",
        "这个备份包含加密的密码库，请输入密封时使用的同步口令。";
    /// Preview row: what the vault part holds
    preview_vault: "Vault", "密码库";
    /// Preview line: the vault part's records and trust
    preview_vault_line: "{keys} keys, {passwords} passwords, {trust} trusted identities",
        "{keys} 把密钥、{passwords} 条密码、{trust} 条信任记录";
    /// Preview line: the vault part replaces this device's vault
    preview_vault_replace: "The backup replaces the local vault’s keys, shared passwords and trust records, even when merging.",
        "即使选择合并，备份也会替换本机密码库中的密钥、共享密码和信任记录。";
    /// Applied: the vault was restored
    import_done_vault: "The vault was restored with all of its records and trust.",
        "密码库已连同全部记录与信任恢复。";
}

/// The backup strings of one language.
#[must_use]
pub fn backup_for(locale: Locale) -> &'static BackupStrings {
    match locale {
        Locale::English => &ENGLISH_BACKUP,
        Locale::Chinese => &CHINESE_BACKUP,
    }
}

impl BackupStrings {
    /// The language this table is written in, so a sentence built from it names a
    /// data set in the same language (R7).
    #[must_use]
    pub fn locale(&self) -> Locale {
        if std::ptr::eq(self, &CHINESE_BACKUP) {
            Locale::Chinese
        } else {
            Locale::English
        }
    }
}

/// A data set as a person names it, by the key the storage layer and the sync
/// engine use for it (`hosts`, `snippets`...), in `locale` (R7). A key this build
/// does not know is shown as it is.
#[must_use]
pub fn dataset_name(key: &str, locale: Locale) -> String {
    dataset_name_in(key, sync_for(locale))
}

/// [`dataset_name`] in the language of one sync table.
#[must_use]
pub fn dataset_name_in(key: &str, strings: &SyncStrings) -> String {
    match key {
        "hosts" => strings.doc_hosts,
        "groups" => strings.doc_groups,
        "forwards" => strings.doc_forwards,
        "snippets" => strings.doc_snippets,
        "notes" => strings.doc_notes,
        "ai_providers" => strings.doc_ai_providers,
        "known_hosts" => strings.doc_trust,
        "preferences" => strings.doc_preferences,
        other => return other.replace('_', " "),
    }
    .to_owned()
}

/// Several data set names as one list in `locale`.
#[must_use]
pub fn dataset_list(keys: &[&str], locale: Locale) -> String {
    let separator = match locale {
        Locale::English => ", ",
        Locale::Chinese => "、",
    };
    keys.iter()
        .map(|key| dataset_name(key, locale))
        .collect::<Vec<_>>()
        .join(separator)
}

// ---------------------------------------------------------------------------
// WebDAV sync (R7, R8, R9, R10)
// ---------------------------------------------------------------------------

/// Declares [`SyncStrings`] and its two tables from one list, so a phrase cannot be
/// added in one language and forgotten in the other.
macro_rules! sync_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the sync settings, the conflict dialog and the sync marker.
        pub struct SyncStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl SyncStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The sync strings in English.
        pub static ENGLISH_SYNC: SyncStrings = SyncStrings { $($field: $en,)* };
        /// The sync strings in Chinese.
        pub static CHINESE_SYNC: SyncStrings = SyncStrings { $($field: $zh,)* };
    };
}

sync_strings! {
    /// Settings category and its one page
    settings_title: "Sync", "同步";
    /// Under the page title
    settings_hint: "Keeps hosts, groups, favourites, saved commands, forwards, trusted keys and preferences the same on every computer through one WebDAV folder.",
        "通过一个 WebDAV 文件夹，让每台电脑上的主机、分组、收藏、常用命令、转发、已信任指纹和偏好保持一致。";
    /// Field: the server address
    url: "Server address", "服务器地址";
    /// Under it
    url_hint: "The WebDAV address of your account", "WebDAV 账户地址";
    /// Field: the user name
    username: "User name", "用户名";
    /// Field: the password
    password: "Password", "密码";
    /// Under it
    password_hint: "Kept in the system credential store, never in a file", "保存在系统凭据库中，不写入任何文件";
    /// Placeholder of a secret that is already saved
    secret_saved: "Saved, leave empty to keep it", "已保存，留空则保持不变";
    /// Field: the remote folder
    remote_dir: "Folder", "远端目录";
    /// Under it
    remote_dir_hint: "The folder on the server that holds the data file", "服务器上存放数据文件的文件夹";
    /// Switch: automatic sync
    auto: "Automatic sync", "自动同步";
    /// Under it
    auto_hint: "Pulls when Shellune starts and every 15 minutes, and uploads a few seconds after a change",
        "启动时和每 15 分钟从云端拉取，修改后几秒内自动上传";
    /// A switch that is on
    on: "On", "开";
    /// A switch that is off
    off: "Off", "关";
    /// Switch: encrypt synced vault with separate sync passphrase
    separate_passphrase: "Encrypt vault with separate sync passphrase", "使用独立同步口令加密密码库";
    /// Under it
    separate_passphrase_hint: "Only the sync passphrase below can decrypt the synced vault. Your WebDAV password cannot unlock it.",
        "只用下方的同步口令加密密码库，WebDAV 登录密码无法解密。";
    /// Field: the sync passphrase
    passphrase: "Sync passphrase", "同步口令";
    /// Under it
    passphrase_hint: "Required when the WebDAV account has no password or when separate sync passphrase encryption is enabled. Kept in this computer's credential store.",
        "在 WebDAV 账户没有密码或开启独立同步口令加密时必填；保存在本机凭据库中。";
    /// Saving refused: no passphrase (passwordless WebDAV)
    passphrase_required: "The WebDAV account has no password; enter a sync passphrase to encrypt the saved passwords",
        "WebDAV 账户没有密码，请输入用于加密已保存密码的同步口令";
    /// Saving refused: separate sync passphrase mode enabled without passphrase
    separate_passphrase_required: "Separate sync passphrase is enabled; enter a sync passphrase to encrypt the vault",
        "已开启独立同步口令，请输入用于加密密码库的同步口令";
    /// Switch: explicit confirmation for non-loopback plaintext HTTP
    allow_insecure_http: "Allow unencrypted HTTP for this server", "允许向此服务器使用明文 HTTP";
    /// Under it
    allow_insecure_http_hint: "Plaintext HTTP exposes WebDAV credentials and metadata on the network. Enable only if you explicitly accept this risk.",
        "明文 HTTP 会在网络中暴露 WebDAV 凭据和元数据。仅在你明确知晓并接受此风险时开启。";
    /// Saving refused: non-loopback HTTP not confirmed
    insecure_http_required: "Refused: \"{host}\" uses unencrypted http://. Confirm the risk toggle below or switch to https://.",
        "已拒绝：“{host}”使用未加密的 http://。请先开启下方风险确认开关，或改用 https://。";
    /// Persistent warning banner when non-loopback HTTP is confirmed
    insecure_http_warning: "Warning: syncing with \"{host}\" over unencrypted http://. Credentials and metadata are sent in plaintext.",
        "警告：当前正通过未加密的 http:// 与“{host}”同步，凭据和元数据将以明文传输。";
    /// Refused: no address
    url_required: "Enter the server address first", "请先输入服务器地址";
    /// Refused: nothing saved yet
    not_configured: "Save the server first", "请先保存服务器设置";
    /// Button: save the settings
    save: "Save", "保存";
    /// Saved
    saved: "Sync settings saved", "同步设置已保存";
    /// Not saved
    save_failed: "The sync settings could not be saved", "同步设置未能保存";
    /// Button: test the connection
    test: "Test connection", "测试连接";
    /// While testing
    testing: "Testing…", "正在测试…";
    /// The test passed
    test_ok: "Connected. The folder can be written.", "连接成功，目录可写入。";
    /// The test failed
    test_failed: "Connection test failed:", "测试连接失败：";
    /// Button: upload now
    upload: "Upload now", "立即上传";
    /// Button: pull from the cloud
    pull: "Pull from cloud", "从云端拉取";
    /// Button: open the conflict question again
    resolve: "Resolve conflict…", "处理冲突…";
    /// Label of the status line
    status_label: "Last sync:", "上次同步：";
    /// Never synced
    status_never: "Not synced yet", "尚未同步";
    /// Not set up
    status_not_configured: "Not set up. Nothing is sent until a server is saved.", "未配置。保存服务器之前不会发送任何请求。";
    /// A sync is running
    status_running: "Syncing…", "正在同步…";
    /// One status: nothing to do
    result_up_to_date: "Up to date", "已是最新";
    /// One status: uploaded
    result_uploaded: "Uploaded", "已上传";
    /// One status: pulled
    result_pulled: "Pulled from the cloud", "已从云端拉取";
    /// One status: conflict
    result_conflict: "Conflict, waiting for your choice", "有冲突，等待选择";
    /// One status: failed
    result_failed: "Failed: {reason}", "失败：{reason}";
    /// Under a failure
    retry_note: "Your changes are saved on this computer. Sync tries again by itself in a few minutes, and after the next change.",
        "本地修改已保存。同步会在几分钟内自动重试，下次修改后也会重试。";
    /// Toast: uploaded
    toast_uploaded: "Uploaded to the cloud", "已上传到云端";
    /// Toast: pulled
    toast_pulled: "Synced from the cloud", "已从云端同步";
    /// Toast: both sides changed, one only by connecting; merged without asking
    toast_merged: "Synced; recent connections were merged", "已同步，已自动合并最近连接";
    /// Toast: nothing to do
    toast_up_to_date: "Already up to date", "已是最新";
    /// Toast: failed
    toast_failed: "Sync failed", "同步失败";
    /// After a pull: trusted keys replaced
    pull_trust: "{count} servers had a different trusted key; the cloud's is used now.",
        "{count} 台服务器的已信任指纹与云端不同，现已使用云端的。";
    /// After a pull: passwords that could not be removed
    pull_not_forgotten: "{count} passwords no longer used could not be removed from the credential store.",
        "{count} 个已不再使用的密码未能从凭据库移除。";
    /// Top bar marker: failed
    marker_failed: "Sync failed", "同步失败";
    /// Top bar marker: conflict
    marker_conflict: "Sync conflict", "同步冲突";
    /// The marker's tooltip
    marker_hint: "Open the sync settings", "打开同步设置";
    /// Conflict dialog title
    conflict_title: "Sync conflict", "同步冲突";
    /// Both changed
    conflict_intro: "This computer and the cloud both changed since the last sync. Nothing was overwritten. Choose which one to keep.",
        "自上次同步以来，本机和云端都有修改。两边都还没有被覆盖，请选择保留哪一边。";
    /// First sync, both hold data
    conflict_first: "The cloud already holds Shellune data that differs from this computer's. Nothing was overwritten. Choose which one to keep.",
        "云端已有与本机不同的 Shellune 数据。两边都还没有被覆盖，请选择保留哪一边。";
    /// Where the cloud data came from
    conflict_source: "Cloud data written on {platform} by Shellune {version}, {date}",
        "云端数据由 {platform} 上的 Shellune {version} 于 {date} 写入";
    /// What "use cloud" does
    conflict_remote_hint: "Use cloud data: this computer's data is replaced; a copy is kept in its snapshots folder first.",
        "以云端为准：本机数据会被替换，替换前先在本机快照文件夹保存一份。";
    /// What "use local" does
    conflict_local_hint: "Use this computer's data: the cloud file is replaced; a copy of it is kept in this computer's snapshots folder first.",
        "以本机为准：云端文件会被替换，替换前先把云端文件保存到本机快照文件夹。";
    /// What cancel does
    conflict_cancel_hint: "Cancel: nothing changes, and the conflict stays until you choose.",
        "取消：两边都不变，冲突会保留到你做出选择。";
    /// Button: use the cloud
    use_remote: "Use cloud data", "以云端为准";
    /// Button: use this computer
    use_local: "Use this computer's data", "以本机为准";
    /// Button: cancel
    cancel: "Cancel", "取消";
    /// Refused sign-in
    error_auth: "Authentication failed: the server refused the user name or password.",
        "认证失败：服务器拒绝了用户名或密码。";
    /// No answer
    error_unreachable: "The server could not be reached.", "无法连接到服务器。";
    /// Folder not writable
    error_not_writable: "The folder \"{path}\" cannot be written.", "目录“{path}”不可写入。";
    /// Bad address
    error_address: "The server address cannot be used.", "服务器地址无效。";
    /// Plaintext non-loopback HTTP was not confirmed
    error_insecure_http: "Refused to connect over unencrypted http:// to \"{host}\" until you confirm the risk in Sync settings.",
        "已拒绝通过未加密的 http:// 连接“{host}”，请先在同步设置中确认明文传输风险。";
    /// Remote vault could not be decrypted with the current sync secret
    error_vault_passphrase: "The cloud vault could not be decrypted: the sync passphrase does not match, or a separate sync passphrase is required.",
        "无法解密云端密码库：同步口令不匹配，或需要开启并输入独立同步口令。";
    /// Another HTTP failure
    error_server: "The server answered with an error.", "服务器返回了错误。";
    /// Not set up
    error_not_configured: "Sync is not set up.", "尚未配置同步。";
    /// sync.json problem
    error_settings: "The sync settings could not be read or written.", "无法读取或写入同步设置。";
    /// Keyring problem
    error_credentials: "The credential store could not be read.", "无法读取系统凭据库。";
    /// No passphrase saved
    error_passphrase_missing: "Syncing passwords is on, but no sync passphrase is saved on this computer.",
        "已开启同步密码，但本机没有保存同步口令。";
    /// Another passphrase in the cloud
    error_remote_passphrase: "The passwords in the cloud are encrypted with another sync passphrase.",
        "云端的密码使用了不同的同步口令加密。";
    /// Cloud file unusable
    error_remote_document: "The data file in the cloud cannot be used.", "云端的数据文件无法使用。";
    /// Nothing to pull
    error_nothing_in_cloud: "There is no Shellune data in the cloud yet.", "云端还没有 Shellune 数据。";
    /// Local data problem
    error_local: "The data on this computer could not be read or written.", "无法读取或写入本机数据。";
    /// Kept changing
    error_busy: "The data kept changing during the sync; it will be tried again.",
        "同步过程中数据一直在变化，稍后会重试。";
    /// Detail suffix
    error_detail: "Details: {reason}", "详情：{reason}";
    /// A failure kept from an earlier run whose reason this build does not know
    error_last_failed: "The last sync failed.", "上次同步失败。";
    /// Toast: edits made while data arrived could not all be kept
    held_dropped: "Some changes could not be combined with the synced data",
        "部分修改无法与同步来的数据合并";
    /// Its detail
    held_dropped_detail: "The data from the sync was kept for: {list}. Make those changes again.",
        "以下内容保留了同步来的数据：{list}。请重新进行这些修改。";
    /// Toast: edits made while data arrived could not be written
    held_failed: "Changes made during the sync could not be saved", "同步期间的修改未能保存";
    /// Toast: a close waits until the edits held during a sync are written
    exit_waits: "Saving your changes before closing", "正在保存修改，随后关闭";
    /// Its detail
    exit_waits_detail: "Shellune closes as soon as the sync in progress ends and your changes are on disk.",
        "当前同步结束、修改写入本机后，Shellune 会自动关闭。";
    /// Toast: the waiting close was called off because some edits were not kept
    exit_stopped: "Shellune stayed open so you can redo those changes",
        "Shellune 未关闭，以便你重新进行这些修改";
    /// Data document: hosts
    doc_hosts: "hosts", "主机";
    /// Data document: groups
    doc_groups: "groups", "分组";
    /// Data document: forwards
    doc_forwards: "port forwards", "端口转发";
    /// Data document: saved commands
    doc_snippets: "saved commands", "常用命令";
    /// Data document: runbook notes
    doc_notes: "runbook notes", "运维笔记";
    /// Data document: AI providers
    doc_ai_providers: "AI providers", "AI 提供商";
    /// Data document: trusted keys
    doc_trust: "trusted keys", "已信任指纹";
    /// Data document: preferences
    doc_preferences: "preferences", "偏好";
    /// Vault conflict dialog title
    vault_conflict_title: "Vault conflicts", "密码库冲突";
    /// Vault conflict dialog intro
    vault_conflict_intro: "Both sides changed these vault records differently. Nothing has been applied; each record is decided on its own, and the vault stays as it is until every one is answered.",
        "两端对以下密码库记录做了不同修改。目前没有应用任何内容；每条记录单独决定，全部答复之前密码库保持不变。";
    /// One record conflict, both sides changed it
    vault_record_label: "{name} \u{b7} changed {count} times", "{name} · 修改了 {count} 次";
    /// One record conflict, one side deleted it
    vault_record_deleted_label: "{name} \u{b7} deleted on this device", "{name} · 此设备已删除";
    /// One trust conflict
    vault_trust_label: "{host}:{port} \u{b7} trusted identity", "{host}:{port} · 信任身份";
    /// Caption of a side: which device wrote it
    vault_side_device: "{device} \u{b7} {count} changes", "{device} · {count} 次修改";
    /// Caption of a side: deleted
    vault_side_deleted: "deleted", "已删除";
    /// Caption of a side: a fingerprint, as the trust conflict shows it
    vault_side_fingerprint: "{algorithm} \u{b7} {fingerprint}", "{algorithm}，指纹 {fingerprint}";
    /// Button: keep this device's version
    vault_keep_local: "Keep this device's", "保留此设备";
    /// Button: keep the cloud's version
    vault_keep_remote: "Keep the cloud's", "保留云端";
    /// Button: apply all the choices made
    vault_apply: "Apply choices", "应用选择";
    /// The whole-document question waits behind the vault one
    vault_then_document: "The data outside the vault is decided after these records.",
        "这些记录处理完后，再决定密码库之外的数据。";
    /// The cloud's vault is older than the one this computer applied
    error_rollback: "The cloud's vault (version {found}) is older than the one this computer already applied (version {applied}): another device probably wrote older data over it. Nothing was changed.",
        "云端密码库（版本 {found}）比本机已应用的版本（{applied}）旧：很可能是另一台设备用较旧的数据覆盖了云端。本机与云端都未被修改。";
    /// What the repair does
    repair_hint: "Merge repair combines both vaults record by record - each record keeps its newer version, and a record changed differently on both sides is yours to choose - then writes the result above every version, so every device can sync again.",
        "「合并修复」会逐条合并两边的密码库：每条记录保留版本更新的一边，两边各自改成不同内容的记录由你选择；随后以高于所有版本的版本号写回云端，所有设备即可继续同步。";
    /// The repair button
    repair_button: "Merge repair", "合并修复";
    /// Intro of the record-by-record conflict dialog
    records_conflict_intro: "Changes to different records were merged on their own. Only the places below were changed differently on both sides: choose which value to keep for each. Nothing is written until every one is answered.",
        "两边对不同记录的修改已自动合并。只有下列位置两边改成了不同的值：请逐项选择保留哪一边。全部选定之前不会写入任何内容。";
    /// Heading above the list of places that differ
    records_where: "Where they differ", "差异位置";
    /// When there is no base: the list is informational
    records_where_hint: "There is no common version from an earlier sync to compare with, so only a whole side can be kept. These are the records both sides hold with different values:",
        "没有可对比的上次同步版本，只能整体保留一边。以下是两边都有但内容不同的记录：";
    /// More places than the list shows
    records_more: "and {count} more", "以及另外 {count} 处";
    /// This device's value of one place
    records_local_value: "This device: {value}", "本机：{value}";
    /// The cloud's value of one place
    records_remote_value: "Cloud: {value}", "云端：{value}";
    /// A value that one side deleted or never set
    records_absent: "(deleted or not set)", "（已删除或未设置）";
    /// The whole record differs (one side deleted it)
    records_whole: "the whole record", "整条记录";
    /// Button: answer every open place with this device's value
    records_all_local: "All from this device", "全部用本机";
    /// Button: answer every open place with the cloud's value
    records_all_remote: "All from the cloud", "全部用云端";
    /// Section names of a place
    section_host: "SSH host", "SSH 主机";
    /// Section names of a place
    section_connection: "Connection", "连接";
    /// Section names of a place
    section_favorites: "Favourites", "收藏";
    /// Section names of a place
    section_groups: "Groups", "分组";
    /// Section names of a place
    section_forward: "Forwarding rule", "转发规则";
    /// Section names of a place
    section_snippet: "Saved command", "常用命令";
    /// Section names of a place
    section_notes: "Runbook note", "运维笔记";
    /// Section names of a place
    section_ai_providers: "AI provider", "AI 提供商";
    /// Section names of a place
    section_known_host: "Trusted server", "已信任服务器";
    /// Section names of a place
    section_preferences: "Preference", "偏好设置";
    /// Section names of a place
    section_platform: "This platform's setting", "本平台设置";
    /// Section names of a place
    section_other: "Data", "数据";
    /// Field names of a place
    field_name: "name", "名称";
    /// Field names of a place
    field_address: "address", "地址";
    /// Field names of a place
    field_port: "port", "端口";
    /// Field names of a place
    field_user: "user", "用户名";
    /// Field names of a place
    field_group: "group", "分组";
    /// Field names of a place
    field_identity_file: "key file", "密钥文件";
    /// Field names of a place
    field_auth: "sign-in method", "登录方式";
    /// Field names of a place
    field_managed_key: "vault key", "密码库密钥";
    /// Field names of a place
    field_credential: "shared password", "共享密码";
    /// Field names of a place
    field_startup: "startup command", "启动命令";
    /// Field names of a place
    field_jumps: "jump hosts", "跳板机";
    /// Field names of a place
    field_proxy: "proxy command", "代理命令";
    /// Field names of a place
    field_keymap: "key bindings", "快捷键";
    /// Automatic sync waits while the vault is locked
    deferred_locked: "Automatic sync waits until the vault is unlocked", "自动同步等待密码库解锁";
    /// A pull applied the cloud's vault
    pull_vault: "The cloud's vault was applied (version {version}).",
        "已应用云端密码库（版本 {version}）。";
    /// Sync met data written by a newer build and paused (R7)
    newer_format: "The data was written by a newer version of Shellune. Update Shellune to sync again.",
        "数据由更新版本的 Shellune 生成，请升级后再同步。";
    /// Which data set, where, and the two formats
    newer_format_detail: "Data set: {dataset} ({place}), format {found}; this version reads up to {supported}. Nothing was changed.",
        "数据集：{dataset}（{place}），格式 {found}；当前版本最多支持 {supported}。没有做任何修改。";
    /// The newer data is in the cloud
    newer_place_remote: "in the cloud", "云端";
    /// The newer data is on this computer
    newer_place_local: "on this computer", "本机";
    /// The whole data file is newer, not one data set in it
    newer_whole_file: "data file", "数据文件";
    /// One status: paused until an update
    result_paused: "Paused: {reason}", "已暂停：{reason}";
    /// Top bar marker: paused until an update
    marker_paused: "Update to sync", "请升级后同步";
    /// Under a pause
    paused_note: "Automatic sync is paused and does not retry by itself. Nothing here or in the cloud is changed. Update Shellune, or retry once the data can be read.",
        "自动同步已暂停，不会自行重试，本机和云端的数据都不会被修改。请升级 Shellune，或在数据可读取后手动重试。";
    /// Button: try a paused sync again now
    paused_retry: "Retry", "重试";
    /// Toast: a manual sync stopped at newer data
    toast_paused: "Sync paused", "同步已暂停";
    /// The conflict cannot be answered while newer data is in the way
    conflict_newer: "Data written by a newer Shellune cannot be read here, so neither side can be kept now and nothing was changed. Update Shellune, then resolve the conflict.",
        "数据由更新版本的 Shellune 生成，当前版本无法读取，因此现在不能保留任何一边，也没有做任何修改。请升级 Shellune 后再处理冲突。";
}

/// The sync strings of one language.
#[must_use]
pub fn sync_for(locale: Locale) -> &'static SyncStrings {
    match locale {
        Locale::English => &ENGLISH_SYNC,
        Locale::Chinese => &CHINESE_SYNC,
    }
}

// ---------------------------------------------------------------------------
// Data files that could not be read (R7)
// ---------------------------------------------------------------------------

/// Declares [`GuardStrings`] and its two tables from one list, so a phrase cannot be
/// added in one language and forgotten in the other.
macro_rules! guard_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the saves refused while a data file could not be read.
        pub struct GuardStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl GuardStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The guard strings in English.
        pub static ENGLISH_GUARD: GuardStrings = GuardStrings { $($field: $en,)* };
        /// The guard strings in Chinese.
        pub static CHINESE_GUARD: GuardStrings = GuardStrings { $($field: $zh,)* };
    };
}

guard_strings! {
    /// Explain the write guard before showing a technical storage diagnostic.
    host_recovery: "Saving is paused to protect your data. Check the format and permissions of hosts.json, then try again.",
        "已暂停保存以保护原文件。请检查 hosts.json 的格式和读取权限，然后重试。";
    /// The banner: which files could not be read and what is paused because of it
    banner: "Saving is paused: the {list} could not be read. Hosts, groups, forwards and imports are not saved until they can be, so the files stay exactly as they are.",
        "已暂停保存：无法读取{list}。在能够读取之前，主机、分组、转发和导入都不会保存，这些文件保持原样。";
    /// A refused save, as the form or the notification says it
    refused: "Not saved: the {list} could not be read, and saving now could overwrite them. Retry reading after the files are repaired or Shellune is updated.",
        "未保存：无法读取{list}，此时保存可能会覆盖它们。请在修复文件或升级 Shellune 后重试读取。";
    /// Title of the notification of a refused save
    refused_title: "Not saved", "未保存";
    /// One file's own reason, after the banner
    reason_line: "{name}: {reason}", "{name}：{reason}";
    /// Button: read the files again
    retry: "Retry reading", "重试读取";
    /// Notification: every file could be read again
    retry_ok: "The data was read again; saving works again", "已重新读取数据，可以正常保存了";
    /// Notification: some files still cannot be read
    retry_still: "Still cannot be read: {list}", "仍无法读取：{list}";
}

/// The guard strings of one language.
#[must_use]
pub fn guard_for(locale: Locale) -> &'static GuardStrings {
    match locale {
        Locale::English => &ENGLISH_GUARD,
        Locale::Chinese => &CHINESE_GUARD,
    }
}

// ---------------------------------------------------------------------------
// Importing from other clients and the first start (R4)
// ---------------------------------------------------------------------------

/// Declares [`ImportStrings`] and its two tables from one list, so a phrase cannot be
/// added in one language and forgotten in the other.
macro_rules! import_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the import's source chooser, the row-by-row review of another
        /// client's sessions, and the first start's sync and client tiles (R4).
        pub struct ImportStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl ImportStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The import strings in English.
        pub static ENGLISH_IMPORT: ImportStrings = ImportStrings { $($field: $en,)* };
        /// The import strings in Chinese.
        pub static CHINESE_IMPORT: ImportStrings = ImportStrings { $($field: $zh,)* };
    };
}

import_strings! {
    hidden_chosen: "{count} selected outside this view", "另有 {count} 个已选项未显示";
    all_rows_hint: "Applies to the entire preview, including hidden rows.", "作用于全部预览项，包括被筛选隐藏的行。";
    /// Label of the source chooser at the top of the import dialog
    source_label: "Import from", "导入来源";
    /// The source chooser's choice of an OpenSSH configuration
    source_ssh: "SSH config", "SSH 配置";
    /// Title of the import dialog for another client
    title_client: "Import from {client}", "从 {client} 导入";
    /// Subtitle of the import dialog for another client
    read_only_client: "The source is only read. Passwords and other secrets in it are never imported.",
        "只读取来源，其中的密码等凭据不会导入。";
    /// Label of the path field when the source can be a folder
    path_label_folder: "File or folder", "文件或文件夹";
    /// Label of the path field for one file
    path_label_file: "File", "文件";
    /// Path placeholder: PuTTY on Windows
    placeholder_putty_registry: "A .reg export of PuTTY's sessions; leave empty to read this computer's registry",
        "PuTTY 会话导出的 .reg 文件；留空则读取本机注册表";
    /// Path placeholder: PuTTY elsewhere
    placeholder_putty: "A .reg export of PuTTY's sessions", "PuTTY 会话导出的 .reg 文件";
    /// Path placeholder: Xshell
    placeholder_xshell: "An Xshell session folder or one .xsh file", "Xshell 会话文件夹或单个 .xsh 文件";
    /// Path placeholder: MobaXterm
    placeholder_mobaxterm: "A .mxtsessions export or MobaXterm.ini", "导出的 .mxtsessions 文件或 MobaXterm.ini";
    /// Path placeholder: SecureCRT
    placeholder_securecrt: "A SecureCRT session folder, one session .ini or an XML export",
        "SecureCRT 会话文件夹、单个会话 .ini 文件或 XML 导出";
    /// Path placeholder: CSV
    placeholder_csv: "A CSV file with the columns below", "包含下列各列的 CSV 文件";
    /// Search placeholder for another client's sessions
    search_placeholder: "Search the sessions this source holds", "在该来源的会话中搜索";
    /// The CSV columns the reader takes
    csv_columns: "Columns: {columns}. Only host is required (and user for SSH).",
        "列：{columns}。只有 host 必填（SSH 还需要 user）。";
    /// Button: copy a CSV template to the clipboard
    csv_template: "Copy template", "复制模板";
    /// Notification: the template was copied
    csv_template_copied: "The CSV template is on the clipboard", "CSV 模板已复制到剪贴板";
    /// What the review counts: chosen, duplicates, not importable
    counts: "{chosen} chosen · {duplicates} duplicate(s) · {blocked} cannot be imported",
        "已勾选 {chosen} 项 · 重复 {duplicates} 项 · 无法导入 {blocked} 项";
    /// Button: choose every importable row
    select_all: "Select all", "全选";
    /// Button: leave every row out
    select_none: "Select none", "全不选";
    /// Chip: the row repeats a saved connection or an earlier row
    duplicate_chip: "Duplicate", "重复";
    /// Chip: an SSH host left out by itself that a chosen host jumps through, so it is
    /// imported too and its box stays ticked
    jump_chip: "Imported as a jump host", "作为跳板导入";
    /// Why a jump host's box cannot be cleared
    jump_tip: "A chosen host connects through this one (ProxyJump), so it is imported with it. Leave that host out to leave this one out.",
        "已勾选的主机经由此主机连接（ProxyJump），因此会一并导入。取消勾选那台主机即可不导入此主机。";
    /// The path field is empty
    path_required: "Name the file or folder to read.", "请填写要读取的文件或文件夹。";
    /// A row repeats a saved connection's name
    duplicate_name: "Duplicate: a saved connection is named {name}", "重复：已有名为“{name}”的连接";
    /// A row repeats a saved connection's address, port and user
    duplicate_endpoint: "Duplicate: {name} already reaches the same address, port and user",
        "重复：“{name}”已使用相同的地址、端口和用户";
    /// A row repeats an earlier row of the same source
    duplicate_row: "Duplicate of row {row} of this source", "与本来源第 {row} 行重复";
    /// Chip: the imported connection has no credential
    credential_missing: "Credential missing", "凭据缺失";
    /// Why the chip is shown
    credential_missing_tip: "Passwords are never imported. Type one on the first connection, or bind a vault password in the host's form.",
        "密码不会导入。首次连接时输入，或在主机表单中绑定保险库密码。";
    /// Why the host list marks a saved connection "Credential missing"
    host_credential_missing_tip: "No password or key is saved for this connection. You will be asked for a password when connecting, or add a credential in its form.",
        "该连接未保存密码或密钥。连接时需要输入密码，或在其表单中补充凭据。";
    /// The source held a password for the session that was left behind
    credential_dropped: "The source saved a password for this session; it was not imported.",
        "来源为该会话保存了密码，未导入。";
    /// The key file a session names is not on this computer
    key_missing: "Key file not found on this computer: {path}", "本机找不到密钥文件：{path}";
    /// The tags a CSV row gave, which a host does not keep
    tags_line: "Tags (not saved): {tags}", "标签（不会保存）：{tags}";
    /// Chip: a row that cannot be imported
    blocked: "Cannot be imported", "无法导入";
    /// Sessions the source holds of a kind that is not imported, and how many
    skipped_title: "Not imported ({count}):", "未导入（{count} 项）：";
    /// One skipped session and why
    skipped_line: "{name} — {reason}", "{name}：{reason}";
    /// Settings the source set that are not carried over
    ignored_line: "Settings not carried over: {list}", "不会导入的设置：{list}";
    /// The footer when every row is left out
    nothing_chosen: "Choose at least one row to import.", "请至少勾选一项再导入。";
    /// The result of an import from another client
    result: "Imported {count} connection(s) from {client}", "已从 {client} 导入 {count} 个连接";
    /// The result: rows saved under another name
    result_renamed: "{count} renamed to keep names unique", "{count} 个因重名已改名";
    /// The result: connections that need a credential
    result_credentials: "{count} need a credential before connecting", "{count} 个连接前需要提供凭据";
    /// The result: chosen rows that could not be saved
    result_skipped: "not imported: {list}", "未导入：{list}";
    /// An import that failed and left every file as it was
    rolled_back: "Nothing was imported; every data file is as it was. {reason}",
        "未导入任何内容，所有数据文件保持原样。{reason}";
    /// A write failed part-way and not every file could be put back
    partly_written: "Part of the import may have been written and could not be undone; the lists were read again from disk. {reason}",
        "导入可能已部分写入且未能撤销，列表已从磁盘重新读取。{reason}";
    /// Home tile: pull the data from WebDAV
    home_pull: "Pull from WebDAV sync", "从 WebDAV 同步拉取";
    /// Home tile hint: pull the data from WebDAV
    home_pull_hint: "Sync from another device", "拉取其他设备同步的主机与数据";
    /// Home tile: import from other clients
    home_clients: "Import from other clients", "从其他客户端导入";
    /// Home tile hint: import from other clients
    home_clients_hint: "PuTTY, Xshell, CSV and more", "支持 PuTTY、Xshell 和 CSV 等";
    /// Notification when sync has to be set up before the pull
    pull_setup: "Set up the WebDAV server first", "请先设置 WebDAV 服务器";
    /// Its detail: the pull follows the save
    pull_setup_detail: "Once the server is saved, the data is pulled from it.", "保存服务器后会立即从中拉取数据。";
}

/// The import strings of one language.
#[must_use]
pub fn import_for(locale: Locale) -> &'static ImportStrings {
    match locale {
        Locale::English => &ENGLISH_IMPORT,
        Locale::Chinese => &CHINESE_IMPORT,
    }
}

// ---------------------------------------------------------------------------
// Per-host proxy (R5)
// ---------------------------------------------------------------------------

/// Declares [`ProxyStrings`] and its two tables from one list, so a phrase cannot be
/// added in one language and forgotten in the other.
macro_rules! proxy_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the per-host proxy: the form's sub-section and the failure card.
        pub struct ProxyStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl ProxyStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The proxy strings in English.
        pub static ENGLISH_PROXY: ProxyStrings = ProxyStrings { $($field: $en,)* };
        /// The proxy strings in Chinese.
        pub static CHINESE_PROXY: ProxyStrings = ProxyStrings { $($field: $zh,)* };
    };
}

proxy_strings! {
    /// Title of the proxy sub-section of a host form
    section: "Proxy", "代理";
    /// Label of the proxy type choice
    kind_label: "Proxy type", "代理类型";
    /// The choice that turns the proxy off
    kind_none: "None", "不使用";
    /// Label of the proxy address field
    host_label: "Proxy address", "代理地址";
    /// Label of the proxy port field
    port_label: "Proxy port", "代理端口";
    /// Label of the proxy user field
    user_label: "Proxy user (optional)", "代理用户（可选）";
    /// Label of the vault credential choice that signs in to the proxy
    credential_label: "Proxy password from the vault", "代理密码（来自保险库）";
    /// The choice of no proxy password
    credential_none: "No password", "不使用密码";
    /// Where the proxy password lives
    credential_note: "The proxy password stays in the vault and is read only when connecting; the host never holds it.",
        "代理密码保存在保险库中，仅在连接时读取，不会随主机保存。";
    /// The vault is locked, so its credentials cannot be listed
    vault_locked: "Unlock the vault to choose the proxy password.", "解锁保险库后才能选择代理密码。";
    /// The vault holds no shared credential yet
    vault_empty: "The vault holds no shared password yet. Add one in the vault to sign in to the proxy.",
        "保险库中还没有共享密码。请先在保险库中添加，再用于代理登录。";
    /// The chosen credential is gone from the vault
    credential_missing: "The chosen proxy password is no longer in the vault. Choose another one.",
        "所选的代理密码已不在保险库中，请重新选择。";
    /// A proxy password without a proxy user
    user_needed: "A proxy password needs a proxy user. Enter the user the proxy signs in as.",
        "使用代理密码时需要填写代理用户。";
    /// The proxy choice is off while a ProxyCommand is set
    off_for_command: "A ProxyCommand is set, so a proxy cannot be chosen. Clear the ProxyCommand to use a proxy.",
        "已填写 ProxyCommand，不能再选择代理。清空 ProxyCommand 后才能使用代理。";
    /// The ProxyCommand field is off while a proxy is chosen
    command_off_for_proxy: "A proxy is chosen, so the ProxyCommand is off. Set the proxy type to None to use a ProxyCommand.",
        "已选择代理，ProxyCommand 不可用。将代理类型设为“不使用”后才能填写 ProxyCommand。";
    /// How a remote desktop reaches its proxy
    desktop_note: "The remote desktop reaches the proxy through a bridge on this computer that carries only this session's own connections and closes with it; the certificate is still checked against the host's own name.",
        "远程桌面经本机回环桥接连接到代理，桥接只承载本次会话自己的连接并随会话关闭；证书仍按主机自己的名称校验。";
    /// Failure card title: the proxy could not be reached or would not open the tunnel
    phase_proxy: "Proxy stage failed", "代理阶段失败";
    /// Failure card title: the proxy refused the sign-in
    phase_proxy_auth: "Proxy authentication failed", "代理认证失败";
    /// Failure card title: the proxy worked and the host itself failed
    phase_target: "Target host failed", "目标主机失败";
    /// Failure card title: the proxy worked and a jump host behind it failed
    phase_jump: "Jump host behind the proxy failed", "代理后的跳板主机失败";
    /// The proxy password could not be read when connecting
    credential_unavailable: "The proxy password could not be read from the vault. Unlock the vault, or choose the proxy password again in the host's form.",
        "无法从保险库读取代理密码。请解锁保险库，或在主机表单中重新选择代理密码。";
    /// Title of the notice that some hosts' proxies are not used for this connection
    ignored_title: "Some proxies are not used", "部分代理未使用";
    /// Which proxies a connection leaves unused, and the one it leaves through
    ignored_detail: "This connection leaves this computer through the proxy of \"{owner}\". The proxies set on {hosts} are not used: only the first dial is made from here.",
        "此连接经“{owner}”的代理离开本机。{hosts} 上设置的代理不会使用：只有第一次拨号从本机发出。";
    /// Which proxies a connection that leaves through no proxy leaves unused
    ignored_detail_direct: "This connection leaves this computer without a proxy: only the target's or the first jump host's proxy is used. The proxies set on {hosts} are not used: only the first dial is made from here.",
        "此连接不经代理离开本机：只会使用目标主机或第一个跳板主机的代理。{hosts} 上设置的代理不会使用：只有第一次拨号从本机发出。";
    /// The local bridge of a remote desktop could not be opened
    bridge_failed: "The local bridge to the proxy could not be opened: {reason}", "无法打开到代理的本机桥接：{reason}";
}

/// The proxy strings of one language.
#[must_use]
pub fn proxy_for(locale: Locale) -> &'static ProxyStrings {
    match locale {
        Locale::English => &ENGLISH_PROXY,
        Locale::Chinese => &CHINESE_PROXY,
    }
}

/// The proxy strings of the window's current language.
#[must_use]
pub fn proxy() -> &'static ProxyStrings {
    proxy_for(Locale::current())
}

// ---------------------------------------------------------------------------
// Telnet and local shell profiles (R6)
// ---------------------------------------------------------------------------

/// Declares [`TelnetStrings`] and its two tables from one list, so a phrase cannot be
/// added in one language and forgotten in the other.
macro_rules! telnet_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of Telnet sessions and of the local shell profiles (R6).
        pub struct TelnetStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl TelnetStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The Telnet strings in English.
        pub static ENGLISH_TELNET: TelnetStrings = TelnetStrings { $($field: $en,)* };
        /// The Telnet strings in Chinese.
        pub static CHINESE_TELNET: TelnetStrings = TelnetStrings { $($field: $zh,)* };
    };
}

telnet_strings! {
    /// The warning at the top of the Telnet form
    plaintext_warning: "Telnet is not encrypted: everything typed in the session, passwords included, crosses the network as plain text. Reach the device through an SSH jump host when you can.",
        "Telnet 不加密：会话中输入的所有内容（包括密码）都以明文在网络上传输。条件允许时，请经 SSH 跳板连接该设备。";
    /// Title of the question asked before the first connection to a Telnet host
    confirm_title: "Connect without encryption?", "以未加密方式连接？";
    /// The question asked before the first connection to a Telnet host
    confirm_body: "Telnet sends everything, passwords included, as plain text that anyone on the network path can read. This is asked once for this host.",
        "Telnet 以明文发送所有内容（包括密码），网络路径上的任何人都能读取。此问题对该主机只询问一次。";
    /// The question, when the host is reached through SSH jump hosts
    confirm_body_jumps: "Telnet itself is not encrypted. The connection is carried through SSH up to the last jump host; from there to the device it crosses the network as plain text. This is asked once for this host.",
        "Telnet 本身不加密。连接经 SSH 送到最后一个跳板主机，从那里到设备的一段以明文传输。此问题对该主机只询问一次。";
    /// Button: connect after the warning
    confirm_connect: "Connect anyway", "仍然连接";
    /// The chip on the session bar of a Telnet session that is not carried through SSH
    unencrypted: "Unencrypted", "未加密";
    /// Tooltip of that chip
    unencrypted_tip: "This Telnet session crosses the network as plain text.",
        "此 Telnet 会话以明文在网络上传输。";
    /// Title of the jump list of the Telnet form
    jumps_title: "SSH jump hosts", "SSH 跳板主机";
    /// The jump list is empty
    jumps_empty: "None: this computer connects to the device directly.", "无：由本机直接连接设备。";
    /// What a jump list means for a Telnet host
    jumps_note: "With jump hosts, the device is reached from the last one; the connection up to it is SSH. Jump hosts need a saved identity and a sign-in that needs nothing typed.",
        "设置跳板后，由最后一个跳板主机连接设备；到该跳板为止的连接是 SSH。跳板主机需要已信任的身份和无需输入的登录方式。";
    /// What the proxy does when there are jumps
    proxy_with_jumps: "With jump hosts, this proxy carries the connection to the first jump host; the device is reached from the last one.",
        "设置跳板后，经此代理连接第一个跳板主机，再由最后一个跳板主机连接设备。";
    /// A jump host is gone from the book
    jump_missing: "A jump host of this connection is no longer saved. Edit the connection and choose its jump hosts again.",
        "此连接的某个跳板主机已不存在。请编辑连接并重新选择跳板主机。";
    /// A jump host needs a sign-in that cannot be given without asking
    jump_needs_sign_in: "The jump host \"{name}\" needs a password or an answer that has to be typed. Connect to it over SSH once and remember its sign-in, then connect again.",
        "跳板主机“{name}”需要输入密码或回答问题。请先通过 SSH 连接一次并记住其登录信息，再重新连接。";
    /// A jump host's identity is not trusted yet
    jump_untrusted: "The identity of the jump host \"{name}\" is not trusted yet. Connect to it over SSH once to check and trust it, then connect again.",
        "尚未信任跳板主机“{name}”的身份。请先通过 SSH 连接一次以核对并信任它，再重新连接。";
    /// A jump host wants to run a ProxyCommand
    jump_proxy_command: "The jump host \"{name}\" uses a ProxyCommand, which is not started for a Telnet connection. Connect through jump hosts without one.",
        "跳板主机“{name}”使用 ProxyCommand，Telnet 连接不会启动它。请改用不带 ProxyCommand 的跳板主机。";
    /// The jump chain could not open the way to the device
    jump_forward_failed: "The last jump host could not open a channel to the device: {reason}",
        "最后一个跳板主机无法建立到设备的通道：{reason}";
    /// A Telnet connection failed
    connect_failed: "The Telnet connection to {target} failed: {reason}", "到 {target} 的 Telnet 连接失败：{reason}";
    /// Settings: title of the shell profiles section
    shells_title: "Shell profiles", "Shell 配置";
    /// Settings: what the shell profiles are
    shells_hint: "Shells you add here are offered with the ones found on this computer. They stay on this device and are not synced.",
        "在此添加的 Shell 会与本机发现的 Shell 一起列出；它们只保存在本设备，不参与同步。";
    /// Settings: no shell profile yet
    shells_empty: "No shell profile yet.", "还没有 Shell 配置。";
    /// Settings: button that adds a profile
    shells_add: "Add shell", "添加 Shell";
    /// Settings: button that edits a profile
    shells_edit: "Edit", "编辑";
    /// Settings: button that removes a profile
    shells_remove: "Remove", "删除";
    /// Settings: field label of the profile's name
    shell_name: "Name", "名称";
    /// Settings: field label of the profile's program
    shell_program: "Program", "程序";
    /// Settings: field label of the profile's arguments
    shell_args: "Arguments (separated by spaces, quote to keep spaces)", "参数（以空格分隔，含空格时加引号）";
    /// Settings: field label of the profile's working directory
    shell_cwd: "Working directory (optional)", "工作目录（可选）";
    /// Settings: field label of the profile's environment
    shell_env: "Environment (NAME=value, separated by ;)", "环境变量（NAME=value，以 ; 分隔）";
    /// Settings: save the profile
    shell_save: "Save shell", "保存 Shell";
    /// Settings: cancel the profile edit
    shell_cancel: "Cancel", "取消";
    /// Settings: the profile needs a program
    shell_program_missing: "Enter the program to start.", "请填写要启动的程序。";
    /// Settings: an environment line is not NAME=value
    shell_env_invalid: "Entry {line} of the environment is not NAME=value.", "环境变量第 {line} 项不是 NAME=value 格式。";
    /// Settings: another profile has the same name
    shell_name_taken: "Another shell already has this name.", "已有同名的 Shell。";
    /// Settings: an argument quote is not closed
    shell_args_invalid: "A quote in the arguments is not closed.", "参数中的引号未闭合。";
    /// A local shell whose program does not exist
    shell_not_found: "{program} could not be started: the program does not exist or is not on the PATH.",
        "无法启动 {program}：程序不存在或不在 PATH 中。";
    /// A local shell the system refused to start
    shell_denied: "{program} could not be started: access was denied.", "无法启动 {program}：访问被拒绝。";
    /// A local shell that failed to start for another reason
    shell_failed: "{program} could not be started: {reason}", "无法启动 {program}：{reason}";
}

/// The Telnet strings of one language.
#[must_use]
pub fn telnet_for(locale: Locale) -> &'static TelnetStrings {
    match locale {
        Locale::English => &ENGLISH_TELNET,
        Locale::Chinese => &CHINESE_TELNET,
    }
}

// ---------------------------------------------------------------------------
// Broadcast input (R1)
// ---------------------------------------------------------------------------

/// Declares [`BroadcastStrings`] and its two tables from one list, so a phrase cannot be
/// added in one language and forgotten in the other.
macro_rules! broadcast_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of broadcast input (R1).
        pub struct BroadcastStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl BroadcastStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The broadcast strings in English.
        pub static ENGLISH_BROADCAST: BroadcastStrings = BroadcastStrings { $($field: $en,)* };
        /// The broadcast strings in Chinese.
        pub static CHINESE_BROADCAST: BroadcastStrings = BroadcastStrings { $($field: $zh,)* };
    };
}

broadcast_strings! {
    /// The mark of a pane that receives broadcast input
    badge_member: "Broadcast", "广播";
    /// The words of the mark of the pane the keys are in, before its count; they give
    /// way first in a narrow pane, so the count stays whole
    badge_focus_lead: "Broadcast to", "广播至";
    /// The words after that count ("3", or "2/3" when one is skipped)
    badge_focus_unit: "panes", "个窗格";
    /// Tooltip of the mark of the pane the keys are in
    badge_focus_tip: "Typing, pastes and saved commands in this pane reach {count} panes of this tab. Disconnected panes are skipped.",
        "在此窗格中的键入、粘贴和 Snippet 会发送到本标签页的 {count} 个窗格；未连接的窗格会被跳过。";
    /// The state of the mark of a member whose session is not live, so input skips it
    badge_skipped: "skipped", "已跳过";
    /// Tooltip of the mark of a member
    badge_tip: "What is typed, pasted or inserted in a selected pane of this tab is sent to every selected pane.",
        "在本标签页任一选中窗格中的键入、粘贴和 Snippet 插入会发送到全部选中窗格。";
    /// Tooltip of the mark of a skipped member
    badge_skipped_tip: "This pane is not connected, so broadcast input skips it. What is typed meanwhile is not sent to it later.",
        "此窗格未连接，广播输入会跳过它；期间输入的内容之后不会补发。";
    /// Menu and palette entry that turns broadcast input on for a tab
    start: "Start broadcast input", "开启广播输入";
    /// Menu and palette entry that turns it off
    stop: "Stop broadcast input", "关闭广播输入";
    /// Menu and palette entry that opens the member picker
    choose: "Choose broadcast panes…", "选择广播窗格…";
    /// Title of the member picker
    picker_title: "Broadcast input", "广播输入";
    /// What the member picker is for
    picker_hint: "Typing, pastes and saved commands in a selected pane go to every selected pane of this tab.",
        "在选中窗格中的键入、粘贴和 Snippet 会同时发送到本标签页的全部选中窗格。";
    /// A remote desktop row of the picker, which cannot be chosen
    picker_desktop: "Remote desktops cannot receive broadcast input", "远程桌面不能接收广播输入";
    /// A pane of the picker that has not been started
    picker_pending: "Not started yet", "尚未启动";
    /// A member of the picker whose session is not live
    picker_skipped: "Not connected: skipped", "未连接：将跳过";
    /// The picker refuses to leave fewer than two members
    picker_keep_two: "Keep at least two panes selected. To end the broadcast, choose Stop broadcast input.",
        "请至少保留两个窗格；要结束广播，请选择“关闭广播输入”。";
    /// Button that closes the picker and keeps the broadcast
    picker_done: "Done", "完成";
    /// Key hint of the picker: the arrows move between rows
    picker_key_move: "Move", "移动";
    /// Key hint of the picker: Space ticks a row
    picker_key_toggle: "Select or clear", "选中或取消";
    /// Key hint of the picker: Escape closes it
    picker_key_done: "Done", "完成";
    /// A tab with fewer than two terminals cannot broadcast
    too_few: "Broadcast input needs at least two open terminal panes.",
        "广播输入需要至少两个已打开的终端窗格。";
    /// Inline broadcast bar summary for a single tab
    bar_broadcasting: "Broadcasting to {count} panes", "正在广播至 {count} 个窗格";
    /// Inline broadcast bar summary across multiple tabs
    bar_broadcasting_tabs: "Broadcasting across {tabs} tabs ({count} panes)",
        "跨 {tabs} 个标签页广播（{count} 个窗格）";
    /// Inline broadcast bar summary while paused
    bar_paused: "Broadcast paused ({count} panes)", "广播已暂停（{count} 个窗格）";
    /// Inline broadcast bar button to open the target popover
    bar_targets: "Targets", "目标窗格";
    /// Inline broadcast bar pause button
    bar_pause: "Pause", "暂停";
    /// Inline broadcast bar resume button
    bar_resume: "Resume", "继续";
    /// Target popover scope chip for the active tab
    scope_current_tab: "This tab", "当前标签";
    /// Target popover scope chip across all open tabs
    scope_all_tabs: "All open tabs", "全部标签页";
    /// Target popover button to select all live terminal panes in the current scope
    select_all_live: "Select all live", "全选在线";
    /// Tooltip for the broadcast badge shown on participating tabs
    tab_badge_tip: "Participating in broadcast input", "此标签页正在参与广播输入";
    /// Paused chip label on pane headers
    badge_paused: "Paused", "已暂停";
    /// A group that lost its members ended by itself
    ended: "Broadcast input ended: fewer than two panes are left in the group.",
        "广播输入已结束：组内已不足两个窗格。";
    /// The paste dialog of a broadcast paste
    paste_receivers: "Will send to {count} panes", "将发送到 {count} 个窗格";
    paste_receivers_partial: "Will send to {live} of {count} panes", "将发送到 {live}/{count} 个窗格";
    paste_tab: "Tab {number}", "标签 {number}";
    /// The position of a pane in the member picker, before its address
    picker_position: "Pane {position}", "窗格 {position}";
}

/// The broadcast strings of one language.
#[must_use]
pub fn broadcast_for(locale: Locale) -> &'static BroadcastStrings {
    match locale {
        Locale::English => &ENGLISH_BROADCAST,
        Locale::Chinese => &CHINESE_BROADCAST,
    }
}

// ---------------------------------------------------------------------------
// Parameterised shortcut commands (R2)
// ---------------------------------------------------------------------------

/// Declares [`SnippetVarStrings`] and its two tables from one list, so a phrase cannot
/// be added in one language and forgotten in the other.
macro_rules! snippet_var_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of tags, folders and variables of shortcut commands (R2).
        pub struct SnippetVarStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl SnippetVarStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The shortcut command strings in English.
        pub static ENGLISH_SNIPPET_VARS: SnippetVarStrings =
            SnippetVarStrings { $($field: $en,)* };
        /// The shortcut command strings in Chinese.
        pub static CHINESE_SNIPPET_VARS: SnippetVarStrings =
            SnippetVarStrings { $($field: $zh,)* };
    };
}

snippet_var_strings! {
    /// Keep a shortcut at the top of the list.
    favorite_add: "Add to favorites", "添加到收藏";
    /// Clear the local favorite flag.
    favorite_remove: "Remove from favorites", "取消收藏";
    /// Only show favorite shortcuts.
    favorites_only: "Favorites", "收藏";
    /// Create a new draft based on the current command.
    duplicate: "Duplicate", "创建副本";
    /// The target changed after the user picked a command.
    target_changed: "Destination changed. Choose the command again.", "目标已变更，请重新选择命令。";
    /// Executable destination of the current command.
    destination: "Terminal", "终端";
    /// Destination of a command inserted into a task.
    step_destination: "Batch step {count}", "批量任务 · 步骤 {count}";
    /// A step that would be submitted to multiple terminals.
    broadcast_destination: "Broadcast to {count} panes", "广播至 {count} 个窗格";
    review_run: "Review & run…", "确认执行…";
    review_insert: "Review & insert…", "确认填入…";
    resolve_insert: "Fill & insert…", "填写后插入…";
    resolve_run: "Fill & run…", "填写后执行…";
    template_copy: "Copy template", "复制模板";
    template_copy_hint: "Copy the original text with placeholders", "复制原文，保留变量占位符";
    delivery_lines: "Line by line · {ms} ms", "逐行发送 · 间隔 {ms} 毫秒";
    keyboard_manage: "↑↓ select  ·  F2 edit  ·  {new_key} new  ·  Esc close", "↑↓ 选择  ·  F2 编辑  ·  {new_key} 新建  ·  Esc 关闭";
    keyboard_new: "{new_key} new  ·  Esc close", "{new_key} 新建  ·  Esc 关闭";
    confirm_keys: "← → choose  ·  Enter confirm  ·  Esc cancel", "← → 选择  ·  Enter 确认  ·  Esc 取消";
    choose_keys: "↑↓ select  ·  Enter apply  ·  Esc close menu", "↑↓ 选择  ·  Enter 应用  ·  Esc 收起菜单";
    retry_read: "Try again", "重新读取";
    retry_done: "Commands reloaded", "快捷命令已重新载入";
    show_path: "Copy file path", "复制文件路径";
    reset_all: "Clear filters", "清除筛选";
    insert_variable: "Insert variable", "插入变量";
    copy_suffix: " copy", " 副本";
    changed: "The saved command changed while you were editing. Save a copy to keep both versions.", "原命令已在编辑期间更新，可另存为副本以保留两个版本。";
    save_copy: "Save a copy", "另存为副本";
    discard_title: "Discard unsaved changes?", "放弃未保存的更改？";
    continue_editing: "Keep editing", "继续编辑";
    discard: "Discard", "放弃更改";
    delay_help: "Delay applies only when running multiple lines.", "仅执行多行命令时使用行间延迟。";
    /// Editor field: the tags
    field_tags: "Tags", "标签";
    /// Placeholder of the tags field
    tags_placeholder: "deploy, web", "部署, web";
    /// Editor field: the folder
    field_folder: "Folder", "目录";
    /// Placeholder of the folder field
    folder_placeholder: "Ops/Deploy", "运维/部署";
    /// Under the tags and the folder
    labels_hint: "Separate tags with commas. Levels of a folder are separated by /.",
        "多个标签用逗号分隔，目录层级用 / 分隔。";
    /// A folder that cannot be used
    folder_invalid: "The folder cannot be used: {reason}", "目录无法使用：{reason}";
    /// How variables are written, under the command
    syntax_hint: "Use {{name}} or {{name:default}} for values you fill in later. \\{{ types {{ as it is.",
        "用 {{name}} 或 {{name:默认值}} 设置变量。\\{{ 会原样输出 {{。";
    /// A problem in a variable, at its place in the command
    template_problem: "Line {line}, column {column}: {reason}. This part is sent exactly as typed.",
        "第 {line} 行第 {column} 列：{reason}。这部分会按原文发送。";
    /// Reason: `{{` without `}}`
    problem_unclosed: "the variable has no closing }}", "变量缺少结尾的 }}";
    /// Reason: `{{}}`
    problem_empty_name: "the variable has no name", "变量没有名称";
    /// Reason: a name with other characters
    problem_invalid_name: "a variable name uses letters, digits, _ and - and starts with a letter or _",
        "变量名只能使用字母、数字、_ 和 -，并以字母或 _ 开头";
    /// The variables the command asks for
    variables_found: "Variables: {names}. They are filled in each time the command is used.",
        "变量：{names}。每次使用时填写。";
    /// How to write a literal `{{`, kept beside the variables and the problems
    escape_hint: "\\{{ types {{ as it is.", "\\{{ 会原样输出 {{。";
    /// Chip of a command with variables
    variables_chip: "{count} variables", "{count} 个变量";
    /// List filter: every tag
    filter_all_tags: "All tags", "全部标签";
    /// List filter label: tags
    filter_tags: "Tags", "标签";
    /// List filter: every folder
    filter_all_folders: "All folders", "全部目录";
    /// List filter label: folders
    filter_folders: "Folders", "目录";
    /// Added to the manager's key hint when it has filters
    filter_keys: "Tab ←→ filter", "Tab ←→ 筛选";
    /// Title of the form that fills in a command's variables, before inserting it
    fill_title_insert: "Fill in {name}", "填写 {name}";
    /// Title of the form when the command will run
    fill_title_run: "Run {name}", "执行 {name}";
    /// Under the title of the form
    fill_hint: "Leave blank to use defaults. Tab moves between fields.",
        "留空使用默认值，按 Tab 切换参数。";
    /// Under the title of the form, when the command goes into a batch step
    fill_hint_step: "Only the selected step will change.",
        "仅写入所选步骤，不执行。";
    /// Default of a variable, beside its field
    fill_default: "Default: {value}", "默认值：{value}";
    /// A value still missing
    fill_missing: "Fill in {name} to continue.", "请先填写 {name}。";
    /// Heading of the preview
    fill_preview: "Command preview", "命令预览";
    /// Button: insert the filled-in command
    fill_insert: "Fill in", "填入";
    /// Button: run the filled-in command
    fill_run: "Run", "执行";
    /// Button: add the filled-in command to a batch step
    fill_to_step: "Add to step", "填入步骤";
    /// Button: send the filled-in command to a batch task
    fill_batch: "New batch task…", "新建批量任务…";
    /// Tooltip of that button
    fill_batch_hint: "Opens a batch task with this command as its step; choose the hosts there.",
        "打开批量任务，以此命令作为步骤，在其中选择主机。";
    /// Button: close the form
    fill_cancel: "Cancel", "取消";
    fill_value: "Enter a value", "输入参数值";
    fill_required: "Required", "必填";
    fill_optional: "Optional", "可选";
    fill_caption: "Parameters", "参数";
    fill_empty: "The command is empty after substitution.", "替换变量后命令为空。";
    fill_left: "{count} required fields left", "还需填写 {count} 项";
    fill_left_one: "1 required field left", "还需填写 1 项";
    fill_ready: "All set", "已填完";
    fill_next: "Enter next  ·  {key} continue", "Enter 下一项  ·  {key} 继续";
    /// A batch task is already running, so no new one is opened
    batch_busy: "A batch task is running. Open it when it is done to run this command on more hosts.",
        "已有批量任务在运行，请在其结束后再在多台主机上执行此命令。";
    /// Tooltip of the toolbar button that opens the picker
    toolbar: "Shortcut commands", "快捷命令";
    /// Title of the picker
    picker_title: "Insert a shortcut command", "插入快捷命令";
    /// Placeholder of the picker's search field
    picker_search: "Search name, command, #tag or folder…", "搜索名称、命令、#标签或目录…";
    /// The library is empty
    picker_empty: "No shortcut commands yet", "还没有快捷命令";
    /// Nothing matches the search
    picker_no_match: "No shortcut command matches.", "没有匹配的快捷命令。";
    /// Button: open the manager
    picker_manage: "Manage commands…", "管理命令…";
}

/// The shortcut command strings of one language (R2).
#[must_use]
pub fn snippet_vars_for(locale: Locale) -> &'static SnippetVarStrings {
    match locale {
        Locale::English => &ENGLISH_SNIPPET_VARS,
        Locale::Chinese => &CHINESE_SNIPPET_VARS,
    }
}

// ---------------------------------------------------------------------------
// Updates (R2, R3)
// ---------------------------------------------------------------------------

/// Declares [`UpdateStrings`] and its two tables from one list, so a phrase cannot be
/// added in one language and forgotten in the other.
macro_rules! update_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the about-and-updates page, the update chip and the question
        /// asked before an install.
        pub struct UpdateStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl UpdateStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The update strings in English.
        pub static ENGLISH_UPDATE: UpdateStrings = UpdateStrings { $($field: $en,)* };
        /// The update strings in Chinese.
        pub static CHINESE_UPDATE: UpdateStrings = UpdateStrings { $($field: $zh,)* };
    };
}

update_strings! {
    /// Settings category: about and updates
    settings_title: "About & updates", "关于与更新";
    /// The update page in it
    page_title: "Updates", "更新";
    /// Under the page title
    page_hint: "Shellune looks for new releases on GitHub. Every update file is checked against Shellune's signing key before anything is installed.",
        "Shellune 从 GitHub 发布页查找新版本。任何更新文件都要先通过 Shellune 签名密钥的校验才会安装。";
    /// Row: the running version
    current_version: "Current version", "当前版本";
    /// Switch: check automatically
    auto: "Check for updates automatically", "自动检查更新";
    /// Under it
    auto_hint: "Once, about 20 seconds after Shellune starts. A choice of this computer only; it is not synced.",
        "Shellune 启动约 20 秒后检查一次。仅对本机生效，不会同步。";
    /// A switch that is on
    on: "On", "开";
    /// A switch that is off
    off: "Off", "关";
    /// Button: check now
    check: "Check for updates", "检查更新";
    /// While checking
    checking: "Checking…", "正在检查…";
    /// Not checked yet
    status_idle: "Not checked since Shellune started.", "本次启动后尚未检查。";
    /// The newest version
    status_latest: "Shellune {version} is the newest version. Checked {date}.",
        "已是最新版本（{version}），检查时间 {date}。";
    /// Toast after a manual check: nothing new
    toast_latest: "You have the newest version", "已是最新版本";
    /// A newer release
    available_title: "Shellune {version} is available", "发现新版本 Shellune {version}";
    /// When it was published
    available_date: "Published {date}", "发布于 {date}";
    /// Heading of the notes
    notes_label: "What's new", "更新说明";
    /// No notes
    no_notes: "This release has no notes here; the release page has the details.",
        "此版本没有附带更新说明，详情见发布页。";
    /// Button: download, then install
    download_install: "Download and install", "下载并安装";
    /// While downloading
    downloading: "Downloading…", "正在下载…";
    /// Progress with a known size
    progress_of: "{percent}% · {done} of {total}", "{percent}% · 已下载 {done}，共 {total}";
    /// Progress without one
    progress_bytes: "{done} received", "已接收 {done}";
    /// Downloaded and verified
    ready: "Downloaded and verified. Ready to install.", "已下载并通过签名校验，等待安装。";
    /// Button: install
    install: "Install now", "立即安装";
    /// While installing
    installing: "Installing…", "正在安装…";
    /// The Windows installer route
    installer_note: "The installer runs silently: Shellune closes, and the new version starts by itself.",
        "安装程序会静默运行：Shellune 将关闭，新版本会自动启动。";
    /// Installed in place
    restart_ready: "Shellune {version} is installed. Restart to use it.", "Shellune {version} 已安装，重启后生效。";
    /// Button: restart
    restart: "Restart now", "立即重启";
    /// Button: the release page
    release_page: "Open release page", "打开发布页";
    /// Button: try again
    retry: "Try again", "重试";
    /// Failure heading: the check
    failed_check: "Checking for updates failed", "检查更新失败";
    /// Failure heading: the download
    failed_download: "The update could not be downloaded", "更新下载失败";
    /// Failure heading: the install
    failed_install: "The update could not be installed", "更新安装失败";
    /// Under every failure
    unchanged: "Shellune {version} is still installed; nothing of it was changed.",
        "当前仍是 Shellune {version}，未做任何改动。";
    /// Only the release page: this packaging
    manual_platform: "This installation is updated from the release page: download the new package there.",
        "这种安装方式需要从发布页下载新版本手动更新。";
    /// Only the release page: a debug build
    manual_debug: "A development build does not install updates itself; download the release from its page.",
        "开发构建不会自动安装更新，请从发布页下载。";
    /// Only the release page: the folder cannot be written
    manual_no_permission: "Shellune's folder cannot be written without administrator rights, so the update has to be installed from the release page.",
        "Shellune 所在文件夹没有写入权限（需要管理员权限），请从发布页手动安装更新。";
    /// Only the release page: no file for this computer
    no_asset: "This release has no update file for {platform}, so it cannot be installed from here.",
        "此版本没有适用于本机（{platform}）的更新文件，无法在此安装。";
    /// Only the release page: the file is listed without a signature
    signature_missing_listed: "The update file for {platform} is published without a signature, so it is not downloaded.",
        "适用于本机（{platform}）的更新文件缺少签名，因此不会下载。";
    /// Platform: Windows installer
    platform_windows_installer: "Windows, installed", "Windows 安装版";
    /// Platform: Windows portable
    platform_windows_portable: "Windows, portable", "Windows 便携版";
    /// Platform: macOS
    platform_macos: "macOS, Apple silicon", "macOS（Apple 芯片）";
    /// Platform: Linux
    platform_linux: "Linux, deb package", "Linux（deb 包）";
    /// Error: settings
    error_config: "The update settings of this build cannot be used.", "此版本的更新设置无效。";
    /// Error: the check went unanswered
    error_check_timeout: "The update server did not answer in time.", "更新服务器响应超时。";
    /// Error: the download went quiet
    error_download_timeout: "The download timed out: the server stopped sending data. The partial file was deleted.",
        "下载超时：服务器长时间没有发送数据。未完成的文件已删除。";
    /// Error: unreachable
    error_unreachable: "The update server could not be reached.", "无法连接到更新服务器。";
    /// Error: HTTP status
    error_http: "The update server answered HTTP {status}.", "更新服务器返回 HTTP {status}。";
    /// Error: manifest
    error_manifest: "The update information could not be read.", "无法读取更新信息。";
    /// Error: no file for this computer
    error_no_asset: "This release has no update file for this installation.", "此版本没有适用于本机的更新文件。";
    /// Error: no signature
    error_signature_missing: "The update file has no signature, so it was not downloaded.",
        "更新文件缺少签名，已拒绝下载。";
    /// Error: signature does not verify
    error_signature_invalid: "Signature check failed: the downloaded file is not the one Shellune signed. It was deleted.",
        "签名校验失败：下载的文件不是 Shellune 签名发布的文件，已删除。";
    /// Error: signed for another version
    error_version_mismatch: "Signature check failed: the file was signed for {signed}, not for version {expected}. It was deleted.",
        "签名校验失败：文件的签名对应 {signed}，而不是版本 {expected}，已删除。";
    /// Error: interrupted
    error_interrupted: "The download was interrupted. The partial file was deleted.", "下载中断，未完成的文件已删除。";
    /// Error: files
    error_io: "An update file could not be read or written.", "无法读写更新文件。";
    /// Error: install
    error_install: "The update could not be put in place; the previous files were restored.",
        "无法替换为新版本，已恢复原来的文件。";
    /// Detail suffix
    error_detail: "Details: {reason}", "详情：{reason}";
    /// Top bar chip
    chip: "New version v{version}", "新版本 v{version}";
    /// Its tooltip
    chip_hint: "Open About & updates", "打开关于与更新";
    /// Question before installing
    confirm_title: "Install the update now?", "现在安装更新？";
    /// Question before restarting
    confirm_restart_title: "Restart Shellune now?", "现在重启 Shellune？";
    /// What the question says
    confirm_intro: "These are still running and will be closed. Your tabs and layout are saved first and come back after the restart.",
        "以下会话仍在运行，将会被关闭。标签与布局会先保存，重启后恢复。";
    /// Count: terminals
    confirm_terminals: "{count} terminal sessions", "{count} 个终端会话";
    /// Count: transfers
    confirm_transfers: "{count} file transfers", "{count} 个文件传输";
    /// Count: remote desktops
    confirm_desktops: "{count} remote desktops", "{count} 个远程桌面";
    /// Count: serial sessions
    confirm_serials: "{count} serial sessions", "{count} 个串口会话";
    /// Button: install anyway
    confirm_install: "Install and restart", "安装并重启";
    /// Button: restart anyway
    confirm_restart: "Restart", "重启";
    /// Button: not now
    later: "Later", "稍后";
    /// Toast: the new version did not start
    restart_failed: "The new version could not be started", "无法启动新版本";
    /// Toast: waiting for held saves before installing
    install_waits: "Saving your changes before the update", "正在保存修改，随后更新";
    /// Its detail
    install_waits_detail: "The update goes on as soon as the sync in progress ends and your changes are on disk.",
        "当前同步结束、修改写入本机后，更新会继续进行。";
    /// Toast: the update was called off because some edits were not kept
    install_stopped: "The update was not installed so you can redo those changes",
        "未进行更新，以便你重新进行这些修改";
}

/// The update strings of one language.
#[must_use]
pub fn update_for(locale: Locale) -> &'static UpdateStrings {
    match locale {
        Locale::English => &ENGLISH_UPDATE,
        Locale::Chinese => &CHINESE_UPDATE,
    }
}

// ---------------------------------------------------------------------------
// Login scripts and triggers (R3)
// ---------------------------------------------------------------------------

/// Declares [`AutomationStrings`] and its two tables from one list, so a phrase cannot
/// be added in one language and forgotten in the other.
macro_rules! automation_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of login scripts and triggers (R3).
        pub struct AutomationStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl AutomationStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The automation strings in English.
        pub static ENGLISH_AUTOMATION: AutomationStrings =
            AutomationStrings { $($field: $en,)* };
        /// The automation strings in Chinese.
        pub static CHINESE_AUTOMATION: AutomationStrings =
            AutomationStrings { $($field: $zh,)* };
    };
}

automation_strings! {
    /// The pane line while the script waits for the vault
    script_waiting_vault: "Login script: waiting for the vault to be unlocked.",
        "登录脚本：等待解锁保险库。";
    /// The pane line while a step waits
    script_running: "Login script: step {step} of {total}, waiting for \"{expect}\".",
        "登录脚本：第 {step}/{total} 步，等待“{expect}”。";
    /// The pane line when a step failed
    script_failed: "Login script stopped at step {step}: {reason}. Nothing more was sent.",
        "登录脚本在第 {step} 步停止：{reason}。后续步骤未发送。";
    /// A step timed out
    script_timed_out: "its text did not appear within {secs} s", "等待的文本在 {secs} 秒内未出现";
    /// The session ended under a step
    script_session_ended: "the session ended", "会话已结束";
    /// The vault could not give the password a step sends
    script_secret_unavailable: "the vault password is not available (hidden)",
        "无法读取保险库中的密码（已隐藏）";
    /// A step's pattern does not compile
    script_bad_pattern: "its pattern is not a valid regular expression", "其匹配模式不是有效的正则表达式";
    /// The pane line when the script was skipped because the vault stayed locked
    script_skipped_vault: "Login script skipped: the vault stayed locked. The session is usable.",
        "已跳过登录脚本：保险库未解锁。会话仍可正常使用。";
    /// Button: cancel the running script
    script_cancel: "Cancel script", "取消脚本";
    /// Button: hide the script's line
    script_dismiss: "Dismiss", "关闭";
    /// Command palette: cancel the login script of the terminal on screen
    palette_script_cancel: "Cancel login script", "取消登录脚本";
    /// Command palette: hide the login script's line of the terminal on screen
    palette_script_dismiss: "Dismiss login script notice", "关闭登录脚本提示";
    /// Host form: title of the login script group
    script_title: "Login script", "登录脚本";
    /// Host form: what a login script is
    script_hint: "Once the session is ready, each step waits for its text and then sends its answer. A password is read from the vault when it is sent and never written to logs.",
        "会话就绪后，每一步等待指定文本出现再发送应答。密码在发送时从保险库读取，不会写入日志。";
    /// Host form: no step yet
    script_empty: "No step yet.", "还没有步骤。";
    /// Host form: one step in the list
    script_row: "{step}. Wait for \"{expect}\", send {send} ({secs} s)",
        "{step}. 等待“{expect}”，发送 {send}（{secs} 秒）";
    /// Host form: a step sends typed text
    script_row_text: "\"{text}\"", "“{text}”";
    /// Host form: a step sends a vault password
    script_row_vault: "the vault password \"{name}\"", "保险库密码“{name}”";
    /// Host form: the vault password of a step is no longer there
    script_row_vault_missing: "a vault password that no longer exists", "已不存在的保险库密码";
    /// Button: add a step
    script_add: "Add step", "添加步骤";
    /// Button: edit
    edit: "Edit", "编辑";
    /// Button: remove
    remove: "Remove", "删除";
    /// Button: move up
    move_up: "Move up", "上移";
    /// Button: move down
    move_down: "Move down", "下移";
    /// Step form: the text to wait for
    step_expect: "Wait for", "等待文本";
    /// Step form: the text is a regular expression
    step_regex: "Regular expression", "正则表达式";
    /// Step form: send typed text
    step_send_text: "Text", "文本";
    /// Step form: send a vault password
    step_send_vault: "Vault password", "保险库密码";
    /// Step form: label of the answer kind
    step_send: "Send", "发送";
    /// Step form: the text to send
    step_text: "Text to send (Enter is added)", "要发送的文本（自动追加回车）";
    /// Step form: the timeout
    step_timeout: "Timeout (seconds)", "超时（秒）";
    /// Step form: no vault credential chosen
    step_no_credential: "Choose the vault password to send.", "请选择要发送的保险库密码。";
    /// Step form: the vault is locked, so no password can be chosen
    step_vault_locked: "Unlock the vault to choose one of its passwords.", "解锁保险库后才能选择其中的密码。";
    /// Step form: the vault holds no shared password
    step_vault_empty: "The vault holds no shared password yet.", "保险库中还没有共享密码。";
    /// Form: save
    save: "Save", "保存";
    /// Form: cancel
    cancel: "Cancel", "取消";
    /// Form: a number field holds no number
    not_a_number: "Enter a whole number.", "请输入整数。";
    /// Form: a pattern does not compile
    bad_pattern: "Not a valid regular expression: {reason}", "不是有效的正则表达式：{reason}";
    /// Form: a sending trigger sends nothing
    send_empty: "Enter the text to send.", "请填写要发送的文本。";
    /// Step form: no text to wait for
    form_expect_empty: "Enter the text to wait for.", "请填写要等待的文本。";
    /// Step form: the text to wait for is too long
    form_expect_long: "The text to wait for is limited to {max} characters.",
        "等待文本最多 {max} 个字符。";
    /// Step form: the timeout is out of range
    form_timeout_range: "Enter a timeout of 1 to {max} seconds.", "超时须为 1 到 {max} 秒。";
    /// Refusal: too many steps
    problem_too_many_steps: "A login script can hold at most {max} steps.",
        "登录脚本最多只能有 {max} 步。";
    /// Refusal: a step waits for nothing
    problem_expect_empty: "Step {step} has no text to wait for.", "第 {step} 步没有填写等待文本。";
    /// Refusal: a step waits for too long a text
    problem_expect_long: "Step {step} waits for text longer than {max} characters.",
        "第 {step} 步的等待文本超过 {max} 个字符。";
    /// Refusal: the text to send is too long
    problem_send_long: "The text to send is limited to {max} characters.",
        "要发送的文本最多 {max} 个字符。";
    /// Refusal: a step timeout out of range
    problem_timeout_range: "Step {step} needs a timeout of 1 to {max} seconds.",
        "第 {step} 步的超时须为 1 到 {max} 秒。";
    /// Refusal: too many triggers
    problem_too_many_triggers: "A trigger list can hold at most {max} triggers.",
        "触发器列表最多只能有 {max} 个触发器。";
    /// Refusal: a trigger without a name
    problem_trigger_name_empty: "Enter a name for the trigger.", "请填写触发器名称。";
    /// Refusal: a trigger name too long
    problem_trigger_name_long: "The trigger name is limited to {max} characters.",
        "触发器名称最多 {max} 个字符。";
    /// Refusal: a trigger without a pattern
    problem_pattern_empty: "Enter the pattern the trigger matches.", "请填写触发器的匹配模式。";
    /// Refusal: a trigger pattern too long
    problem_pattern_long: "The trigger pattern is limited to {max} characters.",
        "匹配模式最多 {max} 个字符。";
    /// Refusal: two triggers share an identifier
    problem_duplicate_trigger: "Two triggers share the identifier {id}.", "有两个触发器使用了相同的标识 {id}。";
    /// Triggers: title of the group
    triggers_title: "Triggers", "触发器";
    /// Triggers: what a host's triggers are
    triggers_hint_host: "Triggers of this connection watch its finished output lines, after the global ones in Settings.",
        "此连接的触发器检查其输出中已完成的行，在设置中的全局触发器之后执行。";
    /// Triggers: what the global triggers are
    triggers_hint_global: "Global triggers watch the finished output lines of every terminal. A sending trigger never fires in a full-screen program and waits at least its interval between two answers.",
        "全局触发器检查所有终端输出中已完成的行。发送类触发器不会在全屏程序中触发，两次发送之间至少间隔设定的时间。";
    /// Triggers: none yet
    triggers_empty: "No trigger yet.", "还没有触发器。";
    /// Triggers: add one
    triggers_add: "Add trigger", "添加触发器";
    /// Triggers: how often one fired
    triggers_count: "Fired {count} times", "已触发 {count} 次";
    /// Triggers: the switch of one
    triggers_enabled: "On", "启用";
    /// Triggers: a stopped one
    triggers_disabled: "Off", "停用";
    /// Triggers: highlight action
    action_highlight: "Highlight", "高亮";
    /// Triggers: notify action
    action_notify: "Notify", "通知";
    /// Triggers: send action
    action_send: "Send text", "发送文本";
    /// Trigger form: name
    trigger_name: "Name", "名称";
    /// Trigger form: pattern
    trigger_pattern: "Pattern (regular expression)", "匹配模式（正则表达式）";
    /// Trigger form: action
    trigger_action: "Action", "动作";
    /// Trigger form: colour
    trigger_color: "Colour", "颜色";
    /// Trigger form: text to send
    trigger_text: "Text to send (Enter is added)", "要发送的文本（自动追加回车）";
    /// Trigger form: interval
    trigger_interval: "Shortest interval (ms, at least 250)", "最小间隔（毫秒，不少于 250）";
    /// Settings: the global triggers could not be saved
    triggers_save_failed: "The triggers could not be saved: {reason}", "无法保存触发器：{reason}";
    /// A trigger's notification title
    notify_title: "Trigger \"{name}\" in {session}", "{session} 中的触发器“{name}”";
    /// Colour names
    color_red: "Red", "红";
    /// Colour names
    color_yellow: "Yellow", "黄";
    /// Colour names
    color_green: "Green", "绿";
    /// Colour names
    color_blue: "Blue", "蓝";
    /// Colour names
    color_magenta: "Magenta", "品红";
    /// Colour names
    color_cyan: "Cyan", "青";
}

// ---------------------------------------------------------------------------
// ZMODEM and trzsz inside a terminal (R8)
// ---------------------------------------------------------------------------

/// Declares [`InbandStrings`] and its two tables from one list, so a phrase cannot be
/// added in one language and forgotten in the other.
macro_rules! inband_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of file transfers inside a terminal (R8).
        pub struct InbandStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl InbandStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The in-band transfer strings in English.
        pub static ENGLISH_INBAND: InbandStrings = InbandStrings { $($field: $en,)* };
        /// The in-band transfer strings in Chinese.
        pub static CHINESE_INBAND: InbandStrings = InbandStrings { $($field: $zh,)* };
    };
}

inband_strings! {
    /// The pane line while a dropped upload waits for `trz`
    strip_waiting_trz: "trzsz: waiting for trz on the remote end…",
        "trzsz：等待远端 trz 响应…";
    /// The pane line while the user chooses files to send
    strip_choose_files: "{protocol}: the remote end waits for files. Choose them in the dialog.",
        "{protocol}：远端正在等待文件，请在对话框中选择。";
    /// The pane line while the user chooses a folder to send
    strip_choose_directory: "{protocol}: the remote end waits for a folder. Choose it in the dialog.",
        "{protocol}：远端正在等待文件夹，请在对话框中选择。";
    /// The pane line asking where received files go
    strip_save_to: "{protocol}: the remote end is sending files. Save them to {dir}?",
        "{protocol}：远端正在发送文件。保存到 {dir}？";
    /// The pane line while the remote end prepares the transfer
    strip_waiting: "{protocol}: waiting for the remote end. Esc or Ctrl+C cancels.",
        "{protocol}：正在等待远端。按 Esc 或 Ctrl+C 取消。";
    /// The pane line while files are sent
    strip_sending: "{protocol}: sending {count} file(s). Esc or Ctrl+C cancels.",
        "{protocol}：正在发送 {count} 个文件。按 Esc 或 Ctrl+C 取消。";
    /// The pane line while files are received
    strip_receiving: "{protocol}: receiving {count} file(s). Esc or Ctrl+C cancels.",
        "{protocol}：正在接收 {count} 个文件。按 Esc 或 Ctrl+C 取消。";
    /// The pane line while a stopped transfer waits for the remote end to let go
    strip_stopping: "{protocol}: stopping the transfer…", "{protocol}：正在停止传输…";
    /// Button: save into the offered folder
    save_here: "Save here", "保存到此处";
    /// Button: choose another folder
    choose_folder: "Choose folder…", "选择文件夹…";
    /// Button: stop the transfer
    cancel: "Cancel", "取消";
    /// Right-click entry of a terminal
    menu_upload: "Upload with trzsz…", "通过 trzsz 上传…";
    /// Toast: a handshake arrived in a broadcasting pane
    refused_title: "Files are not transferred while broadcast input is on",
        "广播输入开启时不能传输文件";
    /// Toast detail for the refusal
    refused_detail: "The transfer the remote program started was cancelled. Stop broadcasting, then start it again.",
        "已取消远端程序发起的传输。请关闭广播输入后重新发起。";
    /// Toast: `trz` never answered
    no_trzsz_title: "The remote end does not seem to have trzsz", "远端似乎未安装 trzsz";
    /// Toast detail: `trz` never answered
    no_trzsz_detail: "trz did not answer within 10 s. Install trzsz on the remote host, or upload another way.",
        "trz 在 10 秒内没有响应。请在远端安装 trzsz，或换用其他方式上传。";
    /// Toast: an upload was asked for while a transfer runs
    busy_title: "A transfer is already running in this terminal", "此终端中已有传输正在进行";
    /// Toast: the transfer failed
    failed_title: "{protocol} transfer failed", "{protocol} 传输失败";
    /// Why: the remote end went quiet
    error_timeout: "The remote end stopped answering for 30 s.", "远端 30 秒内没有响应。";
    /// Why: the remote program stopped
    error_remote_aborted: "The remote program stopped the transfer.", "远端程序中止了传输。";
    /// Why: the remote program said why
    error_remote: "The remote end reported: {reason}", "远端报告：{reason}";
    /// Why: the line carried something the protocol does not allow
    error_protocol: "The remote end sent data the protocol does not allow.", "远端发送了协议不允许的数据。";
    /// Why: a file's check value did not match
    error_checksum: "A file arrived damaged.", "有文件在传输中损坏。";
    /// Why: a local file could not be read or written
    error_local: "A local file could not be read or written: {reason}", "无法读写本地文件：{reason}";
    /// The overwrite question's third answer, for a protocol that can write elsewhere
    overwrite_rename: "Rename", "重命名";
    /// Why a received file was refused: its path would leave the save folder or names
    /// something this system cannot save safely
    unsafe_path: "The remote end named an unsafe path (outside the save folder, or a reserved name), so this file was not saved.",
        "远端给出的路径不安全（位于保存文件夹之外或为系统保留名称），未保存此文件。";
    /// Toast: files were dropped while a full-screen program runs
    full_screen_title: "A full-screen program is running, so files cannot be uploaded with trzsz",
        "全屏程序运行中，无法通过 trzsz 上传";
    /// Toast detail: why trz was not typed
    full_screen_detail: "Typing trz would go to that program. Exit it, then drop the files again.",
        "键入的 trz 会发给该程序。请先退出它，再重新拖入文件。";
}

/// The in-band transfer strings of one language.
#[must_use]
pub fn inband_for(locale: Locale) -> &'static InbandStrings {
    match locale {
        Locale::English => &ENGLISH_INBAND,
        Locale::Chinese => &CHINESE_INBAND,
    }
}

/// The automation strings of one language.
#[must_use]
pub fn automation_for(locale: Locale) -> &'static AutomationStrings {
    match locale {
        Locale::English => &ENGLISH_AUTOMATION,
        Locale::Chinese => &CHINESE_AUTOMATION,
    }
}

/// Why a login script or a trigger list was refused, in a language (R3).
///
/// The domain crate words its refusals in English; the window says them in its own
/// language with the step and the limit filled in.
#[must_use]
pub fn automation_problem_text(
    problem: &shellune_core::AutomationProblem,
    locale: Locale,
) -> String {
    use shellune_core::AutomationProblem as Problem;
    let strings = automation_for(locale);
    match problem {
        Problem::TooManySteps { max } => {
            fill(strings.problem_too_many_steps, &[("max", &max.to_string())])
        }
        Problem::EmptyExpect { step } => {
            fill(strings.problem_expect_empty, &[("step", &step.to_string())])
        }
        Problem::ExpectTooLong { step, max } => fill(
            strings.problem_expect_long,
            &[("step", &step.to_string()), ("max", &max.to_string())],
        ),
        Problem::SendTooLong { max } => {
            fill(strings.problem_send_long, &[("max", &max.to_string())])
        }
        Problem::TimeoutOutOfRange { step, max } => fill(
            strings.problem_timeout_range,
            &[("step", &step.to_string()), ("max", &max.to_string())],
        ),
        Problem::TooManyTriggers { max } => fill(
            strings.problem_too_many_triggers,
            &[("max", &max.to_string())],
        ),
        Problem::EmptyTriggerName => strings.problem_trigger_name_empty.to_owned(),
        Problem::TriggerNameTooLong { max } => fill(
            strings.problem_trigger_name_long,
            &[("max", &max.to_string())],
        ),
        Problem::EmptyPattern => strings.problem_pattern_empty.to_owned(),
        Problem::PatternTooLong { max } => {
            fill(strings.problem_pattern_long, &[("max", &max.to_string())])
        }
        Problem::DuplicateTrigger { id } => fill(
            strings.problem_duplicate_trigger,
            &[("id", &id.to_string())],
        ),
    }
}

// ---------------------------------------------------------------------------
// The window's start (R3)
// ---------------------------------------------------------------------------

/// Declares [`StartupStrings`] and its two tables from one list, so a phrase cannot be
/// added in one language and forgotten in the other.
macro_rules! startup_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the start page: the stage under the progress bar and the stop a
        /// failed stage makes.
        pub struct StartupStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl StartupStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The start strings in English.
        pub static ENGLISH_STARTUP: StartupStrings = StartupStrings { $($field: $en,)* };
        /// The start strings in Chinese.
        pub static CHINESE_STARTUP: StartupStrings = StartupStrings { $($field: $zh,)* };
    };
}

startup_strings! {
    /// Stage 1 under the bar, while it runs
    stage_settings: "Reading settings and theme", "正在读取设置与主题";
    /// Stage 2
    stage_hosts: "Reading hosts and known servers", "正在读取主机簿与已知主机";
    /// Stage 3
    stage_workspace: "Reading forwards, groups and workspace", "正在读取转发、分组与工作区";
    /// Stage 4
    stage_interface: "Preparing the interface", "正在准备界面";
    /// Every stage is done; the page comes next
    stage_done: "Ready", "准备就绪";
    /// Stop title: stage 1 failed
    failed_settings: "The settings could not be read", "无法读取设置";
    /// Stop title: stage 2 failed
    failed_hosts: "Couldn’t load host data", "无法读取主机数据";
    /// Stop title: stage 3 failed
    failed_workspace: "Forwards, groups or the workspace could not be read",
        "无法读取转发、分组或工作区";
    /// Stop title: stage 4 failed
    failed_interface: "The interface could not be prepared", "无法准备界面";
    /// Reason of a settings file that is not a settings document
    settings_unreadable: "{file} is not a settings file this version can read. The default settings are in use until one is changed.",
        "{file} 不是此版本能读取的设置文件。在修改任一设置之前，将使用默认设置。";
    /// Reason when a data file could not be read from disk
    storage_read_failed: "{file} could not be read.",
        "无法读取 {file}。";
    /// Reason when a data file is damaged or invalid
    storage_corrupt: "{file} is damaged or not a valid data file.",
        "{file} 已损坏或格式无效。";
    /// Reason when a data file uses a newer format version
    storage_unsupported_version: "{file} uses format {found}, which is newer than this version supports ({supported}).",
        "{file} 使用了更新的格式版本（{found}），当前版本最高支持 {supported}。";
    /// Fallback reason when a data file could not be loaded
    storage_failed: "{file} could not be loaded.",
        "无法加载 {file}。";
    /// Appends technical error detail after a localized summary
    error_detail: "{summary} ({detail})",
        "{summary}（详情：{detail}）";
    /// Visual cue above the stop buttons indicating the details area can scroll
    scroll_hint: "Scroll or use ↑/↓ / PageUp / PageDown for full details",
        "滚动或按 ↑/↓ / PageUp / PageDown 查看完整详情";
    /// Recovery choices underneath the stage name
    failed_hint: "Check the file in the data folder and try again, or continue with the data that loaded.",
        "请检查配置文件后重试，或仅使用已读取的数据继续启动。";
    retry: "Try again", "重新读取";
    /// Button: go on with what could be read
    continue_start: "Continue", "继续";
    /// Button: open the folder the files are in
    open_folder: "Open data folder", "打开配置文件夹";
}

/// The start strings of one language.
#[must_use]
pub fn startup_for(locale: Locale) -> &'static StartupStrings {
    match locale {
        Locale::English => &ENGLISH_STARTUP,
        Locale::Chinese => &CHINESE_STARTUP,
    }
}

// ---------------------------------------------------------------------------
// Keys and passwords of the vault (R1, ADR-7)
// ---------------------------------------------------------------------------

/// Declares [`SecurityStrings`] and its two tables from one list, so a phrase cannot
/// be added in one language and forgotten in the other.
macro_rules! security_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the settings' "keys and passwords" page and its dialogs.
        pub struct SecurityStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl SecurityStrings {
            /// Every string of the table, in declaration order, for the completeness
            /// test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The security strings in English.
        pub static ENGLISH_SECURITY: SecurityStrings = SecurityStrings { $($field: $en,)* };
        /// The security strings in Chinese.
        pub static CHINESE_SECURITY: SecurityStrings = SecurityStrings { $($field: $zh,)* };
    };
}

security_strings! {
    /// Settings category: keys, passwords and (later) trust and biometrics
    settings_category: "Security", "安全";
    /// The one page of the category this build draws
    settings_item: "Keys & passwords", "密钥与密码";
    /// Under the page's name
    settings_hint: "The SSH keys and connection passwords this app keeps in its own vault",
        "管理应用自身密码库保存的 SSH 密钥与连接密码";
    /// Sign-in method chooser entry
    method_label: "Application key", "应用密钥";
    /// Under the chooser entry
    method_hint: "Signs in with a private key kept in this app's vault; no key file is read",
        "使用应用密码库中的私钥登录，不再读取密钥文件";
    /// The connection form, when the method is chosen and the vault holds no key yet
    method_none: "The vault holds no application key yet. Import or generate one in Settings.",
        "密码库中还没有应用密钥，请先在设置中导入或生成。";
    /// The connection form, when the key the host names cannot be handed over
    managed_missing: "The vault cannot hand this key over. Open the keys page and check the vault.",
        "密码库无法提供这把密钥，请到密钥页检查密码库。";
    /// A desktop connection start, when the shared password it names cannot be
    /// handed over - the vault is locked, or the record is gone
    credential_unavailable: "The vault cannot hand this password over. Open the keys page and check the vault.",
        "密码库无法提供这个密码，请到密钥页检查密码库。";
    /// The connection form, naming the key that will sign
    managed_chosen: "Signing in with: {name}", "登录密钥：{name}";
    /// Search field placeholder of the page
    search_placeholder: "Search vault", "搜索密码库";
    search_help: "Search by name, username, comment, algorithm, fingerprint or host", "可搜索名称、用户名、备注、算法、指纹或关联主机";
    /// Section heading
    keys_title: "SSH keys", "SSH 密钥";
    vault_empty: "Your vault is empty", "密码库还没有记录";
    vault_get_started: "Import or generate an SSH key, or add a password to use with saved connections.", "可以导入或生成 SSH 密钥，也可以添加密码。保存后即可在连接配置中选用。";
    show_all: "Show all records", "显示全部记录";
    vault_entry: "Name and identity", "名称与身份";
    confirm_unbind: "Confirm unbind", "确认解绑";
    expand: "Expand", "展开";
    collapse: "Collapse", "收起";
    export_short: "Export", "导出";
    vault_usage: "Used by", "关联连接";
    vault_created: "Created", "创建时间";
    /// Section heading
    credentials_title: "Passwords", "密码";
    /// No key is in the vault
    empty_keys: "No key is in the vault yet.", "密码库中还没有密钥。";
    /// No password is in the vault
    empty_credentials: "No password is in the vault yet.", "密码库中还没有密码。";
    /// Nothing matches the search
    no_match: "No record matches the search.", "没有匹配的记录。";
    /// Chip of a key row
    kind_key: "SSH key", "SSH 密钥";
    /// Chip of a password row
    kind_credential: "Password", "密码";
    /// How many connections reference a record
    hosts_count: "{count} connections", "{count} 个连接";
    /// A record no connection references
    not_referenced: "Not used by a connection", "未被连接使用";
    /// Created caption
    created: "Created {date}", "创建于 {date}";
    /// Changed caption
    changed: "Changed {date}", "修改于 {date}";
    /// Button: import a private key
    import_key: "Import key…", "导入密钥…";
    /// Button: generate a key
    generate_key: "Generate key…", "生成密钥…";
    /// Button: new shared password
    new_password: "New password…", "新建密码…";
    /// Dialog button
    cancel: "Cancel", "取消";
    /// Dialog button
    save: "Save", "保存";
    /// Dialog button
    close: "Close", "关闭";
    /// Detail button
    edit: "Edit", "编辑";
    /// The copy control of one value a person copies elsewhere
    copy_value: "Copy", "复制";
    /// Detail button of a referenced record, per host
    unbind: "Unbind", "解绑";
    /// Detail button: a copy of a shared password with its own identity
    duplicate: "Independent copy", "独立副本";
    /// Detail button
    delete: "Delete", "删除";
    /// Detail button
    rotate: "Rotate…", "轮换…";
    /// Password reveal toggle
    show: "Show", "显示";
    /// Password hide toggle
    hide: "Hide", "隐藏";
    /// Detail label
    label_algorithm: "Algorithm", "算法";
    /// Detail label
    label_fingerprint: "Fingerprint", "指纹";
    /// Detail label
    label_public_key: "Public key (authorized_keys)", "公钥（authorized_keys）";
    /// Detail label
    label_comment: "Comment", "注释";
    /// Detail label
    label_user: "User", "用户名";
    /// Detail label
    label_password: "Password", "密码";
    /// Detail heading: the connections that reference this record
    referenced_by: "Used by", "使用的连接";
    /// Under the lists: the rule about secrets
    secrets_hidden: "Secrets stay hidden by default; show or copy one at a time.",
        "秘密默认不展示，可按需单独显示或复制。";
    /// Page line while a vault task runs on the background executor
    busy: "Working…", "处理中…";
    /// Notice prefix when the vault could not be opened or written
    vault_failed: "The vault could not be opened", "无法打开密码库";
    /// Notice prefix when a write was refused
    vault_refused: "The vault refused the change", "密码库拒绝了本次修改";
    /// Import dialog title
    import_title: "Import a private key", "导入私钥";
    /// Import dialog intro
    import_intro: "The key is re-protected by this app's vault. The original file is not changed, moved or read again.",
        "密钥导入后由应用密码库重新保护。原文件不会被修改、移动或再次读取。";
    /// Import field
    import_pem: "OpenSSH private key", "OpenSSH 私钥";
    import_paste: "Paste the full private key, including the BEGIN and END lines", "在此粘贴完整私钥，包含 BEGIN 和 END 行";
    import_optional: "Only for encrypted keys", "仅加密密钥需要填写";
    import_reading: "Reading…", "读取中…";
    import_regular_file: "Choose a private key file.", "请选择私钥文件。";
    import_empty_file: "This file is empty. Choose another file or paste the private key.", "文件为空，请选择其他文件或粘贴私钥。";
    import_changed: "Kept your edits. Select the file again to replace them.", "已保留你输入的内容。如需替换，请重新选择文件。";
    import_submit: "Import key", "导入密钥";
    import_passphrase: "Key passphrase", "密钥口令";
    /// Import field
    import_name: "Name", "名称";
    /// Import refusal: nothing typed
    import_missing: "Paste the private key text and give it a name.", "请粘贴私钥内容并填写名称。";
    /// Import refusal: same public key again, naming the record that holds it
    import_duplicate: "A key with this public key is already in the vault: {name}",
        "密码库中已有相同公钥的密钥：{name}";
    /// Import refusal: RSA below the floor this build accepts
    import_rsa_weak: "An RSA key of {bits} bits is too weak to import; 2048 is the least this build accepts.",
        "{bits} 位的 RSA 密钥过弱，不予导入；本应用最低接受 2048 位。";
    /// Import notice: allowed, but weaker than what this build generates
    import_rsa_small: "The RSA key is {bits} bits, below the 3072 this build generates; replacing it is worth planning.",
        "这把 RSA 密钥为 {bits} 位，低于本应用生成密钥的 3072 位，建议计划更换。";
    /// Generate dialog title
    generate_title: "Generate an SSH key", "生成 SSH 密钥";
    generate_submit: "Generate key", "生成密钥";
    key_record_changed: "This key has changed or is no longer available. Reopen its details before continuing.",
        "密钥已变更或不可用，请重新打开详情核对后再操作。";
    /// Generate field
    generate_name: "Name", "名称";
    /// Generate field
    generate_comment: "Comment (optional)", "注释（可选）";
    /// Refusal: no name
    name_required: "A name is required.", "名称不能为空。";
    /// Edit key dialog title
    edit_key_title: "Edit key details", "编辑密钥信息";
    /// Edit key dialog note
    edit_key_note: "Renaming changes neither the key material nor its fingerprint.",
        "重命名不会改变密钥本体和指纹。";
    /// Export dialog title
    export_title: "Export private key", "导出私钥";
    /// Export dialog intro
    export_intro: "Choose a passphrase for this file. Shellune won’t save it.",
        "请为导出文件设置独立口令，Shellune 不会保存该口令。";
    /// Export field
    export_passphrase: "Export passphrase", "导出口令";
    /// Export field
    export_confirm: "Confirm passphrase", "确认口令";
    /// Export checkbox: no passphrase at all
    export_plain: "Export without a passphrase (plain text)", "不加口令导出（明文）";
    /// The risk sentence a plain export shows
    export_plain_risk: "A plain export holds the private key unencrypted. Anyone who can read the file can use the key.",
        "明文导出的私钥不含加密。任何能读到该文件的人都可以使用这把密钥。";
    /// The second, explicit confirmation of a plain export
    export_plain_confirm: "I understand the risk and want a plain file", "我理解风险，确认导出明文";
    /// Export refusal: passphrase missing or mismatching
    export_passphrase_required: "Type the export passphrase the same way twice.", "请输入两次一致的导出口令。";
    /// Export refusal: the two differ
    export_mismatch: "The two passphrases are not the same", "两次输入的口令不一致";
    /// Export primary button
    export_choose: "Choose where to save…", "选择保存位置…";
    /// Export finished
    export_done: "Private key exported", "私钥已导出";
    /// Where the export went
    export_done_path: "Saved to {path}", "已保存到 {path}";
    /// Export failed
    export_failed: "The private key could not be exported", "私钥导出失败";
    /// Rotate dialog title
    rotate_title: "Rotate a key", "轮换密钥";
    /// Rotate dialog intro
    rotate_intro: "Move selected connections from “{name}” to a new key. Deploy the public key on the servers yourself.",
        "将所选连接从“{name}”迁移到新密钥。请自行将新公钥部署到服务器。";
    choose_all: "Select all", "全选";
    clear_choice: "Clear selection", "取消全选";
    rotate_all_required: "Keep the old key while any connections still use it.",
        "仍有连接使用旧密钥，需要保留这把密钥。";
    rotate_key_changed: "The key or its connections changed. Reopen the record to review the current bindings.",
        "密钥或关联连接已变更，请重新打开记录核对。";
    rotate_remaining: "Connections still using the old key · {count}. Move them before retiring it.",
        "仍有 {count} 个连接使用旧密钥，请先迁移这些连接再退役。";
    rotate_immediate_warning: "Deletion can’t be undone. Confirm you have another way to sign in before continuing.",
        "旧密钥将被永久删除，请确认还有其他方式登录服务器。";
    rotate_delete: "Rotate and delete old key", "轮换并删除旧密钥";
    rotate_submit: "Rotate key", "轮换密钥";
    /// Rotate field
    rotate_new_name: "New key name", "新密钥名称";
    /// Rotate heading
    rotate_hosts: "Connections to move", "要迁移的连接";
    /// Rotate checkbox
    rotate_retire: "Delete the old key immediately after moving", "迁移后立即删除旧密钥";
    /// Under the unchecked retire box
    rotate_keep_hint: "The old key is kept until you delete it yourself.", "旧密钥会保留，直到你自行删除。";
    /// Rotate refusal
    rotate_none: "Choose at least one connection to move.", "请至少选择一个要迁移的连接。";
    /// Rotate finished
    rotate_done: "{count} connections moved to the new key", "{count} 个连接已迁移到新密钥";
    /// Rotate result heading
    rotate_public: "New public key - deploy it on the servers", "新公钥——请部署到服务器";
    /// Delete key dialog title
    delete_key_title: "Delete a key", "删除密钥";
    /// Delete key dialog: the connections that will lose their sign-in
    delete_affected: "Affected connections · {count}", "受影响的连接 · {count}";
    usage_sign_in: "Sign-in", "登录";
    usage_proxy: "Proxy", "代理";
    usage_script: "Login script", "登录脚本";
    delete_indirect: "Deletion can’t be undone. Direct sign-ins will be unbound. Proxies and login scripts will keep their settings and need a replacement password.",
        "删除后无法撤销。直接登录的绑定会解除，代理和登录脚本会保留原配置，需要另选密码才能继续使用。";
    delete_warning: "You’ll need to set up sign-in again for these connections. This deletion can’t be undone.",
        "删除后，这些连接需要重新配置登录方式。删除操作无法撤销。";
    delete_changed: "The record or its connections changed. Review the updated details before deleting.",
        "记录或关联连接已更改。请核对最新信息，再确认删除。";
    delete_unavailable: "The record has changed or is no longer available. Reopen the vault to review it.",
        "这条记录已变更或不可用，请重新打开密码库核对。";
    /// Delete password dialog title
    delete_credential_title: "Delete a password", "删除密码";
    /// Delete finished (a key)
    delete_key_done: "Key deleted", "密钥已删除";
    /// Delete finished (a password)
    delete_credential_done: "Password deleted", "密码已删除";
    /// A record no connection references
    delete_none_affected: "No connections use this record. Deletion can’t be undone.",
        "当前没有连接使用这条记录。删除操作无法撤销。";
    /// New password dialog title
    new_credential_title: "New password", "新建密码";
    /// Field
    credential_name: "Name", "名称";
    /// Field
    credential_user: "User (optional)", "用户名（可选）";
    /// Field
    credential_password: "Password", "密码";
    /// Button: fill the field with a generated value
    generate_password: "Generate", "生成";
    /// Charset checkbox
    charset_letters: "Letters a-z A-Z", "字母 a-z A-Z";
    /// Charset checkbox
    charset_digits: "Digits 0-9", "数字 0-9";
    /// Charset checkbox
    charset_symbols: "Symbols", "符号";
    /// Length field label
    password_length: "Length", "长度";
    password_generator: "Password generator", "密码生成器";
    password_enter: "Enter a password or generate one below", "输入密码，或在下方生成";
    password_keep: "Leave blank to keep the current password", "留空保留现有密码";
    password_shared: "Connections using this password · {count}. Changes apply at the next sign-in.",
        "关联连接 · {count}。新密码将在下次登录时使用。";
    password_length_error: "Use a whole number from {min} to {max}. Your password hasn’t changed.",
        "请输入 {min} 到 {max} 之间的整数。当前密码已保留。";
    password_one_class: "Choose at least one character type.", "至少保留一种字符类型。";
    password_changed_elsewhere: "This password changed elsewhere. Reopen the record before saving.",
        "这条密码记录已在其他地方更改，请重新打开后再保存。";
    /// Refusal: neither typed nor generated
    password_missing: "Type a password or generate one.", "请输入或生成密码。";
    /// Edit password dialog title
    edit_credential_title: "Edit password", "编辑密码";
    /// Edit password field: empty keeps the current value
    edit_credential_password: "New password", "新密码";
    /// A saved password edit reached every referencing connection
    credential_edited: "Saved. Every connection that shares this password now uses the new value.",
        "已保存。共享此密码的所有连接即使用新值。";
    /// A password record was created
    credential_created: "Password saved", "密码已保存";
    /// An independent copy was created
    credential_duplicated: "Independent copy created; it changes on its own from here on.",
        "已创建独立副本，此后它单独变化。";
    /// One host was unbound
    unbind_done: "Unbound from {host}", "已解除与 {host} 的绑定";
    /// A vault job overlapped edits the user made meanwhile
    drift_kept: "Your edits to {names} were kept; the vault's reference change was applied on top of them.",
        "对 {names} 的修改已保留，密码库的引用变更在其之上生效。";
    /// A key record was saved (create, generate or metadata edit)
    key_saved: "Key saved", "密钥已保存";
    /// Hint under the host editor's key picker
    host_key_pick: "The key this host signs in with", "此主机使用的登录密钥";
    /// Hint under the host editor's shared-password picker
    host_credential_pick: "Use a password from the vault instead of typing one",
        "使用密码库中的共享密码，不再手动输入";
    /// Host editor: stop using a vault password
    host_credential_clear: "Type a password instead", "改为手动输入密码";
    /// Settings item: the host trust page
    trust_settings_item: "Host trust", "主机信任";
    /// Under the trust page's name
    trust_settings_hint: "The server fingerprints you have accepted, searchable and removable",
        "已接受的服务器指纹，可搜索、可删除";
    /// Search field placeholder of the trust page
    trust_search_placeholder: "Search by host, port, algorithm or fingerprint",
        "按主机、端口、算法或指纹搜索";
    /// Section heading of the trust list
    trust_title: "Accepted server identities", "已接受的服务器身份";
    /// No trust record exists
    trust_empty: "No server identity has been accepted yet.", "还没有接受过服务器身份。";
    /// Nothing matches the search
    trust_no_match: "No accepted identity matches the search.", "没有匹配的信任记录。";
    /// Row caption: where the record came from
    trust_from_vault: "Vault", "密码库";
    /// Row caption: where the record came from
    trust_from_this_mac: "This device", "本机";
    trust_both: "Vault + device", "密码库和本机";
    trust_conflict: "Keys differ", "指纹不同";
    trust_conflict_hint: "Connections use the vault key while unlocked. The device has a different key for the same algorithm.",
        "解锁后连接使用密码库中的密钥。本机为同一算法保存了另一枚指纹。";
    trust_conflict_remove: "Check both fingerprints. Removing this entry also removes the different key saved on this device.",
        "请核对两枚指纹。移除这条记录也会移除本机保存的另一把密钥。";
    trust_changed: "A saved identity changed. Check the current fingerprints and select again.",
        "信任记录已变化，请核对当前指纹后重新选择。";
    trust_partial: "The vault was updated. Check the remaining records on this device.",
        "密码库已更新，请检查本机保留的信任记录。";
    trust_write_failed: "Couldn’t update the trusted hosts on this device.", "未能更新本机信任记录。";
    trust_hidden: "{count} outside this search", "其中 {count} 条不在搜索结果中";
    trust_status: "Source", "来源";
    trust_endpoint: "Server", "服务器";
    trust_time: "Accepted", "接受时间";
    trust_shortcuts: "↑ ↓ Move · Space Select · Enter Details", "↑ ↓ 移动 · 空格选择 · 回车查看详情";
    trust_select_matches: "Select matches", "全选搜索结果";
    trust_deselect_matches: "Deselect matches", "取消选择当前结果";
    trust_empty_guide: "Accept a server key when connecting, or import an OpenSSH known_hosts file.",
        "连接时确认服务器指纹，或导入 OpenSSH 的 known_hosts 文件。";
    trust_export_scope: "Export all {count} identities, including entries outside this search.",
        "导出全部 {count} 条信任记录，包含当前搜索范围外的记录。";
    /// Detail label of a trust row
    trust_accepted: "Accepted {date}", "接受于 {date}";
    /// Delete dialog title of one trust record
    trust_delete_title: "Remove trusted identity", "移除信任身份";
    /// Delete dialog body
    trust_delete_body: "You’ll need to verify this key again on the next connection to {server}. Other algorithms stay trusted.",
        "下次连接 {server} 时，需要重新核验这把密钥。其他算法的信任记录会保留。";
    /// Delete dialog button
    trust_delete_action: "Remove", "移除";
    /// Delete finished
    trust_deleted: "Trusted identity removed", "已移除信任身份";
    /// Delete finished, naming the server
    trust_deleted_note: "Trusted identity removed for {server}", "已移除 {server} 的信任身份";
    /// Settings item: the lock and biometrics page
    lock_settings_item: "Lock & biometrics", "锁定与生物识别";
    /// Under the lock page's name
    lock_settings_hint: "When this device asks you to verify again before opening the vault",
        "此设备在何时要求重新验证后才能使用密码库";
    /// Lock status: the vault is open on this device
    lock_state_open: "Vault unlocked on this device", "密码库在此设备上已解锁";
    /// Lock status: the vault is locked
    lock_state_locked: "Vault locked", "密码库已锁定";
    /// Lock status while a verification is running
    lock_state_verifying: "Asking the system to verify you\u{2026}", "正在请求系统验证\u{2026}";
    /// Button: lock now
    lock_now: "Lock now", "立即锁定";
    /// Button: unlock now
    lock_unlock: "Unlock", "解锁";
    /// Switch label: unlock this device's vault with biometrics
    lock_biometric: "Unlock with biometrics", "使用生物识别解锁";
    /// Under the biometrics switch
    lock_biometric_hint: "Touch ID, Windows Hello or the system's own prompt, when this device offers one",
        "此设备支持时使用 Touch ID、Windows Hello 或系统提示";
    /// The biometric switch is on; the system says what it can do
    lock_capability_biometrics: "This device verifies with its biometric sensor.",
        "此设备使用生物识别传感器进行验证。";
    /// The system can re-verify the user, but not with biometrics
    lock_capability_system: "This device re-verifies with the system user (a password or PIN); it is not biometric strength.",
        "此设备以系统用户方式重新验证（密码或 PIN），并非生物识别强度。";
    /// The system offers nothing this app can call
    lock_capability_none: "This device offers no system verification this app can call.",
        "此设备没有可供应用调用的系统验证。";
    /// Label of the policy segmented control
    lock_policy_label: "Ask again", "重新验证时机";
    /// Policy choice
    lock_policy_unlock: "To unlock", "解锁时";
    /// Policy choice
    lock_policy_every: "Every sensitive operation", "每次敏感操作";
    /// Under the policy control, the unlock-vault choice
    lock_policy_unlock_hint: "One verification opens the vault until it locks again.",
        "验证一次即解锁密码库，直到再次锁定。";
    /// Under the policy control, the every-operation choice
    lock_policy_every_hint: "Showing or copying a password, signing with a managed key and exporting each verify again.",
        "显示或复制密码、使用受管密钥认证、导出等每次都重新验证。";
    /// Label of the idle lock field
    lock_idle_label: "Lock after idle", "空闲后锁定";
    /// Under the idle lock field
    lock_idle_hint: "Minutes without a sensitive use, 1 to 1440; a sleep counts.",
        "敏感操作空闲的分钟数（1 到 1440），休眠同样计入。";
    /// Refusal of the idle minutes field
    lock_idle_refusal: "Enter minutes between 1 and 1440.", "请输入 1 到 1440 之间的分钟数。";
    /// The saved lock choices could not be applied
    lock_settings_problem: "The saved lock choices could not be read; the defaults are in use.",
        "已保存的锁定设置无法读取，正在使用默认值。";
    /// Verification was cancelled; nothing opened
    lock_cancelled: "Verification was cancelled; the vault stays locked.", "验证已取消，密码库保持锁定。";
    /// Verification did not match; nothing opened
    lock_failed: "Verification did not match; the vault stays locked.", "验证未通过，密码库保持锁定。";
    /// The system could not ask right now
    lock_busy: "The system could not ask right now; try again in a moment.",
        "系统暂时无法弹出验证，请稍后再试。";
    /// The enrolled biometrics changed, so this device's protection was reset
    lock_enrollment_changed: "The enrolled biometrics changed, so biometric unlocking was turned off on this device. Verify with the current WebDAV password or sync passphrase, then turn it on again.",
        "已登记的生物识别发生变化，此设备的生物识别解锁已停用。请用当前 WebDAV 密码或同步口令重新解锁后再开启。";
    /// A sensitive operation was blocked while the vault is locked
    lock_blocked: "The vault is locked. Unlock it in Settings to use this.",
        "密码库已锁定，请在设置中解锁后再使用。";
    /// Re-enabling biometrics after it was reset needs a fresh verification
    lock_reenable_note: "Turning biometrics back on asks the system to verify you once.",
        "重新开启生物识别会请求系统验证一次。";
    /// Risk dialog: enabling on a machine with no system verification
    biometric_risk_title: "No system verification on this device",
        "此设备没有可用的系统验证";
    /// Risk dialog body: what the unlocked-session shape is and is not
    biometric_risk_body: "This device offers no verification this app can call, so the protection is the unlocked session itself: anyone using this device can open the vault. It is not biometric strength. The vault is never locked automatically in this shape, and the choice can be turned off at any time.",
        "此设备没有可供应用调用的系统验证，因此保护仅来自已解锁的用户会话：使用此设备的任何人都可以打开密码库。这不等同于生物识别强度。此形态下密码库不会自动锁定，且可随时关闭。";
    /// Risk dialog confirm button
    biometric_risk_confirm: "Turn on anyway", "仍然开启";
    /// Home sidebar & Vault workbench title
    vault_nav_title: "Vault", "密码库";
    /// Home sidebar trailing badge when vault is locked
    vault_locked_badge: "Locked", "已锁定";
    /// Command palette: open the vault workbench
    palette_open_vault: "Open vault", "打开密码库";
    /// Command palette detail for opening the vault
    palette_open_vault_hint: "SSH keys, shared passwords and connection bindings",
        "管理 SSH 密钥、共享密码与连接绑定";
    /// Command palette: create a shared password
    palette_new_password: "New shared password…", "新建共享密码…";
    /// Command palette: generate an SSH key
    palette_generate_key: "Generate SSH key…", "生成 SSH 密钥…";
    /// Command palette: import an SSH private key
    palette_import_key: "Import SSH key…", "导入 SSH 密钥…";
    /// Command palette: open host trust settings
    palette_open_trust: "Open host trust", "打开主机信任";
    /// Command palette: lock the vault immediately
    palette_lock_now: "Lock vault now", "立即锁定密码库";
    /// Command palette: unlock the vault
    palette_unlock_vault: "Unlock vault", "解锁密码库";
    /// Top bar tooltip when device lock is engaged and vault is unlocked
    topbar_lock_tip: "Vault unlocked — click to lock now", "密码库已解锁——点击立即锁定";
    /// Top bar tooltip when vault is locked
    topbar_unlock_tip: "Vault locked — click to unlock", "密码库已锁定——点击解锁";
    /// Filter segment: all records
    filter_all: "All", "全部";
    /// Filter segment: SSH keys only
    filter_keys: "SSH keys", "SSH 密钥";
    /// Filter segment: shared passwords only
    filter_credentials: "Shared passwords", "共享密码";
    /// Filter segment: records with no bound connection
    filter_unused: "Unused", "未绑定连接";
    /// Empty state when filtering for unused records
    empty_unused: "Every record in the vault is bound to at least one connection.",
        "密码库中的记录均已绑定到连接。";
    /// Empty-selection guide in the wide master-detail vault workbench
    detail_select_hint: "↑ ↓  Select a record    Enter  View details    Esc  Close details",
        "↑ ↓  选择记录    回车  查看详情    Esc  关闭详情";
    /// Tooltip for copying a key's public key
    copy_public_key: "Copy public key", "复制公钥";
    /// Tooltip for copying a key's fingerprint
    copy_fingerprint: "Copy fingerprint", "复制指纹";
    /// Tooltip for copying a credential's username
    copy_username: "Copy username", "复制用户名";
    /// Tooltip for copying a credential's password
    copy_password: "Copy password", "复制密码";
    /// Button in import private key dialog to choose a local file
    import_browse_file: "Browse file…", "浏览文件…";
    /// Error prefix when a chosen private key file could not be read
    import_file_failed: "Could not read key file", "无法读取密钥文件";
    /// Disabled tooltip on Rotate when no connection uses the key
    rotate_disabled_unused: "No connection uses this key yet, so there is nothing to rotate.",
        "尚无连接绑定此密钥，无需轮换。";
    /// Host trust page banner when the vault is locked
    trust_locked_hint: "The vault is locked. Server identities stored in the vault are hidden until you unlock it.",
        "密码库已锁定。保存在密码库中的服务器身份在解锁前不会显示。";
    /// Connection dialog locked state for application keys
    host_vault_locked_key: "The vault is locked. Unlock it to choose or add an application key.",
        "密码库已锁定，解锁后可选择或添加应用密钥。";
    /// Connection dialog locked state note when an application key is already bound
    host_vault_locked_bound_key: "This host already references a key in the locked vault; saving keeps that binding.",
        "此主机已绑定密码库中的密钥，直接保存将保留当前绑定。";
    /// Connection dialog locked state for shared passwords
    host_vault_locked_credential: "The vault is locked. Unlock it to pick or create a shared password.",
        "密码库已锁定，解锁后可选择或新建共享密码。";
    /// Connection dialog locked state when a shared password is already bound
    host_vault_locked_bound_credential: "This connection is bound to a shared password in the locked vault.",
        "此连接已绑定密码库中的共享密码（当前密码库已锁定）。";
    /// Warning chip when a bound vault key is missing
    vault_key_missing_chip: "Vault key missing", "密码库密钥缺失";
    /// Warning tooltip/message when a bound vault key is missing
    vault_key_missing_tip: "The application key bound to this host is no longer in the vault. Pick or create another key.",
        "此主机绑定的应用密钥已不在密码库中，请重新选择或创建密钥。";
    /// Warning chip when a bound shared password is missing
    vault_credential_missing_chip: "Shared password missing", "共享密码缺失";
    /// Warning tooltip/message when a bound shared password is missing
    vault_credential_missing_tip: "The shared password bound to this connection is no longer in the vault. Pick another or type a password.",
        "此连接绑定的共享密码已不在密码库中，请重新选择或手动输入密码。";
    /// Toast after a password copy, with when the clipboard forgets it
    password_copied_clears: "Password copied · clears in {seconds} s", "密码已复制 · {seconds} 秒后清除";
    /// Tooltip of the hide button: a shown password hides itself
    reveal_hides_after: "Hides by itself after {seconds} s", "{seconds} 秒后自动隐藏";
    /// Filter: records that are worth a look
    filter_attention: "Needs attention", "需要关注";
    /// Filter with its count
    filter_attention_count: "Needs attention ({count})", "需要关注（{count}）";
    /// Empty state of the needs-attention filter
    empty_attention: "Nothing needs attention: every key is of a recommended size and every password is at least fair.",
        "没有需要关注的记录：所有密钥都达到推荐强度，所有密码强度均不低于“一般”。";
    /// Row chip of a password whose strength is weak
    weak_chip: "Weak", "弱";
    /// Row chip of an RSA key below the recommended size
    legacy_chip: "Legacy size", "长度不足";
    /// Detail card warning on an RSA key below the recommended size
    key_legacy_note: "This RSA key is {bits} bits, below the {recommended} this app generates. Rotate the connections that use it to a new key when you can.",
        "这把 RSA 密钥为 {bits} 位，低于本应用生成的 {recommended} 位。建议尽快把使用它的连接轮换到新密钥。";
    /// Detail card warning on a weak stored password
    credential_weak_note: "This password is weak. Generate a longer one and change it on the servers that use it.",
        "此密码强度较弱。建议生成更长的密码，并在使用它的服务器上同步修改。";
    /// Strength meter label in the password dialogs
    strength_label: "Strength: {level}", "强度：{level}";
    /// Strength meter detail: the estimate in bits
    strength_bits: "about {bits} bits", "约 {bits} 位";
    /// Strength levels
    strength_weak: "Weak", "弱";
    /// Strength levels
    strength_fair: "Fair", "一般";
    /// Strength levels
    strength_strong: "Strong", "强";
    /// Strength levels
    strength_very_strong: "Very strong", "很强";
    /// Strength hint for a pattern-like password
    strength_pattern: "a repeated or sequential pattern", "存在重复或连续模式";
    /// Trust row: copy the full fingerprint
    trust_copy_fingerprint: "Copy fingerprint", "复制指纹";
    /// Vault banner: connections that sign in with a file only this device has
    key_files_banner: "{count} connections sign in with a key file that exists only on this device, so they cannot connect from your other devices. Move the keys into the vault: they are kept encrypted, travel with sync and work on Windows, macOS and Linux alike.",
        "有 {count} 个连接使用仅存在于本机的密钥文件登录，在其他设备上无法连接。把密钥移入密码库后，它们会加密保存、随同步传输，并可在 Windows、macOS 和 Linux 上通用。";
    /// Vault banner button
    key_files_move: "Move keys into vault", "移入密码库";
    /// After moving key files into the vault
    key_files_done: "{keys} keys are in the vault; {hosts} connections now sign in with them on every device.",
        "已有 {keys} 把密钥存入密码库；{hosts} 个连接现在可在所有设备上使用它们登录。";
    /// After moving, some could not be moved
    key_files_partly: "{done} Not moved: {skipped}", "{done} 未能移入：{skipped}";
    /// A key file that could not be read
    key_file_unreadable: "{path} (the file could not be read)", "{path}（无法读取文件）";
    /// An encrypted key file no remembered passphrase opens
    key_file_locked: "{path} (encrypted; open the connection, type its passphrase and choose Move into vault)",
        "{path}（已加密；请打开该连接，输入口令后点击“移入密码库”）";
    /// A key file that is not a supported key
    key_file_refused: "{path} ({reason})", "{path}（{reason}）";
    /// Host dialog: move the chosen key file into the vault
    host_key_to_vault: "Move into vault", "移入密码库";
    /// Host dialog: why
    host_key_to_vault_hint: "A key file path only works on this device. Move the key into the vault so this connection works on every synced device, on any platform.",
        "密钥文件路径只在本机有效。把密钥移入密码库后，此连接可在所有同步设备、任何平台上使用。";
    /// Post-quantum hybrid key chip
    pq_chip: "PQ Hybrid", "抗量子混合";
    /// Compatibility notice shown when a post-quantum hybrid key kind is selected
    generate_pq_notice: "Requires OpenSSH 10.6+ on the remote server. Connecting to older servers? Switch to Ed25519.",
        "需服务端运行 OpenSSH 10.6+；连接存量旧版服务器请改选 Ed25519。";
    /// One-click switch button to Ed25519 inside the PQ notice
    generate_switch_ed25519: "Use Ed25519", "改用 Ed25519";
    /// Export dialog KDF strength selector label
    export_kdf_label: "Key derivation strength (bcrypt-pbkdf)", "密钥派生强度（bcrypt-pbkdf）";
    /// Export KDF preset: standard 32 rounds
    export_kdf_standard: "Standard (32)", "标准（32 轮）";
    /// Export KDF preset: recommended 100 rounds
    export_kdf_recommended: "Recommended (100)", "推荐（100 轮）";
    /// Export KDF preset: high 200 rounds
    export_kdf_high: "High (200)", "高强度（200 轮）";
    /// Export checkbox: also write companion .pub public key file
    export_include_pub: "Also write companion .pub public key file", "同时写出配套的 .pub 公钥文件";
    /// Rotate dialog stage 1 guidance
    rotate_stage1_hint: "Keep the old key until you’ve deployed and tested the new one.",
        "建议先保留旧密钥，部署并验证新密钥后再退役。";
    /// Rotate stage 2 button: retire previous key after deployment confirmation
    rotate_retire_old_action: "Deployed — Retire old key", "已部署——退役旧密钥";
    /// Rotate stage 2 dismiss button: keep previous key
    rotate_keep_old_action: "Keep old key", "保留旧密钥";
    /// Rotate stage 2 completed notice
    rotate_retired_done: "Old key retired", "旧密钥已退役";
    /// Global & per-host SSH transport security profile label
    ssh_profile_title: "SSH transport security profile", "SSH 传输安全档位";
    /// Settings description for SSH transport security profile
    ssh_profile_hint: "Controls preferred key exchange, ciphers, and host key algorithms for SSH sessions.",
        "控制 SSH 会话优先协商的密钥交换、加密套件与主机密钥算法。";
    /// Per-host option inheriting global security profile
    ssh_profile_global: "Follow global ({profile})", "跟随全局（{profile}）";
    /// Profile name: Modern
    ssh_profile_modern: "Modern", "现代安全";
    /// Profile description: Modern
    ssh_profile_modern_hint: "Prefers post-quantum mlkem768x25519-sha256 KEX and AEAD ciphers; compatible with modern servers.",
        "优先使用 mlkem768x25519-sha256 抗量子密钥交换和 AEAD 加密。";
    /// Profile name: Strict Post-Quantum
    ssh_profile_strict_pq: "Strict PQ", "严格抗量子";
    /// Profile description: Strict Post-Quantum
    ssh_profile_strict_pq_hint: "Requires post-quantum hybrid KEX (mlkem768x25519-sha256) and AEAD ciphers; refuses weaker servers.",
        "仅允许抗量子混合 KEX（mlkem768x25519-sha256）与 AEAD 加密套件，不满足则拒绝连接。";
    /// Profile name: Legacy Compat
    ssh_profile_legacy: "Legacy compat", "老旧设备兼容";
    /// Profile description: Legacy Compat
    ssh_profile_legacy_hint: "Adds classical DH/CBC/SHA-1 fallbacks after modern algorithms for older network devices.",
        "在现代算法之后追加经典 DH/CBC/SHA-1 兼容算法，用于老旧网络设备。";
    /// Active SSH session badge when PQ KEX is negotiated
    session_security_pq_badge: "PQ KEX", "抗量子 KEX";
    /// Active SSH session badge when classical KEX is negotiated
    session_security_classic_badge: "Classic KEX", "经典 KEX";
    /// Active SSH session badge when weak crypto is negotiated
    session_security_weak_badge: "Weak crypto", "弱加密警示";
    /// Negotiated security popover heading
    session_security_title: "Negotiated SSH security", "SSH 协商安全详情";
    /// Negotiated security row label
    session_security_kex: "Key exchange", "密钥交换";
    /// Negotiated security row label
    session_security_host_key: "Host key", "主机密钥";
    /// Negotiated security row label
    session_security_cipher: "Cipher", "加密算法";
    /// Negotiated security row label
    session_security_mac: "MAC", "消息认证";
    /// Negotiated security row label
    session_security_auth: "Authentication", "认证方式";
    /// Negotiated security PQ active note
    session_security_pq_active: "Post-quantum key exchange active", "已启用抗量子密钥交换";
    /// Negotiated security PQ inactive note
    session_security_pq_inactive: "Classical key exchange only", "仅协商经典密钥交换";
    /// Negotiated security warnings heading
    session_security_warnings: "Security notices", "安全提示";
    /// Prompt heading when server presents an additional host key algorithm
    trust_additional_title: "Additional server key algorithm", "服务器新增算法主机密钥";
    /// Prompt body when server presents an additional host key algorithm
    trust_additional_body: "This server already has trusted key(s) under another algorithm ({existing}). Confirm adding this new algorithm key:",
        "此服务器已信任其他算法的主机密钥（{existing}）。请核验后确认是否新增此算法密钥：";
    /// Public key details label
    trust_public_key_label: "Public key", "公钥";
    /// SSH randomart label
    trust_randomart_label: "Visual fingerprint (randomart)", "可视化指纹（randomart）";
    /// Button to inspect trust entry public key & randomart
    trust_details_action: "Details", "详情";
    /// Dialog title for trust entry details
    trust_details_title: "Trusted server key details", "受信任主机密钥详情";
    /// Button to import OpenSSH known_hosts
    trust_import_known_hosts: "Import known_hosts…", "导入 known_hosts…";
    /// Button to export OpenSSH known_hosts
    trust_export_known_hosts: "Export known_hosts…", "导出 known_hosts…";
    trust_reading: "Reading known_hosts…", "正在读取 known_hosts…";
    trust_review_import: "Review server keys", "核对待导入的主机密钥";
    trust_add_new: "Import new keys ({count})", "导入 {count} 条新密钥";
    trust_incoming: "New", "新增";
    trust_existing: "Duplicates", "重复";
    trust_conflicts: "Conflicts", "冲突";
    trust_skipped: "Skipped", "跳过";
    trust_line: "Line {line}", "第 {line} 行";
    trust_add_hint: "Only the new keys below will be added. Make sure you trust their source.",
        "只会添加下列新密钥，请确认文件来源可信。";
    trust_existing_hint: "These keys are already trusted or appear earlier in this file. They won’t be added again.",
        "这些密钥已受信任或已在文件中出现，不会重复添加。";
    trust_conflict_hint_import: "A different key already exists or appears earlier in the file. The conflicting key will be skipped.",
        "已有记录或文件中较早的行使用了不同密钥。下列冲突的密钥不会导入。";
    trust_skipped_hint: "These entries can’t be used as host keys. Check the line numbers in the original file.",
        "下列内容无法用作主机密钥，可按行号核对原文件。";
    trust_keep: "Keep", "保留";
    trust_skip: "Skip", "跳过";
    trust_skip_revoked: "Key marked as revoked", "密钥已被吊销";
    trust_skip_cert: "Certificate authority entry", "证书颁发机构记录";
    trust_skip_hashed: "Hashed hostname", "主机名已哈希";
    trust_skip_pattern: "Host pattern or exclusion", "通配符或排除规则";
    trust_skip_invalid: "Invalid host, port or key format", "主机、端口或密钥格式无效";
    trust_skip_revoked_detail: "A revoked key can’t be added as a trusted host key.", "同一密钥的其他记录也不会导入。";
    trust_skip_cert_detail: "A CA entry identifies the issuer of a certificate.",
        "证书颁发机构用于验证证书，无法作为单台服务器的密钥。";
    trust_skip_hashed_detail: "The file doesn’t contain a readable server address.", "文件中没有可读取的服务器地址。";
    trust_skip_pattern_detail: "Use an individual hostname or IP address for a server.", "请使用单台服务器的主机名或 IP 地址。";
    trust_skip_invalid_detail: "Expected a host, a key algorithm and a Base64 public key.", "每行应包含主机、密钥算法和 Base64 公钥。";
    trust_file_empty: "No server keys found in this file.", "此文件中没有主机密钥。";
    trust_import_changed: "Saved keys changed. Reopen the file to compare it with the latest records.",
        "已保存的密钥发生变化，请重新打开文件核对最新记录。";
    trust_export_failed: "Couldn’t export known_hosts", "未能导出 known_hosts";
    /// Structured summary after importing known_hosts
    trust_import_done: "Imported {imported} · {already} duplicates · {conflicts} conflicts · {skipped} skipped",
        "新增 {imported} 条 · 重复 {already} 条 · 冲突 {conflicts} 条 · 跳过 {skipped} 条";
    /// Summary after exporting known_hosts
    trust_export_done: "Exported {count} trusted identities to {path}",
        "已导出 {count} 条受信任身份至 {path}";
    /// Trust batch selection: select all
    trust_select_all: "Select all", "全选";
    /// Trust batch selection: clear selection
    trust_clear_selection: "Clear", "取消选择";
    /// Trust batch delete button
    trust_batch_delete: "Remove selected ({count})", "批量移除（{count}）";
    /// Trust batch delete dialog title
    trust_batch_delete_title: "Remove {count} trusted identities", "批量移除 {count} 条受信任身份";
    /// Trust batch delete dialog body
    trust_batch_delete_body: "Each key will be removed from the locations shown below. You’ll need to verify these keys again when connecting.",
        "将从下列位置移除所选密钥。下次连接时，需要重新核验这些密钥。";
    /// Trust batch delete finished notice
    trust_batch_deleted: "Removed {count} trusted identities", "已移除 {count} 条受信任身份";
    /// Randomart heading for previously stored key
    trust_stored_randomart: "Previously trusted key", "此前信任的密钥";
    /// Randomart heading for newly presented key
    trust_presented_randomart: "Presented key now", "当前服务器出示的密钥";
    /// Local master passphrase section title
    master_title: "Local master passphrase", "本地主密码";
    /// Local master passphrase section description
    master_hint: "Protects this device's vault unseal key with Argon2id + AES-256-GCM. Stays strictly on this device and never breaks WebDAV sync.",
        "使用 Argon2id + AES-256-GCM 保护本机密码库解封密钥。仅存本机，不影响 WebDAV 同步兼容性。";
    /// Local master passphrase status when configured
    master_status_active: "Local master passphrase enabled", "已启用本地主密码保护";
    /// Local master passphrase status when not configured
    master_status_off: "Not set — vault unseals automatically with the OS keyring",
        "未设置——当前通过系统钥匙串自动解封";
    /// Button: set up local master passphrase
    master_setup_action: "Set up master passphrase…", "设置本地主密码…";
    /// Button: change local master passphrase
    master_change_action: "Change passphrase…", "修改主密码…";
    /// Button: disable local master passphrase
    master_disable_action: "Disable…", "关闭主密码…";
    /// Button: forgot / reset local master passphrase
    master_reset_action: "Forgot passphrase? Reset…", "忘记主密码？重置…";
    /// Dialog title: setup local master passphrase
    master_setup_title: "Set up local master passphrase", "设置本地主密码";
    /// Dialog intro: setup local master passphrase
    master_setup_intro: "Your local unseal key will be encrypted on disk and removed from the plain OS keyring. Remember this passphrase — it cannot be recovered.",
        "本机解封密钥将加密落盘并从明文系统钥匙串移除。请牢记此主密码，忘记后无法绕过解密。";
    /// Dialog title: unlock with local master passphrase
    master_unlock_title: "Unlock vault with master passphrase", "输入本地主密码解锁密码库";
    /// Dialog intro: unlock with local master passphrase
    master_unlock_intro: "Enter this device's local master passphrase to unseal the vault.",
        "请输入此设备的本地主密码以解封密码库。";
    /// Dialog title: change local master passphrase
    master_change_title: "Change local master passphrase", "修改本地主密码";
    /// Dialog title: disable local master passphrase
    master_disable_title: "Disable local master passphrase", "关闭本地主密码";
    /// Dialog intro: disable local master passphrase
    master_disable_intro: "Enter your current master passphrase to move the unseal key back to the OS keyring.",
        "请输入当前主密码，验证通过后将解封密钥迁回系统钥匙串。";
    /// Dialog title: reset forgotten local master passphrase
    master_reset_title: "Reset forgotten local master passphrase", "重置遗忘的本地主密码";
    /// Dialog warning: reset forgotten local master passphrase
    master_reset_warning: "A forgotten local master passphrase cannot be bypassed or decrypted. Resetting removes this device's vault-local-master.json and locked local vault so you can start fresh (or pull again from WebDAV sync).",
        "遗忘的本地主密码无法绕过或解密。重置将删除本机 vault-local-master.json 及无法解封的本机密码库文件，随后可重新建立或从 WebDAV 同步拉取。";
    /// Secondary confirmation checkbox for resetting forgotten local master passphrase
    master_reset_confirm: "I understand this cannot recover local-only vault records",
        "我已理解此操作无法找回仅存本机的密码库记录";
    /// Field label: current master passphrase
    master_current_label: "Current master passphrase", "当前主密码";
    /// Field label: new master passphrase
    master_new_label: "New master passphrase", "新主密码";
    /// Field label: confirm master passphrase
    master_confirm_label: "Confirm master passphrase", "确认主密码";
    /// Refusal: empty master passphrase
    master_passphrase_required: "Enter a non-empty master passphrase.", "请输入非空的本地主密码。";
    /// Refusal: mismatched master passphrases
    master_mismatch: "The two master passphrases do not match.", "两次输入的主密码不一致。";
    /// Refusal: wrong master passphrase
    master_wrong: "Incorrect local master passphrase. Your vault file was not changed.",
        "本地主密码错误，原密码库文件未受任何改动。";
    /// Notice: enabled local master passphrase
    master_enabled_done: "Local master passphrase enabled", "已启用本地主密码保护";
    /// Notice: changed local master passphrase
    master_changed_done: "Local master passphrase updated", "本地主密码已修改";
    /// Notice: disabled local master passphrase
    master_disabled_done: "Local master passphrase disabled", "已关闭本地主密码保护";
    /// Notice: reset local master passphrase
    master_reset_done: "Local master passphrase reset", "本地主密码已重置";
}

/// The security strings of one language.
#[must_use]
pub fn security_for(locale: Locale) -> &'static SecurityStrings {
    match locale {
        Locale::English => &ENGLISH_SECURITY,
        Locale::Chinese => &CHINESE_SECURITY,
    }
}

// ---------------------------------------------------------------------------
// Runbook Notes (R1, R2, R3, R4)
// ---------------------------------------------------------------------------

/// Declares [`NotesStrings`] and its two tables from one list.
macro_rules! notes_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the Runbook notes modal, session side panel, and Settings toggle.
        pub struct NotesStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl NotesStrings {
            /// Every string of the table, in declaration order, for the completeness test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The notes strings in English.
        pub static ENGLISH_NOTES: NotesStrings = NotesStrings { $($field: $en,)* };
        /// The notes strings in Chinese.
        pub static CHINESE_NOTES: NotesStrings = NotesStrings { $($field: $zh,)* };
    };
}

notes_strings! {
    /// Tool title and toolbar button
    title: "Runbooks", "运维手册";
    /// Subtitle for standalone manager
    subtitle: "Executable Markdown runbooks scoped globally or to saved hosts and groups",
        "支持全局或关联主机/分组的可执行 Markdown 运维手册";
    /// Plaintext warning in editor (R2)
    plaintext_warning: "Saved as plain text: keep passwords, keys and tokens out.",
        "运维手册以明文保存，请勿存放密码、私钥或令牌。";
    /// Search placeholder
    search_placeholder: "Search runbooks by title, tag, or body", "按标题、标签或正文搜索运维手册";
    /// Empty list
    empty: "No runbooks yet", "暂无运维手册";
    /// Empty search
    empty_search: "No runbooks match the current filter", "没有符合当前筛选条件的运维手册";
    /// New note action
    new_note: "New runbook", "新建手册";
    /// Edit note action
    edit: "Edit", "编辑";
    /// Save note action
    save: "Save", "保存";
    /// Cancel edit action
    cancel: "Cancel", "取消";
    /// Delete note action
    delete: "Delete", "删除";
    /// Confirm delete button
    delete_confirm: "Delete note", "确认删除";
    /// Confirm delete prompt
    delete_prompt: "Delete \"{title}\"?", "删除“{title}”？";
    /// Field: title
    field_title: "Title", "标题";
    /// Field: title placeholder
    field_title_placeholder: "e.g. Nginx 502 triage checklist", "例如：Nginx 502 排障步骤";
    /// Field: tags
    field_tags: "Tags", "标签";
    /// Field: tags placeholder. It carries the comma rule so the label stays one word
    /// that fits its column at the largest text.
    field_tags_placeholder: "Comma-separated: ops, nginx, prod", "用逗号分隔：运维, nginx, 生产";
    /// Field: scope
    field_scope: "Scope", "关联作用域";
    /// Field: body
    field_body: "Markdown body", "Markdown 正文";
    /// Field: body placeholder
    field_body_placeholder: "Write steps and fenced ```sh command blocks…",
        "编写排障步骤与 ```sh 命令代码块……";
    /// Scope labels
    scope_all: "All", "全部";
    /// Scope label for current session relevance
    scope_session: "This session", "当前会话";
    /// Side panel: the session scope segment, short for the panel's one filter row (ADR-3)
    scope_session_short: "Session", "会话";
    /// Scope label: global
    scope_global: "Global", "全局";
    /// Scope label: host
    scope_host: "Host", "主机";
    /// Scope label: group
    scope_group: "Group", "分组";
    /// Scope label: dangling
    scope_dangling: "Unlinked", "失效关联";
    /// Dangling host scope tag
    dangling_host: "Deleted host", "已删除主机";
    /// Dangling group scope tag
    dangling_group: "Deleted group", "已删除分组";
    /// Dangling notice banner
    dangling_notice: "The linked host or group no longer exists. Your note content is intact — rebind it below.",
        "该笔记关联的主机或分组已不存在，正文已完整保留，可在下方重新归属。";
    /// Rebind action button
    rebind: "Rebind scope", "重新归属";
    /// Rebind to global
    rebind_global: "Move to Global", "转为全局笔记";
    /// Rebind to current host
    rebind_current_host: "Link to {name}", "关联到 {name}";
    /// Rebind to group
    rebind_group: "Link to group {path}", "关联到分组 {path}";
    /// Attach note to AI button (R3)
    attach_to_ai: "Attach to AI", "附带到 AI";
    /// Read error banner title (R4)
    read_error_title: "Notes file could not be loaded", "无法加载运维笔记文件";
    /// Read error banner hint (R4)
    read_error_hint: "The file on disk was left untouched. Fix or restore it before saving new notes.",
        "磁盘上的原文件未被覆写；请先修复或恢复该文件后再保存新笔记。";
    /// Read error banner: reads the file again
    read_retry: "Retry", "重试";
    /// Write error banner title
    write_error_title: "Your last change was not saved", "上次修改未保存";
    /// Write error banner: the next step
    write_error_hint: "Check the disk space and the file's permissions, then make the change again.",
        "请检查磁盘空间和文件权限，然后重新操作。";
    /// Toast: saved
    toast_saved: "Runbook saved", "运维手册已保存";
    /// Toast: deleted
    toast_deleted: "Runbook deleted", "运维手册已删除";
    /// Toast: rebound
    toast_rebound: "Runbook scope updated", "手册关联已更新";
    /// Toast: appended
    toast_appended: "Appended to runbook \"{title}\"", "已追加到手册“{title}”";
    /// Toast: attached to AI
    toast_attached_ai: "Attached runbook to AI context", "已将手册附带到 AI 上下文";
    /// Palette / menu entries
    palette_open: "Open Runbooks", "打开运维手册";
    /// Palette: new note
    palette_new: "New Runbook", "新建运维手册";
    /// Palette: toggle side panel
    palette_toggle_panel: "Toggle Runbooks side panel", "切换会话运维手册侧栏";
    /// Host menu entry
    host_menu_notes: "Runbooks", "查看运维手册";
    /// All tags chip
    all_tags: "All tags", "全部标签";
    /// Validation errors
    problem_empty_title: "Enter a title for this note.", "请填写笔记标题。";
    /// Validation: title too long
    problem_title_long: "The title cannot exceed {max} characters.", "标题不能超过 {max} 个字符。";
    /// Validation: control char in title
    problem_title_control: "The title cannot contain control characters.", "标题不能包含控制字符。";
    /// Validation: body too long
    problem_body_long: "The body cannot exceed {max} characters.", "正文不能超过 {max} 个字符。";
    /// Validation: too many tags
    problem_too_many_tags: "A note can have at most {max} tags.", "每条笔记最多包含 {max} 个标签。";
    /// Validation: empty tag
    problem_empty_tag: "Tags cannot be blank.", "标签不能为空。";
    /// Validation: tag too long
    problem_tag_long: "Each tag cannot exceed {max} characters.", "单个标签不能超过 {max} 个字符。";
    /// Validation: control char in tag
    problem_tag_control: "Tags cannot contain control characters.", "标签不能包含控制字符。";
    /// Validation: unknown id
    problem_unknown: "This note is no longer in the library.", "该笔记已不在列表中。";
    /// Save failed
    save_failed: "Could not save notes: {reason}", "保存笔记失败：{reason}";
    /// Trigger of the tag filter while no tag is chosen
    filter_tag: "Tag", "标签";
    /// Tooltip of the button that clears a group, host or tag filter
    filter_clear: "Clear filter", "清除筛选";
    /// Side panel: the one drop-down of groups and tags while neither is chosen (ADR-3)
    filter_menu: "Filter", "筛选";
    /// Side panel: tooltip of the drop-down of groups and tags
    filter_menu_hint: "Filter by group or tag", "按分组或标签筛选";
    /// Line under the empty notes list
    empty_body: "Write a runbook once and run its commands from any session.",
        "把排障步骤写成笔记，之后可在任意会话中直接运行其中的命令。";
    /// Line under an empty filtered list
    empty_search_body: "The scope or tag hides every note here. Clear the conditions to see them all.",
        "当前作用域或标签筛选隐藏了所有笔记，清除条件即可查看全部。";
    /// An empty list when only the search hides the notes
    empty_query: "No notes match \u{201c}{query}\u{201d}", "没有笔记匹配\u{201c}{query}\u{201d}";
    /// Line under a list emptied by the search alone
    empty_query_body: "Check the spelling, or search by a title, a tag or a command in the body.",
        "检查拼写，或改用标题、标签或正文中的命令搜索。";
    /// Button that clears the search of an empty list
    clear_search: "Clear search", "清除搜索";
    /// Button that clears the search, the scope and the tag at once
    filter_clear_all: "Clear all", "清除全部条件";
    /// When a note was last changed, in its detail header
    updated: "Updated {time}", "更新于 {time}";
    /// A note without body text in the list
    no_body: "No body yet", "暂无正文";
    /// Tooltip of the detail's delete button
    delete_hint: "Delete this note", "删除此笔记";
    /// Inline question before an edited note is left
    discard_prompt: "Save changes to this runbook?", "要保存对这本手册的修改吗？";
    /// Inline question before an edited note is left for another session
    discard_prompt_session: "Discard your unsaved changes and switch sessions?",
        "放弃未保存的修改并切换会话？";
    /// Inline question before an edited note is left for the AI assistant
    discard_prompt_ai: "Save changes before opening the AI assistant?",
        "打开 AI 助手前保存修改吗？";
    /// Button that leaves the editor and drops its changes
    discard_confirm: "Discard", "放弃";
    /// Button that stays in the editor
    keep_editing: "Keep editing", "继续编辑";
    /// Under an edited draft whose note was changed elsewhere meanwhile
    changed_elsewhere: "Updated elsewhere. Save asks which version to keep.",
        "已在别处更新，保存时会询问保留哪个版本。";
    /// Under a draft whose note was deleted meanwhile
    removed_elsewhere: "Deleted elsewhere. Save adds it back as a new note.",
        "已在别处删除，保存会重新添加为新笔记。";
    /// Inline question before a save replaces a change made elsewhere
    overwrite_prompt: "Updated elsewhere. Keep your draft or load the latest?",
        "已在别处更新，保留你的草稿还是载入最新版本？";
    /// Button that saves the draft over the change made elsewhere
    overwrite_confirm: "Keep mine", "保留我的";
    /// Button that drops the draft and shows the change made elsewhere
    overwrite_load: "Load latest", "载入最新";
    /// Under the editor: what it holds is on disk
    state_saved: "Saved", "已保存";
    /// Under the editor: what it holds is not on disk
    state_unsaved: "Unsaved", "未保存";
    /// Explicit heading when editing an existing note (R6)
    edit_note: "Edit note", "编辑笔记";
    /// Note editor mode: raw Markdown editor (R6)
    mode_edit: "Edit", "编辑";
    /// Note editor mode: live rendered Markdown preview (R6)
    mode_preview: "Preview", "预览";
    /// Note editor mode: side-by-side editor and live preview in wide modal (R6)
    mode_split: "Split", "分栏";
    /// Formatting toolbar: H2 heading
    fmt_h2: "H2", "标题";
    /// Formatting toolbar tooltip: H2 heading
    fmt_h2_hint: "Insert level-2 heading (## )", "插入二级标题 (## )";
    /// Formatting toolbar: bold
    fmt_bold: "Bold", "粗体";
    /// Formatting toolbar tooltip: bold
    fmt_bold_hint: "Wrap selection in bold (**text**)", "加粗选中文本 (**文本**)";
    /// Formatting toolbar: inline code
    fmt_code: "Code", "行内代码";
    /// Formatting toolbar tooltip: inline code
    fmt_code_hint: "Wrap selection in inline code (`code`)", "包裹为行内代码 (`代码`)";
    /// Formatting toolbar: fenced code block
    fmt_code_block: "Code block", "代码块";
    /// Formatting toolbar tooltip: fenced code block
    fmt_code_block_hint: "Insert fenced command block", "插入命令代码块";
    /// Formatting toolbar: task checklist item
    fmt_checklist: "Checklist", "任务项";
    /// Formatting toolbar tooltip: task checklist item
    fmt_checklist_hint: "Insert task checkbox (- [ ] )", "插入任务清单项 (- [ ] )";
    /// Formatting toolbar: monospace toggle
    fmt_mono: "Mono", "等宽";
    /// Formatting toolbar tooltip: monospace toggle
    fmt_mono_hint: "Toggle monospace font for editing", "切换等宽字体编辑";
    /// Empty body message inside live Markdown preview
    preview_empty: "Nothing to preview yet", "暂无可预览内容";
    /// Chip-based tag input placeholder
    tags_input_placeholder: "Add tag…", "添加标签…";
    /// Persistent tag format guidance (R6)
    tags_format_hint: "Enter/comma adds · Backspace removes",
        "回车/逗号添加 · 退格移除";
    /// Tooltip for removing one tag chip
    tag_remove_hint: "Remove #{tag}", "移除 #{tag}";
    /// Tooltip for clicking a tag pill in reader to filter
    tag_filter_hint: "Filter notes by #{tag}", "按 #{tag} 筛选笔记";
    /// Tooltip for clicking an active tag pill in reader to clear filter
    tag_filter_clear_hint: "Clear #{tag} filter", "清除 #{tag} 筛选";
    /// Prefix label before existing tag autocomplete pills
    tag_suggestions_label: "Existing:", "已有标签：";
    /// Pin note action
    pin: "Pin", "置顶";
    /// Unpin note action
    unpin: "Unpin", "取消置顶";
    /// Tooltip/badge for a pinned note
    pinned_badge: "Pinned", "已置顶";
    /// Toast: note pinned
    toast_pinned: "Note pinned to top", "笔记已置顶";
    /// Toast: note unpinned
    toast_unpinned: "Note unpinned", "已取消置顶";
    /// Sort choice: most recently updated first
    sort_updated: "Recently updated", "最近更新";
    /// Sort choice: alphabetical by title
    sort_title: "Title (A–Z)", "按标题排序";
    /// Tooltip on sort trigger
    sort_hint: "Sort notes", "排序方式";
    /// Tooltip on detail more-actions trigger
    more_actions: "More note actions", "更多笔记操作";
    /// Duplicate note action
    duplicate: "Duplicate", "创建副本";
    /// Title format for duplicated note
    duplicate_title: "{title} (copy)", "{title}（副本）";
    /// Toast: duplicated
    toast_duplicated: "Note duplicated", "已创建笔记副本";
    /// Copy full note Markdown action
    copy_markdown: "Copy Markdown", "复制 Markdown";
    /// Export note as .md file action
    export_markdown: "Export .md…", "导出 .md…";
    /// Toast: exported Markdown file
    toast_exported: "Exported Markdown to {file}", "已导出 Markdown 到 {file}";
    /// Toast: failed to export Markdown file
    export_failed: "Could not export note: {reason}", "导出笔记失败：{reason}";
    /// Side panel note page: tooltip of the button back to the list
    back_to_list: "Back to notes", "返回笔记列表";
    /// Parameter-fill dialog heading for Insert
    template_title_insert: "Fill command parameters", "填写命令参数";
    /// Parameter-fill dialog heading for Run
    template_title_run: "Fill parameters before running", "运行前填写命令参数";
    /// Parameter-fill dialog subtitle
    template_subtitle: "Values are substituted literally before sending to the terminal.",
        "参数将按字面值替换后再交由终端处理。";
    /// Placeholder for each parameter input field
    template_var_placeholder: "Value for {var}", "输入 {var} 的值";
    /// Label above live substituted preview
    template_preview: "Command preview", "命令预览";
    /// Inline validation error when a template parameter is blank
    template_missing_problem: "Fill in every parameter before continuing.",
        "请先填写所有参数再继续。";
    /// Confirm button for parameterized Insert
    template_confirm_insert: "Insert command", "插入命令";
    /// Confirm button for parameterized Run
    template_confirm_run: "Continue to run…", "继续运行…";
    /// Default value hint in parameter fill dialog
    template_default_hint: "Default: {value}", "默认：{value}";
    /// Auto-filled from session/memory hint in parameter fill dialog
    template_prefilled_hint: "Pre-filled from session", "已从当前会话预填";
    /// Reset all checked checkboxes in a checklist runbook
    reset_checklist: "Reset checklist", "重置复选框";
    /// Toast after resetting checklist checkboxes
    toast_checklist_reset: "Checklist reset", "复选框已重置";
    /// Compact task progress badge in list/detail
    task_progress: "{done}/{total} done", "已完成 {done}/{total}";
    /// Import Markdown file button/menu action
    import_markdown: "Import .md…", "导入 .md…";
    /// Toast when importing a Markdown file fails
    import_failed: "Could not import Markdown: {reason}", "导入 Markdown 失败：{reason}";
    /// Outline / TOC button tooltip in note detail
    outline_button: "Outline", "目录";
    /// Outline popover heading
    outline_title: "Sections", "章节目录";
    /// Starter template button label in blank new note editor
    starter_templates: "Templates", "模板";
    /// Starter template: Incident Triage
    template_incident: "Incident triage", "故障排查";
    /// Starter template: Deployment Checklist
    template_deploy: "Deploy checklist", "发布清单";
    /// Starter template: Service Runbook
    template_service: "Service runbook", "服务运维";
    /// Terminal right-click menu: save selection to note
    terminal_save_selection: "Save selection to note", "保存选中内容到笔记";
    /// Command block drawer: save block to note
    terminal_save_block: "Save block to note", "保存命令块到笔记";
    /// Toolbar button: italic
    toolbar_italic: "Italic", "斜体";
    /// Toolbar button tooltip: italic
    toolbar_italic_hint: "Italic (*text*)", "斜体（*文本*）";
    /// Toolbar button: link
    toolbar_link: "Link", "链接";
    /// Toolbar button tooltip: link
    toolbar_link_hint: "Insert link ([text](url))", "插入链接（[文本](url)）";
    /// Toolbar button: quote
    toolbar_quote: "Quote", "引用";
    /// Toolbar button tooltip: quote
    toolbar_quote_hint: "Blockquote or callout (> )", "引用或提示块（> ）";
    /// Filter bar group header: hosts with notes
    filter_hosts_group: "Hosts", "主机";
    /// Filter chip: host filter
    filter_host_prefix: "Host: {name}", "主机：{name}";
    /// Editor character counter label
    body_chars_count: "{count} / {max} chars", "{count} / {max} 字";
    /// Navigation rail section: hosts
    nav_hosts: "Hosts", "主机";
    /// Navigation rail section: groups
    nav_groups: "Groups", "分组";
    /// Navigation rail section: tags
    nav_tags: "Tags", "标签";
    /// Navigation rail multi-tag tooltip
    nav_tags_multi_hint: "Click tags to combine filters", "可多选标签组合筛选";
    /// Side panel focus reading toggle
    focus_reading: "Focus reading", "专注阅读";
    /// Side panel exit focus reading tooltip
    exit_focus_reading: "Exit focus reading", "退出专注阅读";
    /// In-note find button tooltip
    find_in_note: "Find in note", "笔记内查找";
    /// In-note find input placeholder
    find_placeholder: "Find in this note…", "在当前笔记中查找……";
    /// In-note find zero matches
    find_no_matches: "No matches", "无匹配";
    /// In-note find match counter
    find_matches: "{current} of {total}", "第 {current} / {total} 项";
    /// In-note find previous match
    find_prev: "Previous match", "上一个匹配";
    /// In-note find next match
    find_next: "Next match", "下一个匹配";
    /// In-note find close button
    find_close: "Close find", "关闭查找";
    /// Formatting toolbar: H1 heading
    fmt_h1: "H1", "一级标题";
    /// Formatting toolbar tooltip: H1 heading
    fmt_h1_hint: "Toggle level-1 heading (# )", "切换一级标题 (# )";
    /// Formatting toolbar: H3 heading
    fmt_h3: "H3", "三级标题";
    /// Formatting toolbar tooltip: H3 heading
    fmt_h3_hint: "Toggle level-3 heading (### )", "切换三级标题 (### )";
    /// Formatting toolbar: strikethrough
    fmt_strike: "Strike", "删除线";
    /// Formatting toolbar tooltip: strikethrough
    fmt_strike_hint: "Toggle strikethrough (~~text~~)", "切换删除线 (~~文本~~)";
    /// Formatting toolbar: unordered list
    fmt_bullet: "List", "列表";
    /// Formatting toolbar tooltip: unordered list
    fmt_bullet_hint: "Toggle bullet list (- )", "切换无序列表 (- )";
    /// Formatting toolbar: ordered list
    fmt_numbered: "1. List", "编号";
    /// Formatting toolbar tooltip: ordered list
    fmt_numbered_hint: "Toggle numbered list (1. )", "切换有序列表 (1. )";
    /// Formatting toolbar: table scaffold
    fmt_table: "Table", "表格";
    /// Formatting toolbar tooltip: table scaffold
    fmt_table_hint: "Insert Markdown table", "插入 Markdown 表格";
    /// Formatting toolbar: GitHub callout
    fmt_callout: "Callout", "提示块";
    /// Formatting toolbar tooltip: GitHub callout
    fmt_callout_hint: "Insert GitHub callout (> [!NOTE])", "插入提示块 (> [!NOTE])";
    /// Formatting toolbar: Runbook variable placeholder
    fmt_var: "Var", "变量";
    /// Formatting toolbar tooltip: Runbook variable placeholder
    fmt_var_hint: "Insert Runbook placeholder ({{var}})", "插入 Runbook 参数占位符 ({{var}})";
    /// Formatting toolbar tooltip: grouped overflow formatting menu (R8)
    fmt_more_hint: "More formatting & insert", "更多格式与插入";
    /// Formatting overflow menu group heading: headings and inline text styles (R8)
    fmt_group_text: "Headings & text", "标题与文本";
    /// Formatting overflow menu group heading: lists, callouts, tables, links and variables (R8)
    fmt_group_blocks: "Structure & blocks", "结构与块";
    /// Editor template menu group: built-in templates
    templates_builtin_group: "Built-in templates", "内置模板";
    /// Editor template menu group: custom templates
    templates_custom_group: "Custom templates", "自定义模板";
    /// Editor template menu action: save current draft as template
    template_save_as: "Save draft as template…", "将当前草稿存为模板…";
    /// Editor template menu action: manage custom templates
    template_manage: "Manage templates…", "管理自定义模板…";
    /// Custom template manager dialog title
    template_manager_title: "Custom note templates", "自定义笔记模板";
    /// Custom template manager dialog subtitle
    template_manager_subtitle: "Reusable Markdown templates synced across your devices.",
        "可在设备间同步复用的 Markdown 笔记模板。";
    /// Custom template manager: new template button
    template_new: "New template", "新建模板";
    /// Custom template manager: template name field
    template_name_field: "Template name", "模板名称";
    /// Custom template manager: template name placeholder
    template_name_placeholder: "e.g. Post-mortem report", "例如：故障复盘报告";
    /// Custom template manager: default title field
    template_title_field: "Default title", "默认标题";
    /// Custom template manager: default title placeholder
    template_title_placeholder: "Optional note title skeleton", "可选的默认标题骨架";
    /// Custom template manager: save button
    template_save_btn: "Save template", "保存模板";
    /// Custom template manager: insert into editor button
    template_insert_btn: "Insert into draft", "插入到草稿";
    /// Custom template manager: empty list state
    template_empty: "No custom templates yet", "暂无自定义模板";
    /// Toast: template saved
    toast_template_saved: "Note template saved", "笔记模板已保存";
    /// Toast: template deleted
    toast_template_deleted: "Note template deleted", "笔记模板已删除";
    /// Template validation: empty name
    template_problem_empty_name: "Enter a template name.", "请填写模板名称。";
    /// Template validation: name too long
    template_problem_name_long: "The template name cannot exceed {max} characters.",
        "模板名称不能超过 {max} 个字符。";
    /// Template validation: control char in name
    template_problem_name_control: "The template name cannot contain control characters.",
        "模板名称不能包含控制字符。";
    /// Template validation: too many templates
    template_problem_too_many: "At most {max} custom templates can be saved.",
        "最多可保存 {max} 个自定义模板。";
    /// Template validation: unknown template id
    template_problem_unknown: "This template no longer exists.", "该模板已不存在。";
    /// Bulk select toggle button
    bulk_select: "Select", "批量选择";
    /// Exit bulk select mode
    bulk_select_done: "Done", "完成选择";
    /// Bulk export selected notes
    bulk_export_selected: "Export {count} selected…", "导出已选 {count} 篇…";
    /// Bulk export visible notes
    bulk_export_visible: "Export visible (.md)…", "批量导出当前列表 (.md)…";
    /// Bulk import multiple Markdown files
    bulk_import: "Import .md files…", "批量导入 .md 文件…";
    /// Toast: bulk export succeeded
    toast_bulk_exported: "Exported {count} notes to {dir}", "已导出 {count} 篇笔记到 {dir}";
    /// Toast: bulk import succeeded
    toast_bulk_imported: "Imported {count} notes", "已导入 {count} 篇笔记";
    /// Toast: captured terminal text was clamped to MAX_NOTE_BODY_CHARS
    toast_capture_truncated: "Captured text exceeded the note size limit and was truncated.",
        "采集内容超过单篇笔记字符上限，已安全截断。";
    /// Runbook multi-step card title
    runbook_steps_title: "Runbook steps", "Runbook 步骤执行";
    /// Runbook multi-step progress badge
    runbook_progress: "{done}/{total} steps", "已完成 {done}/{total} 步";
    /// Runbook single step label
    runbook_step_label: "Step {index}", "步骤 {index}";
    /// Runbook action: run next pending/failed step
    runbook_run_next: "Run next", "执行下一步";
    /// Runbook action: run this step
    runbook_run_step: "Run", "运行";
    /// Runbook action: reset step run statuses
    runbook_reset: "Reset run", "重置进度";
    /// Runbook step status: pending
    runbook_status_pending: "Pending", "未执行";
    /// Runbook step status: submitted
    runbook_status_submitted: "Submitted", "已提交";
    /// Runbook step status: succeeded
    runbook_status_succeeded: "Succeeded", "成功";
    /// Runbook step status: failed
    runbook_status_failed: "Failed", "失败";
    /// Runbook step exit code badge
    runbook_exit_code: "Exit {code}", "退出码 {code}";
    /// Runbook step manual mark succeeded tooltip
    runbook_mark_done: "Mark succeeded", "标为成功";
    /// Runbook step manual mark failed tooltip
    runbook_mark_failed: "Mark failed", "标为失败";
    /// Host scope mismatch warning title
    host_mismatch_title: "Target host mismatch", "目标主机不匹配";
    /// Host scope mismatch warning body
    host_mismatch_body: "This note is bound to {expected}, but the active terminal is {actual}.",
        "该笔记绑定于 {expected}，但当前活跃终端为 {actual}。";
    /// Active terminal description when local shell
    host_mismatch_local: "a local shell", "本地终端";
    /// Confirm running command on mismatched active terminal anyway
    host_mismatch_run_anyway: "Run on active terminal anyway", "仍在当前终端执行";
    /// Detail header button: jump to an open matching session
    jump_to_session: "Jump to session", "跳转活跃会话";
    /// Detail header button: connect the bound host
    connect_target_host: "Connect {name}", "连接 {name}";
    /// Editor toolbar button: insert saved snippet
    insert_snippet: "Snippet", "快捷命令";
    /// Editor toolbar tooltip: insert saved snippet
    insert_snippet_hint: "Insert a saved snippet as a code block",
        "将已保存的快捷命令插入为代码块";
    /// Empty snippet picker message
    insert_snippet_empty: "No saved snippets yet", "暂无已保存的快捷命令";
    /// Parameter fill hint when prefilled from live session metadata
    template_builtin_hint: "Live from active session", "实时取自当前活跃会话";
    /// Empty-state secondary button: start a note from a template
    from_template: "From template", "从模板创建";
    /// Empty-state secondary button: import Markdown notes
    import_markdown_action: "Import Markdown", "导入 Markdown";
    /// Navigation rail item: every note in the library
    nav_all_notes: "All notes", "全部笔记";
    /// Navigation rail item: notes scoped globally
    nav_global_notes: "Global notes", "全局笔记";
    /// Compact search placeholder for the single-row notes list toolbar
    search_short: "Search notes…", "搜索笔记…";
}

/// The notes strings of one language.
#[must_use]
pub fn notes_for(locale: Locale) -> &'static NotesStrings {
    match locale {
        Locale::English => &ENGLISH_NOTES,
        Locale::Chinese => &CHINESE_NOTES,
    }
}

/// Why a Runbook note cannot be saved, in a language.
#[must_use]
pub fn note_problem_text(problem: &shellune_core::NoteProblem, locale: Locale) -> String {
    let strings = notes_for(locale);
    match problem {
        shellune_core::NoteProblem::EmptyTitle => strings.problem_empty_title.to_owned(),
        shellune_core::NoteProblem::TitleTooLong { max } => {
            fill(strings.problem_title_long, &[("max", &max.to_string())])
        }
        shellune_core::NoteProblem::ControlCharacterInTitle => {
            strings.problem_title_control.to_owned()
        }
        shellune_core::NoteProblem::BodyTooLong { max } => {
            fill(strings.problem_body_long, &[("max", &max.to_string())])
        }
        shellune_core::NoteProblem::TooManyTags { max } => {
            fill(strings.problem_too_many_tags, &[("max", &max.to_string())])
        }
        shellune_core::NoteProblem::EmptyTag => strings.problem_empty_tag.to_owned(),
        shellune_core::NoteProblem::TagTooLong { max } => {
            fill(strings.problem_tag_long, &[("max", &max.to_string())])
        }
        shellune_core::NoteProblem::ControlCharacterInTag => strings.problem_tag_control.to_owned(),
        shellune_core::NoteProblem::Unknown { .. } => strings.problem_unknown.to_owned(),
    }
}

/// Why a custom note template cannot be saved, in a language.
#[must_use]
pub fn note_template_problem_text(
    problem: &shellune_core::NoteTemplateProblem,
    locale: Locale,
) -> String {
    let strings = notes_for(locale);
    match problem {
        shellune_core::NoteTemplateProblem::EmptyName => {
            strings.template_problem_empty_name.to_owned()
        }
        shellune_core::NoteTemplateProblem::NameTooLong { max } => fill(
            strings.template_problem_name_long,
            &[("max", &max.to_string())],
        ),
        shellune_core::NoteTemplateProblem::ControlCharacterInName => {
            strings.template_problem_name_control.to_owned()
        }
        shellune_core::NoteTemplateProblem::TooManyTemplates { max } => fill(
            strings.template_problem_too_many,
            &[("max", &max.to_string())],
        ),
        shellune_core::NoteTemplateProblem::Unknown { .. } => {
            strings.template_problem_unknown.to_owned()
        }
        shellune_core::NoteTemplateProblem::InvalidContent(inner) => {
            note_problem_text(inner, locale)
        }
    }
}

// ---------------------------------------------------------------------------
// Built-in AI Assistant & R1 Workspace Modules (R1, R5, R6, R9)
// ---------------------------------------------------------------------------

/// Declares [`AiStrings`] and its two tables from one list.
macro_rules! ai_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the Built-in AI Assistant, Settings modules, and provider management.
        pub struct AiStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl AiStrings {
            /// Every string of the table, in declaration order, for the completeness test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The AI strings in English.
        pub static ENGLISH_AI: AiStrings = AiStrings { $($field: $en,)* };
        /// The AI strings in Chinese.
        pub static CHINESE_AI: AiStrings = AiStrings { $($field: $zh,)* };
    };
}

ai_strings! {
    /// Settings category label
    settings_category: "AI & workspace", "AI 与工作区";
    /// Settings item: module toggles (R1)
    settings_modules: "Feature modules", "功能模块开关";
    /// Settings item hint: module toggles
    settings_modules_hint: "Turning off a module stops its activity and keeps saved data.",
        "关闭模块会停止相关任务，已保存的数据会保留。";
    /// Toggle row: Runbook Notes
    module_notes_label: "Runbook notes", "运维笔记";
    /// Toggle row hint: Runbook Notes
    module_notes_hint: "Link notes to hosts and groups.",
        "把 Markdown 笔记关联到主机或分组。";
    /// Toggle row: Built-in AI Assistant
    module_ai_label: "Built-in AI assistant", "内置 AI 助手";
    /// Toggle row hint: Built-in AI Assistant
    module_ai_hint: "Share context for troubleshooting.",
        "选择要发送的内容，让 AI 协助排障。";
    /// Settings item: AI providers (R5)
    settings_providers: "AI providers", "AI 模型提供商";
    /// Settings item hint: AI providers
    settings_providers_hint: "Add a provider, test the connection, then select a default model. Keys are encrypted in the vault.",
        "添加提供商并测试连接，再选择默认模型。密钥加密保存。";
    /// Add provider button
    add_provider: "Add provider", "新增提供商";
    /// Edit provider button
    edit_provider: "Edit", "编辑";
    /// Set default provider button
    set_default: "Set default", "设为默认";
    /// Default provider badge
    default_badge: "Default", "默认";
    /// Delete provider button
    delete_provider: "Delete", "删除";
    /// Confirm delete provider
    delete_provider_confirm: "Delete provider", "确认删除";
    /// No providers configured message
    no_providers: "No AI providers configured yet", "尚未配置 AI 模型提供商";
    /// Open AI provider settings button
    open_provider_settings: "Configure providers", "配置模型提供商";
    /// Field: provider name
    field_name: "Name", "名称";
    /// Field: provider name placeholder
    field_name_placeholder: "e.g. OpenAI, Claude, Local Ollama", "例如：OpenAI、Claude、本地 Ollama";
    /// Field: protocol
    field_protocol: "Protocol", "协议类型";
    /// Protocol option: OpenAI Chat Completions
    protocol_openai: "OpenAI Chat Completions", "OpenAI Chat Completions（聊天补全）";
    /// Protocol option: OpenAI Responses
    protocol_openai_responses: "OpenAI Responses", "OpenAI Responses（响应）";
    /// Explains the Responses endpoint appended to the base URL
    protocol_responses_hint: "Uses the Responses API. The client appends /responses unless the base URL already ends in it.",
        "使用 Responses API；若 Base URL 尚未以 /responses 结尾，客户端会自动追加。";
    /// Explains unauthenticated and existing-key behavior
    api_key_help: "Leave blank for a service that accepts requests without a key.", "服务无需认证时可留空。";
    api_key_saved: "Leave blank to keep the key in your vault. Enter a new key to replace it.", "留空将保留密码库中的密钥。输入新密钥可替换。";
    api_key_reuse: "Use the key saved for {from} at {to}", "允许将 {from} 的已存密钥用于 {to}";
    api_key_reuse_problem: "Confirm the new destination, enter another key or remove the saved key.", "请确认新地址、输入其他密钥，或移除已存密钥。";
    api_key_replacing: "Saving will replace the key in your vault.", "保存后将替换密码库中的密钥。";
    api_key_removing: "Saving will remove the key from your vault.", "保存后将从密码库移除密钥。";
    /// Protocol option: Anthropic
    protocol_anthropic: "Anthropic", "Anthropic 协议";
    /// Field: base URL
    field_base_url: "Base URL", "接口地址 (Base URL)";
    /// Field: base URL placeholder
    field_base_url_placeholder: "https://api.openai.com/v1", "https://api.openai.com/v1（或 http://127.0.0.1:11434/v1）";
    /// Field: model
    field_model: "Default model", "默认模型";
    /// Field: model placeholder
    field_model_placeholder: "e.g. gpt-4.1 or claude-sonnet-4-20250514", "例如：gpt-4.1 或 claude-sonnet-4-20250514";
    /// Field: API key
    field_api_key: "API key (stored in encrypted Vault)", "API Key（加密存入密码库）";
    /// Field: API key placeholder
    field_api_key_placeholder: "Enter API key", "输入 API Key";
    /// Clear stored API key toggle
    clear_api_key: "Remove stored API key", "清除已存 API Key";
    /// Key stored badge
    key_stored_badge: "Key in Vault", "密钥已入密码库";
    /// Key not set badge
    key_none_badge: "No API key", "无 API Key";
    /// Insecure HTTP warning badge
    insecure_http_badge: "Plaintext HTTP", "明文 HTTP";
    /// Insecure HTTP confirmation checkbox label (R5)
    insecure_http_confirm: "Allow unencrypted HTTP. Requests and API keys will be sent in plain text.",
        "允许此地址使用明文 HTTP。请求内容和 API Key 都将以明文发送。";
    /// Save provider button
    save_provider: "Save provider", "保存提供商";
    /// Saving provider button
    saving_provider: "Saving…", "保存中…";
    /// Unsaved provider edits question
    provider_discard_prompt: "Discard unsaved provider changes?", "放弃未保存的提供商修改？";
    /// Keep the provider editor and its current input
    provider_keep_editing: "Keep editing", "继续编辑";
    /// Discard and perform the originally requested action
    provider_discard_confirm: "Discard changes", "放弃修改";
    /// Cancel provider edit
    cancel: "Cancel", "取消";
    /// AI assistant panel title
    panel_title: "AI assistant", "AI 助手";
    /// Explicit context privacy hint (R6)
    context_privacy_hint: "Terminal output is never sent automatically. Attach only what you want to share.",
        "不会自动读取或上传终端内容，仅发送您显式附带的上下文。";
    /// Attach selection button
    attach_selection: "+ Selection", "+ 选中文本";
    /// Attach command block button
    attach_block: "+ Command block", "+ 命令块";
    /// Attach host metadata button
    attach_host: "+ Host info", "+ 主机信息";
    /// Command block picker heading
    pick_block_heading: "Choose a recent command block to attach", "选择要附带的最近命令块";
    /// No command blocks available (R6)
    no_command_blocks: "No command blocks recorded yet (enable shell integration in your shell).",
        "当前终端暂无可附带的命令块（需启用 shell 集成）。";
    /// No selection available
    no_selection_toast: "Select text in the active terminal first", "请先在当前终端中选中文本";
    /// No active host metadata
    no_host_toast: "No saved host linked", "未关联已保存的主机";
    /// Prompt placeholder
    prompt_placeholder: "Ask about an error, command, or runbook…", "询问报错原因、命令用法或排障建议……";
    /// Send button
    send: "Send", "发送";
    /// Cancel streaming button (R5)
    stop: "Cancel", "取消生成";
    /// Streaming status label
    streaming: "Streaming…", "正在生成……";
    /// Cancelled badge
    cancelled_badge: "Cancelled", "已取消";
    /// Clear conversation button
    clear_chat: "Clear chat", "清空当前对话";
    /// Clear all local history button
    clear_all_history: "Clear all history", "清空全部本机历史";
    /// Empty chat message
    empty_chat: "Only attached terminal text is shared.",
        "只会发送你主动附加的终端内容。";
    /// User role label
    role_user: "You", "你";
    /// Assistant role label
    role_assistant: "Assistant", "AI 助手";
    /// Vault locked guidance banner (R5)
    vault_locked_title: "Vault is locked", "密码库已锁定";
    /// Vault locked guidance detail
    vault_locked_body: "Unlock the Vault to read this provider's encrypted API key.",
        "请先解锁密码库，以读取该提供商加密保存的 API Key。";
    /// Unlock Vault button
    unlock_vault: "Unlock Vault", "解锁密码库";
    /// Save reply as new note (R3)
    save_as_note: "Save as note", "保存为新笔记";
    /// Append reply to existing note (R3)
    append_to_note: "Append to note", "追加到已有笔记";
    /// Pick note to append to
    pick_note_to_append: "Choose a note to append to", "选择要追加的目标笔记";
    /// No notes to append to
    no_notes_to_append: "No existing notes — use Save as note first.", "暂无已有笔记，请先保存为新笔记。";
    /// Reply menu: why Append cannot be taken, written in its row
    reply_menu_no_notes: "No notes yet", "还没有笔记";
    /// Reply menu: why a code block's Insert and Run cannot be taken, written in their rows
    reply_menu_no_terminal: "No live terminal", "没有已连接的终端";
    /// Tooltip of the More button under a reply: saving it as or appending it to a note (ADR-2)
    reply_more: "More: save to a note", "更多：保存到笔记";
    /// Save menu: a new note, opened in the editor for review before it is saved
    save_note_edit: "Save as new note…", "保存为新笔记…";
    /// Save menu: a new note, saved at once
    save_note_now: "Save directly", "直接保存";
    /// Save menu group of the two ways to make a new note
    save_group_new: "New note", "新建笔记";
    /// Save menu group of the notes a reply can be appended to
    append_group: "Append to existing note", "追加到已有笔记";
    /// Toast after a reply was saved as a new note
    toast_saved_note: "Saved as note \"{title}\"", "已保存为笔记“{title}”";
    /// Tooltip and menu entry of a reply's copy button
    copy_reply: "Copy reply", "复制回答";
    /// Tooltip of the composer's attach button
    attach_hint: "Attach context", "附加上下文";
    /// Tooltip of the conversation menu beside the thread switcher
    conversation_actions: "Conversation actions", "对话操作";
    /// Conversation menu group: what is done to this conversation
    conversation_group: "This conversation", "当前对话";
    /// Conversation menu group: how the assistant works
    assistant_group: "Assistant", "助手设置";
    /// Keyboard menu group of one code block of a reply
    code_block_group: "Code block {n} · {language}", "代码块 {n} · {language}";
    /// Keyboard menu group of a reply's own actions
    reply_group: "Reply", "回答";
    /// Transient label of the save button after a reply was saved
    saved_short: "Saved", "已保存";
    /// The composer's way to a model when none is configured
    configure_model: "Set up a model", "配置模型";
    /// Suggested command insert (R6)
    insert_command: "Insert", "插入（不执行）";
    /// Suggested command confirm-run (R6)
    run_command: "Confirm & Run", "确认后执行";
    /// Terminal context menu entry (R1, R6)
    terminal_ask_ai: "Send selection to AI", "发送选中内容到 AI";
    /// Command palette entries
    palette_open: "Open AI assistant", "打开内置 AI 助手";
    /// Palette: ask AI with selection
    palette_ask_selection: "Send terminal selection to AI", "将终端选中文本发送给 AI";
    /// Providers file load error
    providers_read_error: "AI providers file could not be loaded (original file preserved).",
        "无法加载 AI 提供商配置文件（磁盘原文件已保留未被覆写）。";
    /// History file load error
    history_read_error: "Couldn’t read chat history. The original file is untouched. New chats stay in memory until Retry succeeds.",
        "暂时无法读取对话记录，原文件已保留。请在退出前重试，以保存本次的新对话。";
    /// Toast: provider saved
    toast_provider_saved: "AI provider saved", "AI 提供商已保存";
    /// Toast: provider deleted
    toast_provider_deleted: "AI provider removed", "AI 提供商已删除";
    /// Toast: history cleared
    toast_history_cleared: "Local AI history cleared", "本机 AI 对话历史已清空";
    /// Validation errors
    problem_empty_name: "Enter a name for this provider.", "请填写提供商名称。";
    /// Validation: name too long
    problem_name_long: "The provider name cannot exceed {max} characters.", "名称不能超过 {max} 个字符。";
    /// Validation: control char in name
    problem_name_control: "The provider name cannot contain control characters.", "名称不能包含控制字符。";
    /// Validation: empty base URL
    problem_empty_url: "Enter the provider's base URL.", "请填写接口地址 (Base URL)。";
    /// Validation: base URL too long
    problem_url_long: "The base URL cannot exceed {max} characters.", "接口地址不能超过 {max} 个字符。";
    /// Validation: invalid base URL
    problem_invalid_url: "Enter a valid http:// or https:// base URL without embedded credentials or query.",
        "请输入有效的 http:// 或 https:// 地址（不含内嵌凭据、查询串或锚点）。";
    /// Validation: unconfirmed insecure http
    problem_insecure_http: "Confirm the plaintext HTTP risk checkbox to use http://{host}.",
        "使用非回环明文地址 http://{host} 前请先勾选风险确认。";
    /// Validation: empty model
    problem_empty_model: "Enter a model identifier.", "请填写模型标识。";
    /// Validation: model too long
    problem_model_long: "The model identifier cannot exceed {max} characters.", "模型标识不能超过 {max} 个字符。";
    /// Validation: control char in model
    problem_model_control: "The model identifier cannot contain control characters.", "模型标识不能包含控制字符。";
    /// Validation: unknown provider
    problem_unknown: "This AI provider is no longer configured.", "该 AI 提供商已不存在。";
    /// Save failed
    save_failed: "Could not save AI provider: {reason}", "保存 AI 提供商失败：{reason}";
    /// Tooltip of the AI panel's more-actions button
    more_actions: "More actions", "更多操作";
    /// More menu entry: open provider settings
    provider_settings: "Provider settings", "模型提供商设置";
    /// Inline question before clearing the conversation
    clear_prompt: "Clear this conversation? Its local history is deleted.",
        "清空当前对话？本机保存的记录将被删除。";
    /// Confirm button of the clear question
    clear_confirm: "Clear", "清空";
    /// Trigger of the attach menu
    attach_menu: "+ Attach", "+ 附加";
    /// Attach menu entry: the active terminal's selection
    attach_menu_selection: "Selected text", "选中文本";
    /// Attach menu entry: the active session's host
    attach_menu_host: "Host info", "主机信息";
    /// Detail of the attach menu's selection entry
    attach_menu_selection_detail: "From the active terminal", "来自当前终端";
    /// Detail of the attach menu's host entry
    attach_menu_host_detail: "Connection details without secrets", "连接信息，不含凭据";
    /// Attach menu entry: recent terminal output (last lines)
    attach_menu_recent_output: "Recent terminal output", "最近终端输出";
    /// Detail of the attach menu's recent output entry
    attach_menu_recent_output_detail: "Last 100 lines", "当前终端最近 100 行";
    /// Command block drawer button: send command block to AI
    terminal_ask_block: "Send command block to AI", "发送命令块到 AI";
    /// Empty-state quick card for diagnosing the latest failed command block
    diagnose_failed_title: "Diagnose last failed command (exit {code})", "诊断最近失败的命令（退出码 {code}）";
    /// Prompt sent when clicking the failed-command diagnose card
    diagnose_failed_prompt: "This command failed. Explain the root cause and give the safest fix.", "这条命令执行失败了。请分析根因并给出最安全的修复命令。";
    /// Thinking indicator while a reasoning model thinks before answering
    thinking_progress: "Thinking…", "正在思考…";
    /// Toggle label for a reasoning model's thought process
    thinking_label: "Thought process", "思考过程";
    /// Slash command: attach recent terminal output
    slash_attach_desc: "Attach recent terminal output (last 100 lines)", "附带当前终端最近 100 行输出";
    /// Slash command: start a new chat thread
    slash_new_desc: "Start a new conversation thread", "开启新的对话线程";
    /// Slash command: clear current conversation
    slash_clear_desc: "Clear the current conversation", "清空当前对话";
    /// Status of a command block still running
    block_running: "Running", "运行中";
    /// Status of a command block that ended with an exit code
    block_exit: "Exit {code}", "退出码 {code}";
    /// Status of a command block that ended without an exit code
    block_ended: "Ended", "已结束";
    /// Tooltip of a message's copy button
    copy_message: "Copy message", "复制消息";
    /// What the send shortcut beside the composer does
    send_hint: "send", "发送";
    /// What Enter in the composer does
    newline_hint: "new line", "换行";
    /// Why Send is unavailable: no provider
    send_needs_provider: "Configure an AI provider first", "请先配置 AI 模型提供商";
    /// Why Send is unavailable: nothing to send
    send_needs_text: "Type a question or attach context", "请输入问题或附加上下文";
    /// Shown in another conversation while a reply streams, and why Send waits there
    streaming_elsewhere: "A reply is streaming in another conversation. Send when it finishes, or go back there to stop it.",
        "另一个会话正在生成回复。回复结束后即可发送，或回到该会话停止。";
    /// Shown after a reply was stopped
    stopped_notice: "The reply was stopped.", "已停止生成。";
    /// Retry the last turn
    retry: "Retry", "重试";
    /// What arrived while the reader was scrolled up
    new_content: "New content", "有新内容";
    /// Way back to the newest text after scrolling up
    scroll_to_bottom: "Back to bottom", "回到底部";
    /// Heading of the empty conversation
    empty_title: "Ask about your terminal", "从一个终端问题开始";
    /// First example prompt of the empty conversation
    example_one: "Why does SSH reject my public key?",
        "怎样排查 SSH 公钥认证失败？";
    /// Second example prompt of the empty conversation
    example_two: "Write a command that lists the 10 largest files under /var",
        "写一条命令列出 /var 下最大的 10 个文件";
    /// Third example prompt of the empty conversation
    example_three: "Explain the output of systemctl status nginx",
        "解释 systemctl status nginx 的输出含义";
    /// Start a new conversation thread in the current scope (R4)
    new_chat: "New chat", "新建对话";
    /// Tooltip for the conversation thread picker
    thread_picker_hint: "Switch conversation thread", "切换对话线程";
    /// Rename the active conversation thread
    rename_thread: "Rename thread", "重命名对话";
    /// Placeholder for the thread title input
    rename_thread_placeholder: "Thread title (blank for auto)", "对话标题（留空则自动生成）";
    /// Delete the active conversation thread
    delete_thread: "Delete thread", "删除对话";
    /// Inline confirmation question before deleting a thread
    delete_thread_prompt: "Delete this conversation thread? Its local messages will be removed.",
        "确认删除当前对话线程？该线程的本机消息将被移除。";
    /// Confirm button for deleting a thread
    delete_thread_confirm: "Delete thread", "确认删除对话";
    /// Detail showing message count on a thread picker row
    thread_message_count: "{count} messages", "{count} 条消息";
    /// Save button for inline edits (such as renaming a thread)
    save: "Save", "保存";
    /// Toast shown after deleting a conversation thread
    toast_thread_deleted: "Conversation thread deleted", "已删除对话线程";
    /// Regenerate a completed assistant reply
    regenerate: "Regenerate", "重新生成";
    /// Edit a user message and resend from that turn
    edit_and_resend: "Edit & resend", "编辑并重发";
    /// Inline notice shown while editing an earlier user message
    editing_turn_notice: "Editing message — resending replaces this turn and later replies.",
        "正在编辑消息——重新发送将替换该轮及之后的回复。";
    /// Inline confirmation question before clearing all local AI history in Settings
    clear_all_history_prompt: "Clear all local AI conversation history across every thread? This cannot be undone.",
        "确认清空本机全部 AI 对话历史？所有线程记录将被永久移除且无法撤销。";
    /// Confirm button for clearing all local AI history
    clear_all_history_confirm: "Clear all", "确认清空";
    /// Jump to the session/thread that is currently streaming
    jump_to_active_chat: "Jump to active chat", "跳转至生成中会话";
    /// Stop the stream running in another session/thread
    stop_stream: "Stop stream", "停止生成";
    /// Slash command description: /explain
    slash_explain_desc: "Explain an error or terminal output", "解释报错原因或终端输出";
    /// Slash command prompt template: /explain
    slash_explain_prompt: "Explain the error or output below, including the root cause and key details:\n",
        "解释下面的报错或终端输出，说明根因及关键信息含义：\n";
    /// Slash command description: /command
    slash_command_desc: "Generate a safe shell command", "生成安全的 Shell 命令";
    /// Slash command prompt template: /command
    slash_command_prompt: "Write a safe shell command for the following task and briefly explain each flag:\n",
        "编写一条安全的 Shell 命令来完成以下任务，并简要说明各参数作用：\n";
    /// Slash command description: /troubleshoot
    slash_troubleshoot_desc: "Step-by-step troubleshooting checklist", "给出分步排障思路与诊断命令";
    /// Slash command prompt template: /troubleshoot
    slash_troubleshoot_prompt: "Provide step-by-step troubleshooting checks and diagnostic commands for:\n",
        "针对以下问题给出分步排障检查项和诊断命令：\n";
    /// Slash command description: /runbook
    slash_runbook_desc: "Turn steps into a Markdown Runbook", "整理为结构化 Markdown 运维 Runbook";
    /// Slash command prompt template: /runbook
    slash_runbook_prompt: "Organize the following into a concise Markdown Runbook with prerequisites, steps, and checks:\n",
        "将以下内容整理为简洁的 Markdown 运维 Runbook（包含前置条件、执行步骤和验证清单）：\n";
    /// Slash command description: /summarize
    slash_summarize_desc: "Summarize logs or conversation", "总结日志或当前排障进展";
    /// Slash command prompt template: /summarize
    slash_summarize_prompt: "Summarize the key findings, errors, and next actions from:\n",
        "总结以下内容中的关键发现、异常点和后续行动项：\n";
    /// Toggle send-key mode in AI more menu (R4)
    send_on_enter_toggle: "Enter to send (Shift+Enter for new line)", "按 Enter 发送（Shift+Enter 换行）";
    /// Composer hint for slash commands
    slash_hint: "/ commands", "/ 快捷指令";
    /// Attach menu group header: terminal context
    attach_group_terminal: "Terminal", "终端";
    /// Attach menu group header: recent command blocks
    attach_group_commands: "Recent commands", "最近命令";
    /// Attach menu group header: Runbook notes
    attach_group_notes: "Runbook notes", "运维笔记";
    /// Disabled tooltip when terminal context is unavailable (e.g. standalone modal)
    attach_requires_terminal: "Open a terminal to attach its output.",
        "打开终端后可附加输出和主机信息。";
    /// Placeholder when no Runbook notes exist in the attach menu
    no_notes_to_attach: "No Runbook notes available yet.", "暂无可附带的运维笔记。";
    /// Size metadata shown on the inline chip preview card
    chip_preview_size: "{chars} chars · {lines} lines", "{chars} 字符 · {lines} 行";
    /// Tooltip on an attached context chip
    chip_preview_hint: "Click to preview attached content", "点击预览已附带内容";
    /// Toast when the user tries to attach a duplicate context chip
    chip_already_attached: "Context is already attached", "该上下文已附带，无需重复添加";
    /// Provider editor preset row label (R5)
    field_preset: "Preset", "厂商预设";
    /// Provider preset: OpenAI
    preset_openai: "OpenAI", "OpenAI 官方";
    /// Provider preset: Anthropic
    preset_anthropic: "Anthropic", "Anthropic 官方";
    /// Provider preset: DeepSeek
    preset_deepseek: "DeepSeek", "DeepSeek 深度求索";
    /// Provider preset: Ollama
    preset_ollama: "Ollama (local)", "Ollama（本地）";
    /// Provider preset: OpenRouter
    preset_openrouter: "OpenRouter", "OpenRouter 聚合";
    /// Provider preset: Gemini (OpenAI-compatible)
    preset_gemini: "Gemini", "Google Gemini";
    /// Provider preset: Custom
    preset_custom: "Custom", "自定义";
    /// Fetch models button in provider editor
    fetch_models: "Fetch models", "获取模型列表";
    /// Fetching models in progress label
    fetching_models: "Fetching…", "获取中…";
    /// Fetched models count summary
    models_fetched_count: "{count} models available — pick one below", "发现 {count} 个可用模型，点击选用";
    /// Empty models response notice
    models_empty: "Provider returned no models.", "提供商未返回可用模型列表。";
    /// Test connection button in provider editor (R5)
    test_connection: "Test connection", "测试连接";
    /// Testing connection status label
    testing_connection: "Testing…", "测试中…";
    /// Cancel in-flight connection test button
    cancel_test: "Cancel test", "取消测试";
    /// Connection test succeeded banner
    test_connection_ok: "Connection verified ({ms} ms)", "连接测试成功（{ms} 毫秒）";
    /// Additional models section label in provider editor (R2)
    field_models_extra: "Additional models", "附加可选模型";
    /// Additional models section hint
    field_models_extra_hint: "Select multiple models from the dropdown or add custom model IDs for quick switching in Chat.",
        "从下拉列表多选模型或手动添加自定义模型 ID，供 Chat 输入区快速切换。";
    /// Add custom model button
    add_model_btn: "+ Add model", "+ 添加模型";
    /// Custom model input placeholder
    add_model_placeholder: "Model IDs, separated by commas", "输入模型 ID，多个用逗号分隔";
    /// Set model as provider default
    set_as_default_model: "Set default", "设为默认";
    /// Model dropdown filter placeholder
    model_dropdown_search: "Filter models…", "搜索筛选模型…";
    /// Model dropdown summary
    models_dropdown_title: "Available models ({shown}/{total})", "可用模型（{shown}/{total}）";
    /// Model dropdown no matches
    models_dropdown_empty_match: "No models match \"{query}\"", "未找到匹配“{query}”的模型";
    /// Max output limit field label
    field_max_output: "Max output limit", "最大输出上限";
    /// Max output limit placeholder
    field_max_output_placeholder: "Default (provider default)", "默认（按服务商默认）";
    /// Reasoning effort label
    field_reasoning_effort: "Reasoning effort", "推理强度";
    /// Reasoning effort: default
    reasoning_default: "Default", "默认";
    /// Reasoning effort: low
    reasoning_low: "Low", "低";
    /// Reasoning effort: medium
    reasoning_medium: "Medium", "中";
    /// Reasoning effort: high
    reasoning_high: "High", "高";
    /// Validation: invalid temperature
    problem_invalid_temperature: "Temperature must be a number between 0.0 and 2.0.", "温度必须是 0.0 到 2.0 之间的数字。";
    /// Validation: invalid output limit
    problem_invalid_output_limit: "Max output limit must be a positive integer (up to {max}).", "最大输出上限必须是正整数（不超过 {max}）。";
    /// Validation: too many models
    problem_too_many_models: "A provider can configure at most {max} models.", "单个提供商最多配置 {max} 个模型。";
    /// Validation: system prompt too long
    problem_system_prompt_long: "System rule cannot exceed {max} characters.", "系统规则不能超过 {max} 个字符。";
    /// Validation: empty host rule
    problem_empty_host_rule: "Enter operational guidance for this host rule.", "请填写该主机的运维规则内容。";
    /// Validation: too many host rules
    problem_too_many_host_rules: "At most {max} per-host rules can be configured.", "最多配置 {max} 条按主机规则。";
    /// Validation: empty slash command
    problem_empty_slash_cmd: "Enter a slash command name.", "请填写斜杠指令名。";
    /// Validation: slash command too long
    problem_slash_cmd_long: "Slash command name cannot exceed {max} characters.", "斜杠指令名不能超过 {max} 个字符。";
    /// Validation: invalid slash command chars
    problem_invalid_slash_cmd: "Slash command may only use letters, digits, '-' and '_'.", "斜杠指令名只能包含字母、数字、'-' 和 '_'。";
    /// Validation: duplicate slash command
    problem_dup_slash_cmd: "A slash command named \"/{command}\" already exists.", "斜杠指令“/{command}”已存在。";
    /// Validation: empty slash title
    problem_empty_slash_title: "Enter a short title for this slash command.", "请填写该斜杠指令的简短标题。";
    /// Validation: slash title too long
    problem_slash_title_long: "Slash command title cannot exceed {max} characters.", "斜杠指令标题不能超过 {max} 个字符。";
    /// Validation: control char in slash title
    problem_slash_title_control: "Slash command title cannot contain control characters.", "斜杠指令标题不能包含控制字符。";
    /// Validation: empty slash prompt
    problem_empty_slash_prompt: "Enter the prompt template for this slash command.", "请填写该斜杠指令的提示词内容。";
    /// Validation: slash prompt too long
    problem_slash_prompt_long: "Slash command prompt cannot exceed {max} characters.", "斜杠指令提示词不能超过 {max} 个字符。";
    /// Validation: too many slash templates
    problem_too_many_slash: "At most {max} custom slash commands can be configured.", "最多配置 {max} 条自定义斜杠指令。";
    /// Settings section: system rules (R2)
    rules_section_title: "System rules", "系统规则与提示词";
    /// Settings section hint: system rules
    rules_section_hint: "Append custom operational rules to every AI conversation or specific saved hosts. Synced as non-secret config.",
        "为全部 AI 对话或指定已保存主机附加自定义运维规则（非机密配置，随同步保留）。";
    /// Global rule label
    global_rule_label: "Global system rule", "全局系统规则";
    /// Global rule placeholder
    global_rule_placeholder: "e.g. Always prefer dry-run flags and explain risky commands first.",
        "例如：优先使用 dry-run 参数，执行风险命令前先说明影响。";
    /// Host rules label
    host_rules_label: "Per-host rules", "按主机规则";
    /// Add host rule button
    host_rule_add: "Add host rule", "添加主机规则";
    /// Host rule placeholder
    host_rule_placeholder: "Host-specific operational guidance (e.g. production database constraints)",
        "该主机专属运维说明（如生产库变更限制、服务重启规范）";
    /// Host rules empty state
    host_rule_empty: "No host-specific rules configured.", "尚未配置按主机规则。";
    /// Host rules no saved hosts hint
    host_rule_no_hosts: "Save a host first to attach host-specific rules.", "请先保存主机后再配置按主机规则。";
    /// Choose host for host rule
    host_rule_pick_host: "Select host", "选择目标主机";
    /// Toast: system rules saved
    toast_rules_saved: "AI system rules saved", "AI 系统规则已保存";
    /// Settings section: custom slash templates (R2)
    slash_section_title: "Custom slash commands", "自定义斜杠指令";
    /// Settings section hint: custom slash templates
    slash_section_hint: "Create reusable /command prompt templates that appear in the Chat slash menu.",
        "创建可复用的 /指令 提示词模板，将在 Chat 斜杠菜单中自动展示。";
    /// Add slash template button
    slash_add: "Add command", "新增指令";
    /// Empty slash templates state
    slash_empty: "No custom slash commands yet.", "暂无自定义斜杠指令。";
    /// Slash command name field label
    slash_cmd_label: "Command", "指令名";
    /// Slash command name placeholder
    slash_cmd_placeholder: "e.g. nginx-check", "例如：nginx-check";
    /// Slash template title label
    slash_title_label: "Title", "标题说明";
    /// Slash template title placeholder
    slash_title_placeholder: "Short description shown in menu", "在斜杠菜单中显示的简短说明";
    /// Slash template prompt label
    slash_prompt_label: "Prompt template", "提示词内容";
    /// Slash template prompt placeholder
    slash_prompt_placeholder: "Prompt text inserted when selected", "选中该指令时填入输入框的提示词";
    /// Toast: slash command saved
    toast_slash_saved: "Slash command saved", "自定义斜杠指令已保存";
    /// Toast: slash command deleted
    toast_slash_deleted: "Slash command removed", "已删除自定义斜杠指令";
    /// Fallback notice when conversation's provider was removed (R2)
    model_fallback_provider: "This conversation's previous provider is no longer configured. Using {provider} · {model}.",
        "该对话原先使用的提供商已不存在，已回退为 {provider} · {model}。";
    /// Fallback notice when conversation's model was removed from its provider (R2)
    model_fallback_model: "Model \"{missing}\" is no longer listed on {provider}. Using {model}.",
        "模型“{missing}”已从 {provider} 移除，已回退为 {model}。";
    /// Reported token usage badge (R2)
    usage_badge: "{total} tokens · {input} input · {output} output", "{total} tokens · 输入 {input} · 输出 {output}";
    /// Estimated token usage badge when provider omits usage (R2)
    usage_estimated: "~{total} tok (est.)", "约 {total} tok（估算）";
    /// Truncation banner: output limit reached (R2)
    truncated_length: "Response stopped early because the output limit was reached.", "回复因达到输出长度上限而被截断。";
    /// Truncation banner: content filter (R2)
    truncated_filter: "Response was stopped early by the provider's content filter.", "回复因服务商内容策略限制而提前中止。";
    /// Continue generating button (R2)
    continue_generating: "Continue generating", "继续生成";
    /// Prompt sent when clicking Continue generating
    continue_prompt: "Please continue directly from where your previous response stopped.", "请从刚才中断的地方继续输出。";
    /// Rate limit retry-after guidance (R2)
    rate_limit_retry_after: "Rate limited by provider — retry suggested in {secs}s.", "触发服务商限流，建议等待 {secs} 秒后重试。";
    /// Toast when active terminal buffer is empty on attach recent output (R3)
    no_terminal_output_toast: "No terminal output available yet.", "当前终端暂无可附带的输出。";
    /// Composer mode: Pure Chat (R3)
    mode_pure_chat: "Pure Chat", "纯聊天";
    /// Composer mode: Troubleshooting Assistant (R3)
    mode_assistant: "Assistant", "排障助手";
    /// Tooltip for Pure Chat mode
    mode_pure_chat_hint: "Zero tool calls, zero automatic terminal reads — only your prompt and attached chips.",
        "零工具调用、零自动读屏，仅发送用户输入与显式附带的上下文芯片。";
    /// Tooltip for Assistant mode
    mode_assistant_hint: "Automatically runs redacted read-only tools and requests approval for write/exec actions.",
        "自动调用脱敏只读工具，写/执行操作需人工审批（高危强制逐次确认）。";
    /// Live tool execution indicator (R3)
    tool_running: "Running tool: {tool}…", "正在调用工具：{tool}…";
    /// Collapsible tool call card heading
    tool_card_title: "Tool: {tool}", "工具：{tool}";
    /// Tool execution status: ok
    tool_status_ok: "Done", "已完成";
    /// Tool execution status: denied
    tool_status_denied: "Denied", "已拒绝";
    /// Tool execution status: error
    tool_status_error: "Failed", "失败";
    /// Tool execution status: cancelled
    tool_status_cancelled: "Cancelled", "已取消";
    /// Badge when sensitive text was scrubbed from tool output
    tool_redacted_badge: "Redacted", "已脱敏";
    /// Tool card input arguments section
    tool_input_label: "Arguments", "入参摘要";
    /// Tool card output result section
    tool_result_label: "Result", "返回摘要";
    /// Notice when assistant reaches per-turn tool step limit
    tool_step_limit: "Stopped after reaching the {max}-step tool call limit.", "已达到单轮最多 {max} 步工具调用上限。";
    /// Hint when model rejects tools payload (R3)
    tools_unsupported_hint: "This model or endpoint rejected tool calling. Switch to Pure Chat to retry without tools.",
        "当前模型或端点不支持工具调用，可切回纯聊天模式重试。";
    /// Action button to switch to Pure Chat and retry
    switch_pure_and_retry: "Switch to Pure Chat & Retry", "切回纯聊天并重试";
    /// Inline approval card title (R3)
    approval_title: "Assistant requests approval", "排障助手请求审批";
    /// High-risk approval warning badge
    approval_high_risk: "High risk — explicit approval required", "高危操作——强制逐次人工确认";
    /// Alternate-screen TUI warning in approval card
    approval_tui_warning: "Target pane is in alternate-screen TUI mode (e.g. vim/less/htop).",
        "目标窗格正处于全屏 TUI 模式（如 vim/less/htop），注入文本可能破坏当前界面。";
    /// Editable payload label in approval card
    approval_edit_label: "Edit payload before approving", "批准前可修改执行内容";
    /// Deny reason input placeholder in approval card
    approval_deny_reason_placeholder: "Optional reason for model (e.g. use dry-run instead)",
        "可选拒绝理由（将反馈给模型调整方案）";
    /// Approve tool call button
    approval_approve: "Approve", "批准执行";
    /// Approve and allow non-high-risk tool category in this chat session
    approval_allow_session: "Approve & allow in this chat", "批准并在本会话放行此类操作";
    /// Deny tool call button
    approval_deny: "Deny", "拒绝";
    /// Target summary line in approval card
    approval_target: "Target: {target}", "目标：{target}";
    /// Banner showing active per-session non-high-risk tool grants
    approval_session_allowed_note: "Session allow active (non-high-risk only): {tools}",
        "本会话已放行非高危操作：{tools}";
    /// Reset per-session tool grants button
    approval_revoke_session: "Reset", "重置";
    /// Full-screen sidebar toggle tooltip (R4)
    sidebar_toggle: "Toggle conversation sidebar", "展开/收起对话侧栏";
    /// Global thread search placeholder (R4)
    sidebar_search_placeholder: "Search all conversations…", "全局搜索对话标题与内容…";
    /// Scope filter: all
    scope_all: "All", "全部";
    /// Scope filter: global
    scope_global: "Global", "全局";
    /// Scope filter: hosts
    scope_hosts: "Hosts", "主机";
    /// Scope filter: sessions
    scope_sessions: "Sessions", "临时会话";
    /// Scope badge for global threads
    scope_badge_global: "Global", "全局";
    /// Scope badge for local session threads
    scope_badge_session: "Local session", "本地会话";
    /// Sidebar empty state when search has no hits
    sidebar_empty_search: "No matching conversations", "未找到匹配的对话";
    /// Sidebar empty state when no conversations exist
    sidebar_empty: "No saved conversations yet", "暂无已保存对话";
    /// In-chat find placeholder (R4)
    in_chat_find_placeholder: "Find in conversation…", "在当前对话中查找…";
    /// In-chat find match count
    in_chat_find_matches: "{count} matches", "{count} 处匹配";
    /// In-chat find zero matches
    in_chat_find_none: "No matches", "无匹配";
    /// Open in-chat find tooltip / menu action
    in_chat_find_open: "Find in chat", "对话内查找";
    /// Export conversation to Markdown file (R4)
    export_markdown: "Export as Markdown…", "导出为 Markdown…";
    /// Export conversation as a Runbook note (R4)
    export_as_note: "Save thread as note", "整段对话存为笔记";
    /// Toast after exporting conversation to Markdown
    toast_exported_md: "Exported conversation to {file}", "已导出对话到 {file}";
    /// Toast when exporting conversation fails
    export_failed: "Could not export conversation: {reason}", "导出对话失败：{reason}";
    /// Toast after saving full conversation as a note
    toast_thread_saved_note: "Saved conversation as note \"{title}\"", "已将整段对话保存为笔记“{title}”";
    /// Save code block to snippet (keyboard menu label)
    code_save_snippet: "Save as snippet", "存为快捷命令";
    /// Save code block as note (keyboard menu label)
    code_save_note: "Save block as note", "单块存为笔记";
    /// Model badge tooltip / default tag in picker
    model_default_badge: "Default", "默认";
    /// Prominent sidebar primary/tonal action to start a new AI conversation
    new_conversation: "New conversation", "新建对话";
    /// Tooltip when collapsing the open AI conversation sidebar
    sidebar_collapse: "Collapse sidebar", "收起侧栏";
    /// Tooltip when expanding the collapsed AI conversation sidebar
    sidebar_expand: "Show conversations", "展开对话列表";
    /// Compact search placeholder inside the AI conversation sidebar
    sidebar_search_short: "Search conversations…", "搜索对话…";
    /// Compact segmented scope label for temporary/session AI threads
    scope_sessions_short: "Temp", "临时";
    /// Tooltip hint on the fullscreen conversation title indicating double-click rename
    rename_thread_hint: "Double-click to rename", "双击重命名对话";
}

/// The AI strings of one language.
#[must_use]
pub fn ai_for(locale: Locale) -> &'static AiStrings {
    match locale {
        Locale::English => &ENGLISH_AI,
        Locale::Chinese => &CHINESE_AI,
    }
}

// ---------------------------------------------------------------------------
// Terminal, tab and chat refinements, one table per surface
// ---------------------------------------------------------------------------

/// Declares one string table and its English and Chinese copies from one list, the
/// way [`AiStrings`] is declared: a phrase cannot exist in one language only.
///
/// The tables live in their own files ([`terminal_pane_ux`], [`tabs_panes_ux`],
/// [`ai_ux`]) so work on one surface never edits another surface's wording.
macro_rules! locale_table {
    (
        $(#[doc = $table_doc:literal])*
        $name:ident, $english:ident, $chinese:ident {
            $($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*
        }
    ) => {
        $(#[doc = $table_doc])*
        pub struct $name {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl $name {
            /// Every string of the table, in declaration order, for the completeness test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The table in English.
        pub static $english: $name = $name { $($field: $en,)* };
        /// The table in Chinese.
        pub static $chinese: $name = $name { $($field: $zh,)* };
    };
}

locale_table! {
    SessionLogStrings, ENGLISH_LOGS, CHINESE_LOGS {
        local: "On this computer", "仅保存在本机";
        current: "This host", "当前主机";
        all_hosts: "All hosts", "全部主机";
        search: "Search by host or address", "搜索主机名或地址";
        options: "Recording options", "记录选项";
        folder: "Choose folder…", "更改文件夹…";
        plain: "Readable text", "可读文本";
        raw: "Raw output", "原始输出";
        privacy: "Only output received after you start is saved. Echoed text may contain secrets. Raw output includes control sequences.", "只记录开始后收到的输出。回显内容可能包含敏感信息。原始输出保留控制序列。";
        empty: "No recordings. In a terminal, choose ⋯ → Session log → Start session log.", "暂无记录。在终端底栏选择「⋯ → 会话记录 → 开始记录」。";
        no_match: "No matching session logs", "没有匹配的会话记录";
        saved: "Saved", "已保存";
        unfinished: "Unfinished", "未完成";
        failed: "Write failed", "写入失败";
        partial: "Incomplete", "不完整";
        unavailable: "File missing or unreadable", "文件已移动或无法读取";
        already: "This terminal is already being logged.", "此终端正在记录。";
        read_error: "Could not access session logs", "无法访问会话记录";
        open: "Open file", "打开文件";
        reveal: "Show in folder", "显示所在文件夹";
        forget: "Remove from list only", "仅从列表移除";
        previous: "Previous", "上一页";
        next: "Next", "下一页";
        back: "Back to logs", "返回列表";
        no_output: "No readable output on this page", "此页没有可读输出";
        retry: "Check the folder in ⋯ → Session log → View logs → Recording options.", "请在「⋯ → 会话记录 → 查看记录 → 记录选项」检查保存文件夹。";
        after: "Find it under ⋯ → Session log → View logs.", "可在「⋯ → 会话记录 → 查看记录」中查看。";
        lines_count: "{lines} lines", "共 {lines} 行";
        find_button: "Find in log", "查找正文";
        find_cancel: "Cancel search", "取消查找";
        find_prev: "Previous match", "上一处";
        find_next: "Next match", "下一处";
        find_hint: "Search visible text in this log only", "仅查找当前记录的可见正文";
        find_searching: "Searching…", "正在查找…";
        find_no_match: "No matching text", "没有匹配的正文";
        find_unavailable: "File changed or unavailable. Reopen the log.", "文件已更改或不可用，请重新打开";
        find_interrupted: "Reading interrupted. Try again.", "读取中断，请重试";
        find_match_line: "{index} / {total} · Line {line}", "{index} / {total} · 第 {line} 行";
        viewer_empty: "No readable output in this log", "此记录没有可读输出";
        refresh: "Refresh", "刷新";
    }
}

pub fn session_logs_for(locale: Locale) -> &'static SessionLogStrings {
    match locale {
        Locale::English => &ENGLISH_LOGS,
        Locale::Chinese => &CHINESE_LOGS,
    }
}

pub mod ai_mention_diff_ux;
pub mod ai_ux;
pub mod file_search;
// The redesign's tables (UI/UX redesign): the shared primitives' wording, and one table
// per surface task so the tasks never edit each other's wording. A table no surface
// reads yet keeps an allowance until its task adopts it.
#[cfg_attr(not(test), allow(dead_code))]
pub mod chrome_redesign_ux;
#[cfg_attr(not(test), allow(dead_code))]
pub mod mcp_redesign_ux;
pub mod menus_redesign_ux;
pub mod monitor_ux;
#[cfg_attr(not(test), allow(dead_code))]
pub mod redesign_ux;
pub mod sftp_ux;
pub mod tabs_panes_ux;
pub mod terminal_linkage_ux;
pub mod terminal_ops_ux;
pub mod terminal_pane_ux;
pub mod tool_policy_ux;
#[allow(dead_code)]
pub mod workbench_ux;

// ---------------------------------------------------------------------------
// Local MCP Server & Window Approval Banner (R1, R7, R8, R10, R11)
// ---------------------------------------------------------------------------

/// Declares [`McpStrings`] and its two tables from one list.
macro_rules! mcp_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the local MCP Server settings and interactive approval banner.
        pub struct McpStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl McpStrings {
            /// Every string of the table, in declaration order, for the completeness test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The MCP strings in English.
        pub static ENGLISH_MCP: McpStrings = McpStrings { $($field: $en,)* };
        /// The MCP strings in Chinese.
        pub static CHINESE_MCP: McpStrings = McpStrings { $($field: $zh,)* };
    };
}

mcp_strings! {
    /// Settings item label
    settings_item: "Local MCP Server", "本地 MCP Server";
    /// Settings item hint
    settings_item_hint: "Expose desensitized read tools and human-approved terminal/note tools strictly on 127.0.0.1 for external AI clients (Claude Code, Cursor, Codex). Off by default; device-local only.",
        "仅在本地回环地址 127.0.0.1 提供脱敏只读查询与逐次人工审批的终端/笔记工具，供 Claude Code、Cursor、Codex 等外部 AI 客户端接入。默认关闭，配置与令牌仅留本机。";
    /// R1 toggle row label in Feature Modules and MCP settings
    module_label: "Local MCP Server", "本地 MCP Server";
    /// R1 toggle row hint
    module_hint: "Off by default. Disabling disconnects clients and cancels requests.",
        "默认关闭。关闭后停止本机监听、断开客户端并取消待审批请求。";
    /// Status row label
    status_label: "Listener status", "监听状态";
    /// Status badge: running
    status_running: "Listening on 127.0.0.1", "正在 127.0.0.1 监听";
    /// Status badge: stopped
    status_stopped: "Stopped", "已停止";
    /// Status badge: error
    status_error: "Start failed", "启动失败";
    /// Endpoint row label
    endpoint_label: "Streamable HTTP endpoint", "Streamable HTTP 地址";
    /// Endpoint row hint
    endpoint_hint: "Loopback only. Every HTTP request requires a valid Bearer Token and loopback Origin header.",
        "仅监听回环地址；所有 HTTP 请求均强制校验 Bearer Token 与 Origin 头。";
    /// Endpoint value when stopped
    endpoint_stopped: "Enable the server to allocate a 127.0.0.1 endpoint.", "开启服务后将分配 127.0.0.1 监听地址。";
    /// Copy endpoint button
    copy_url: "Copy URL", "复制地址";
    /// Port row label
    port_label: "Loopback port", "回环端口";
    /// Port row hint
    port_hint: "Use 0 to pick a free loopback port automatically, or enter a fixed port (1–65535). Device-local; never synced.",
        "填 0 自动分配空闲回环端口，或指定固定端口（1–65535）。仅存本机，不参与同步。";
    /// Port field placeholder
    port_placeholder: "0 (auto)", "0（自动分配）";
    /// Apply port button
    port_apply: "Apply port", "应用端口";
    /// Auto port quick button
    port_auto: "Auto (0)", "自动端口 (0)";
    /// Validation error: invalid port
    port_invalid: "Enter a port number between 0 and 65535.", "请输入 0 到 65535 之间的端口号。";
    /// Error: port in use
    error_port_in_use: "Loopback port {port} is already in use. Choose another port or click Auto (0).",
        "回环端口 {port} 已被占用，请更换其他端口或点击「自动端口 (0)」。";
    /// Error: bind failed
    error_bind_failed: "Could not start local MCP Server: {reason}", "无法启动本地 MCP Server：{reason}";
    /// Error: settings read problem
    error_read_problem: "Could not read mcp.json ({reason}). The server stays off and the file on disk was left untouched.",
        "读取 mcp.json 失败（{reason}）。服务保持关闭，磁盘原文件未被覆盖。";
    /// Error: settings save failed
    error_save_failed: "Could not save local MCP settings: {reason}", "保存本机 MCP 配置失败：{reason}";
    /// Warning: keyring persistence failed
    warning_keyring_ephemeral: "Could not save the Bearer Token to the system credential store ({reason}). Using an in-memory session token until restart.",
        "无法将认证令牌写入系统凭据存储（{reason}），当前仅在内存中生效，重启后需重新配置客户端。";
    /// Token row label
    token_label: "Bearer Token", "认证令牌 (Bearer Token)";
    /// Token row hint
    token_hint: "Stored only in this device's credential store and never written to sync or backup files. Rotating immediately invalidates the old token.",
        "仅保存在本机系统凭据存储中，永不写入同步或备份文件。轮换后旧令牌立即失效。";
    /// Token placeholder when not yet generated
    token_unissued: "Generated automatically when the server starts.", "首次开启服务时自动生成。";
    /// Reveal token button
    token_show: "Show", "显示";
    /// Hide token button
    token_hide: "Hide", "隐藏";
    /// Copy token button
    token_copy: "Copy token", "复制令牌";
    /// Rotate token button
    token_rotate: "Rotate token", "轮换令牌";
    /// Client config copy row label
    client_config_label: "Client configuration snippets", "外部客户端配置片段";
    /// Client config copy row hint
    client_config_hint: "Paste into Claude Code, Cursor, Codex, or any MCP client. Stdio uses `shellune mcp-stdio` with the token passed via SHELLUNE_MCP_TOKEN.",
        "一键复制并粘贴至 Claude Code、Cursor、Codex 等 MCP 客户端；stdio 桥接通过 `shellune mcp-stdio` 及 SHELLUNE_MCP_TOKEN 环境变量鉴权。";
    /// Copy Streamable HTTP snippet button
    copy_http_config: "Copy Streamable HTTP config", "复制 Streamable HTTP 配置";
    /// Copy stdio snippet button
    copy_stdio_config: "Copy stdio bridge config", "复制 stdio 桥接配置";
    /// Toast: token copied (no secret echoed)
    toast_token_copied: "MCP Bearer Token copied to clipboard", "已复制 MCP 认证令牌到剪贴板";
    /// Toast: token rotated
    toast_token_rotated: "MCP Bearer Token rotated; previous token is now invalid", "已轮换 MCP 认证令牌，旧令牌立即失效";
    /// Toast: HTTP config copied
    toast_http_config_copied: "MCP Streamable HTTP client config copied to clipboard", "已复制 MCP Streamable HTTP 客户端配置";
    /// Toast: stdio config copied
    toast_stdio_config_copied: "MCP stdio bridge client config copied to clipboard", "已复制 MCP stdio 桥接客户端配置";
    /// Toast: approval expired before click
    toast_approval_expired: "This MCP approval request already timed out or was cancelled.", "该 MCP 审批请求已超时或被取消。";
    /// Approval banner heading
    approval_title: "MCP Approval Required", "需要人工审批 MCP 操作";
    /// Approval banner queue badge
    approval_queue: "{current}/{total}", "第 {current}/{total} 个";
    /// Approval banner field label: caller
    approval_caller: "Client", "调用客户端";
    /// Approval banner field label: operation
    approval_operation: "Operation", "操作类型";
    /// Approval banner field label: target
    approval_target: "Target", "目标对象";
    /// Approval banner field label: tags (create_note)
    approval_tags: "Tags", "标签";
    /// Approval banner field label: content
    approval_content: "Full content to apply", "完整待应用内容";
    /// Approval banner non-blocking hint (live countdown chip sits in the header)
    approval_timeout_hint: "Non-blocking: you can keep using terminals while deciding.",
        "非阻塞提示：审批期间可正常操作终端。";
    /// Operation label: insert_terminal_text
    op_insert_terminal: "Insert draft text into terminal (no Enter)", "向终端插入草稿文本（不提交执行）";
    /// Operation label: execute_terminal_command
    op_execute_terminal: "Execute command in terminal", "在终端提交并执行命令";
    /// Operation label: create_note
    op_create_note: "Create Runbook note", "新建运维笔记";
    /// Operation label: append_note
    op_append_note: "Append to Runbook note", "追加内容到运维笔记";
    /// Approve button (non-exec)
    approval_approve: "Approve", "批准";
    /// Approve button (execute command)
    approval_approve_exec: "Approve & Execute", "批准并执行";
    /// Reject button
    approval_deny: "Reject", "拒绝";
    /// Approval banner: the key that moves the keyboard between the work and the banner
    approval_keyboard_hint: "F6 moves the keyboard to Reject here, and back.",
        "按 F6 将键盘移到此处的“拒绝”，再按返回。";
    /// Approval banner countdown before the request is rejected on its own
    approval_seconds_left: "{seconds}s left", "剩余 {seconds} 秒";
    /// Unfold long approval content
    approval_expand: "Show all", "展开全部";
    /// Fold long approval content again
    approval_collapse: "Collapse", "收起";
    /// Toast: approval sent
    toast_approved: "MCP request approved", "已批准 MCP 请求";
    /// Toast: rejection sent
    toast_rejected: "MCP request rejected", "已拒绝 MCP 请求";
    /// Inline question before rotating the token
    token_rotate_prompt: "Rotate the token? The old token stops working at once; connected clients need the new configuration.",
        "确认轮换令牌？旧令牌将立即失效，已连接的客户端需要更新配置。";
    /// Confirm rotation
    token_rotate_confirm: "Rotate", "轮换";
    /// Cancel an inline question
    cancel: "Cancel", "取消";
    /// Streamable HTTP config preview heading
    preview_http_title: "Streamable HTTP config", "Streamable HTTP 配置";
    /// stdio bridge config preview heading
    preview_stdio_title: "stdio bridge config", "stdio 桥接配置";
    /// Config preview hint
    preview_hint: "Token masked in the preview; Copy uses the real token.", "预览中令牌已打码，复制时使用真实令牌。";
    /// Tool list heading
    tools_label: "Exposed tools", "开放的工具";
    /// Tool list hint
    tools_hint: "Tools marked “Needs approval” wait for your decision in this window on every call.",
        "标注“需审批”的工具每次调用都要在本窗口人工批准。";
    /// Chip on approval-gated tools
    tool_needs_approval: "Needs approval", "需审批";
    /// Tool description: list_hosts
    tool_list_hosts: "List saved hosts, without credentials", "列出已保存主机（不含凭据）";
    /// Tool description: list_sessions
    tool_list_sessions: "List open sessions", "列出已打开的会话";
    /// Tool description: read_terminal_output
    tool_read_terminal_output: "Read recent terminal output", "读取终端最近输出";
    /// Tool description: read_command_blocks
    tool_read_command_blocks: "Read recent command blocks", "读取最近的命令块";
    /// Tool description: search_notes
    tool_search_notes: "Search Runbook notes", "搜索运维笔记";
    /// Tool description: get_note
    tool_get_note: "Read one Runbook note", "读取一条运维笔记";
    /// Tool description: insert_terminal_text
    tool_insert_terminal_text: "Insert draft text into a terminal", "向终端插入草稿文本";
    /// Tool description: execute_terminal_command
    tool_execute_terminal_command: "Run a command in a terminal", "在终端执行命令";
    /// Tool description: create_note
    tool_create_note: "Create a Runbook note", "新建运维笔记";
    /// Tool description: append_note
    tool_append_note: "Append to a Runbook note", "追加内容到运维笔记";
    /// Read-only capabilities. The effective access policy appears on each row.
    tools_direct_label: "Read-only tools", "只读工具";
    /// Capabilities that can change state or send input.
    tools_gated_label: "Actions", "操作工具";
    /// Disclosure title of the advanced port and token section
    advanced_label: "Advanced: port and token", "高级：端口与令牌";
    /// Disclosure hint of the advanced port and token section
    advanced_hint: "A fixed loopback port and the Bearer Token. Most clients need neither.",
        "固定回环端口与认证令牌，多数客户端无需修改。";
    /// Why the advanced section cannot be folded right now (an invalid port, a token
    /// that was not saved or a rotation question)
    advanced_held_open: "Kept open until the port, the token or the rotation below is settled.",
        "下方端口、令牌或轮换尚待处理，处理完成前保持展开。";
    /// Why the client configuration cannot be copied while the server is stopped
    copy_needs_running: "Turn on the server first: the configuration carries its running address.",
        "请先开启服务：客户端配置需要使用运行中的监听地址。";
    /// Toast: the clipboard did not take what was copied (never names the content)
    toast_copy_failed: "Could not copy to the clipboard. Nothing was copied; try again.",
        "未能写入剪贴板，内容未复制，请重试。";
    /// Toast: the token was rotated but could only be kept in memory
    toast_token_rotated_ephemeral: "MCP Bearer Token rotated for this run only. It could not be saved, so clients need the new token again after a restart.",
        "已轮换 MCP 认证令牌，但仅本次运行有效：令牌未能保存，重启后需要重新配置客户端。";
    /// Toast: a request ended on its own before anyone decided
    toast_approval_ended: "An MCP request ended before a decision (timed out or cancelled by the client) and was not applied.",
        "一个 MCP 请求在审批前已结束（超时或被客户端取消），未被执行。";
    /// Command palette: open MCP settings
    palette_open: "Open Local MCP Server settings", "打开本地 MCP Server 设置";
    /// Command palette: start local MCP server
    palette_start: "Start Local MCP Server", "启动本地 MCP Server";
    /// Command palette: stop local MCP server
    palette_stop: "Stop Local MCP Server", "停止本地 MCP Server";
    /// Command palette: copy MCP client configuration
    palette_copy_config: "Copy MCP client configuration", "复制 MCP 客户端配置";
    /// Command palette detail when running
    palette_detail_running: "Listening on {endpoint}", "运行中：{endpoint}";
    /// Command palette detail when stopped
    palette_detail_stopped: "Stopped · loopback 127.0.0.1 only", "已停止 · 仅限本机 127.0.0.1 回环";
    /// Approval banner dynamic keyboard hint with configured keybinding
    approval_keyboard_hint_key: "Press {key} to focus Reject here, and again to return.",
        "按 {key} 将键盘移到此处的“拒绝”，再按返回。";
    /// Ambient topbar pill label while running
    topbar_status_running: "MCP", "MCP 运行中";
    /// Ambient topbar pill label when errored
    topbar_status_error: "MCP error", "MCP 异常";
    /// Ambient topbar pill label when approvals are pending
    topbar_status_pending: "MCP ({count})", "MCP 待审批 ({count})";
    /// Topbar pill tooltip while running
    topbar_tooltip_running: "Local MCP Server is running · click for quick actions",
        "本地 MCP Server 运行中 · 点击查看快捷操作";
    /// Topbar pill tooltip on error
    topbar_tooltip_error: "Local MCP Server reported an error · click to inspect",
        "本地 MCP Server 出现异常 · 点击查看详情";
    /// Topbar pill tooltip when approvals are pending
    topbar_tooltip_pending: "{count} MCP approval(s) waiting · click for quick actions",
        "有 {count} 项 MCP 操作等待审批 · 点击查看";
    /// Topbar quick popover heading
    popover_title: "Local MCP Server", "本地 MCP Server";
    /// Topbar quick popover pending approvals count
    popover_pending_count: "{count} pending approval(s)", "{count} 项待审批操作";
    /// Topbar quick popover button to focus approval banner
    popover_review_approval: "Review approval", "查看审批";
    /// Topbar quick popover button to open MCP Settings
    popover_open_settings: "Open MCP Settings", "打开 MCP 设置";
    /// Topbar quick popover button to stop server
    popover_stop_server: "Stop server", "停止服务";
    /// Generic client preset tab label
    preset_generic: "Generic", "通用";
    /// Generic preset HTTP transport label
    preset_transport_http: "Streamable HTTP", "Streamable HTTP（直连）";
    /// Generic preset stdio transport label
    preset_transport_stdio: "stdio bridge", "stdio 桥接";
    /// Copy button for selected client preset
    preset_copy: "Copy config", "复制配置";
    /// Config file destination hint for selected preset
    preset_path_hint: "Paste into {path}", "粘贴至 {path}";
    /// Toast: selected preset config copied
    toast_preset_config_copied: "MCP client config copied to clipboard",
        "已复制 MCP 客户端配置到剪贴板";
    /// Self-test button in MCP Settings
    test_endpoint: "Test endpoint", "测试连接";
    /// Self-test in-progress label
    test_endpoint_testing: "Testing…", "测试中…";
    /// Self-test success badge
    test_endpoint_ok: "Healthy · {ms} ms", "连接正常 · {ms} 毫秒";
    /// Self-test failure badge
    test_endpoint_failed: "Self-test failed: {reason}", "自检失败：{reason}";
    /// Self-test 401 unauthorized reason
    test_endpoint_unauthorized: "Authentication rejected (401)", "令牌鉴权被拒 (401)";
    /// Self-test 403 forbidden reason
    test_endpoint_forbidden: "Origin or Host rejected (403)", "来源或 Host 校验被拒 (403)";
    /// Self-test timeout reason
    test_endpoint_timeout: "Timed out after {ms} ms", "请求超时（{ms} 毫秒）";
    /// Warning when configured loopback port is 0 (ephemeral)
    port_ephemeral_warning: "Automatic port (0) assigns a new port on every restart, requiring client re-configuration. Set a fixed port in Advanced for stable client configs.",
        "自动端口 (0) 每次重启都会更换端口，外部客户端需要重新配置。建议在「高级」中设置固定端口。";
    /// Action button inside ephemeral port 0 warning
    port_ephemeral_fix: "Set fixed port", "设置固定端口";
    /// Recent Activity audit section heading
    audit_label: "Recent activity", "最近调用记录";
    /// Recent Activity audit section hint
    audit_hint: "Device-local only (persisted in mcp_audit.json, up to 500 calls). Secrets and raw payloads are never recorded.",
        "仅留本机（持久化在 mcp_audit.json，最多保留 500 条），不记录凭据与原始内容，不参与同步或备份。";
    /// Recent Activity empty state
    audit_empty: "No MCP tool calls recorded yet.", "暂无 MCP 工具调用记录。";
    /// Recent Activity clear button
    audit_clear: "Clear", "清空";
    /// Audit outcome chip: read-only allowed
    audit_outcome_read: "Read", "只读放行";
    /// Audit outcome chip: approved
    audit_outcome_approved: "Approved", "已批准";
    /// Audit outcome chip: run without a prompt because the tool policy allowed it (R4)
    audit_outcome_policy_approved: "Auto-approved by policy", "策略自动批准";
    /// Audit outcome chip: denied
    audit_outcome_denied: "Denied", "已拒绝";
    /// Audit outcome chip: cancelled
    audit_outcome_cancelled: "Cancelled", "已取消";
    /// Audit outcome chip: timed out
    audit_outcome_timed_out: "Timed out", "已超时";
    /// Audit outcome chip: failed
    audit_outcome_failed: "Failed", "失败";
    /// Audit duration label
    audit_duration_ms: "{ms} ms", "{ms} 毫秒";
    /// Audit filter placeholder
    audit_filter_placeholder: "Filter by tool, client, or target…", "按工具、客户端或目标筛选…";
    /// Audit outcome filter: all
    audit_filter_all: "All", "全部";
    /// Audit filter toggle: high risk only
    audit_high_risk_only: "High risk", "仅看高危";
    /// Audit export JSON button
    audit_export_json: "Export JSON", "导出 JSON";
    /// Audit export CSV button
    audit_export_csv: "Export CSV", "导出 CSV";
    /// Audit filtered empty state
    audit_no_matches: "No audit records match the current filters.", "当前筛选条件下没有匹配的调用记录。";
    /// Toast after exporting audit log
    toast_audit_exported: "Exported {count} MCP audit record(s)", "已导出 {count} 条 MCP 审计记录";
    /// Toast when exporting audit log fails
    toast_audit_export_failed: "Could not export MCP audit log: {reason}", "导出 MCP 审计记录失败：{reason}";
    /// Non-blocking warning when mcp_audit.json could not be loaded (preserved read-only on disk)
    audit_read_problem: "Could not load mcp_audit.json ({reason}). Existing file is preserved read-only and new calls stay in memory only.",
        "无法读取 mcp_audit.json（{reason}）。磁盘原文件将保持只读不覆盖，新记录仅留在内存中。";
    /// Non-blocking warning when persisting to mcp_audit.json failed
    audit_write_warning: "Could not save MCP audit log ({reason}). The MCP server continues running normally.",
        "无法保存 MCP 审计日志（{reason}）。MCP 服务仍正常运行。";
    /// Approval banner reject-all button when queue has multiple items
    approval_reject_all: "Reject all ({count})", "全部拒绝 ({count})";
    /// Toast after rejecting all queued approvals
    toast_rejected_all: "Rejected {count} MCP requests", "已拒绝 {count} 个 MCP 请求";
    /// Tooltip for previous queued approval button
    approval_prev_tip: "Previous pending request", "上一个待审批请求";
    /// Tooltip for next queued approval button
    approval_next_tip: "Next pending request", "下一个待审批请求";
    /// Copy button for approval payload
    approval_copy: "Copy", "复制";
    /// Toast after copying approval payload
    toast_approval_content_copied: "Approval content copied to clipboard",
        "已复制审批内容到剪贴板";
    /// Edit payload toggle in approval banner
    approval_edit: "Edit", "编辑";
    /// Finish editing payload in approval banner
    approval_edit_done: "Preview", "预览";
    /// Reset edited payload back to original
    approval_edit_reset: "Reset", "还原";
    /// Chip shown when reviewer modified the approval payload
    approval_edited_badge: "Edited", "已修改";
    /// Placeholder for optional deny reason input in approval banner
    approval_deny_reason_placeholder: "Optional rejection reason…", "可选：填写拒绝原因…";
    /// Approve button when payload was edited
    approval_approve_edited: "Approve edited", "批准修改后内容";
    /// Desktop notification title for pending approval when Shellune is unfocused
    approval_desktop_notify_title: "MCP Approval Required", "需要审批 MCP 操作";
    /// Desktop notification body for pending approval (never contains secrets)
    approval_desktop_notify_body: "{caller} requested {operation} on {target}", "{caller} 请求对 {target} 执行「{operation}」";
    /// Tooltip for clickable terminal session target in approval banner
    approval_jump_session_tip: "Click to focus target terminal session",
        "点击跳转到目标终端会话";
    /// Tooltip for clickable note target in approval banner
    approval_preview_note_tip: "Click to preview target Runbook note",
        "点击展开目标运维笔记预览";
    /// Heading for inline read-only note preview inside approval banner
    approval_note_preview_heading: "Current note content (read-only)",
        "目标笔记当前内容（只读预览）";
    /// Fallback when AppendNote target note was deleted
    approval_note_preview_missing: "Target note is no longer available.", "目标笔记已不存在。";
    /// High-risk chip label in approval banner
    approval_high_risk: "High risk", "高危操作";
    /// High-risk reason: privilege escalation
    risk_privilege_escalation: "Privilege escalation (sudo/su/doas)", "提权执行（sudo/su/doas）";
    /// High-risk reason: destructive filesystem
    risk_destructive_filesystem: "Destructive file or disk operation", "破坏性文件或磁盘操作";
    /// High-risk reason: system power control
    risk_system_power_control: "System reboot or shutdown", "系统重启或关机";
    /// High-risk reason: service or process disruption
    risk_service_or_process_disruption: "Service stop or force-kill",
        "停止服务或强制终止进程";
    /// High-risk reason: remote pipe to shell
    risk_remote_pipe_to_shell: "Remote script piped to shell", "远程脚本直接管道执行";
    /// High-risk reason: destructive SQL
    risk_destructive_sql: "Destructive SQL statement", "破坏性 SQL 语句";
    /// High-risk reason: multiline script
    risk_multiline_script: "Multi-line shell script", "多行 Shell 脚本";
    /// High-risk reason: recursive permission change
    risk_recursive_permission_change: "Recursive permission or ownership change", "递归修改系统权限或属主";
    /// High-risk reason: firewall or schedule disruption
    risk_firewall_or_schedule_disruption: "Firewall rule flush or crontab removal", "清空防火墙规则或删除计划任务";
    /// High-risk reason: destructive VCS or infrastructure command
    risk_destructive_vcs_or_infra: "Destructive Git, container, or cluster action", "破坏性版本库、容器或集群操作";
    /// High-risk reason: unconditional SQL DELETE
    risk_unconditional_sql_delete: "SQL DELETE without WHERE clause", "无 WHERE 条件的 SQL DELETE";
    /// High-risk reason: raw device or /etc write
    risk_raw_device_or_etc_write: "Write to /dev or /etc system path", "写入 /dev 或 /etc 系统路径";
    /// High-risk reason: non-newline control characters
    risk_control_characters: "Contains terminal control or escape characters", "包含终端控制字符或转义序列";
    /// High-risk reason: alternate-screen TUI active
    risk_alternate_screen_tui: "Target terminal is running a full-screen TUI app", "目标终端正处于全屏 TUI 程序界面";
    /// Operation label: update_note
    op_update_note: "Update Runbook note", "更新运维笔记";
    /// Operation label: connect_host
    op_connect_host: "Open connection to saved host", "打开已保存主机连接";
    /// Operation label: sftp_write_file
    op_sftp_write_file: "Write remote file via SFTP", "通过 SFTP 写入远端文件";
    /// Operation label: sftp_upload_file
    op_sftp_upload_file: "Upload local file via SFTP", "通过 SFTP 上传本地文件";
    /// Operation label: sftp_download_file
    op_sftp_download_file: "Download remote file via SFTP", "通过 SFTP 下载远端文件";
    /// Operation label: sftp_delete_path
    op_sftp_delete_path: "Delete remote path via SFTP", "通过 SFTP 删除远端路径";
    /// Operation label: sftp_rename_path
    op_sftp_rename_path: "Rename or move remote path via SFTP", "通过 SFTP 重命名或移动远端路径";
    /// Tool description: list_snippets
    tool_list_snippets: "List saved command snippets", "列出已保存的快捷命令";
    /// Tool description: update_note
    tool_update_note: "Replace a Runbook note's title, tags, and body", "更新运维笔记的标题、标签与正文";
    /// Tool description: connect_host
    tool_connect_host: "Open a saved host using Shellune's local auth UI", "通过 Shellune 本地认证界面打开已保存主机";
    /// Tool description: sftp_list_dir
    tool_sftp_list_dir: "List remote directory entries over SSH SFTP", "通过 SSH SFTP 列出远端目录";
    /// Tool description: sftp_read_file
    tool_sftp_read_file: "Read a bounded UTF-8 text file over SSH SFTP", "通过 SSH SFTP 读取受限 UTF-8 文本文件";
    /// Tool description: sftp_write_file
    tool_sftp_write_file: "Write UTF-8 text to a remote file over SFTP", "通过 SFTP 向远端文件写入 UTF-8 文本";
    /// Tool description: sftp_upload_file
    tool_sftp_upload_file: "Upload a local file to a remote SSH host", "通过 SFTP 上传本地文件到远端主机";
    /// Tool description: sftp_download_file
    tool_sftp_download_file: "Download a remote file to the local machine", "通过 SFTP 下载远端文件到本地";
    /// Tool description: sftp_delete_path
    tool_sftp_delete_path: "Delete a remote file or directory over SFTP", "通过 SFTP 删除远端文件或目录";
    /// Tool description: sftp_rename_path
    tool_sftp_rename_path: "Rename or move a remote path over SFTP", "通过 SFTP 重命名或移动远端路径";
    /// Approval timeout row label in Advanced
    timeout_label: "Approval timeout (seconds)", "审批等待超时（秒）";
    /// Approval timeout row hint in Advanced
    timeout_hint: "How long pending MCP write/exec requests wait before auto-cancelling (15–600 seconds, default 120).",
        "待审批的写入或执行请求自动取消前的等待时长（15–600 秒，默认 120 秒）。";
    /// Approval timeout field placeholder
    timeout_placeholder: "120", "默认 120";
    /// Apply approval timeout button
    timeout_apply: "Apply timeout", "应用超时";
    /// Reset approval timeout button
    timeout_default: "Default (120s)", "默认 (120秒)";
    /// Validation error: invalid approval timeout
    timeout_invalid: "Enter a timeout between 15 and 600 seconds.", "请输入 15 到 600 秒之间的超时值。";
    /// Toast after updating approval timeout
    toast_timeout_updated: "MCP approval timeout updated to {seconds}s", "已将 MCP 审批超时更新为 {seconds} 秒";
    /// Active connected clients section heading
    clients_label: "Connected clients", "已连接客户端";
    /// Active connected clients section hint
    clients_hint: "Active MCP sessions authenticated against this server. Revoking a client immediately closes its session and cancels pending approvals.",
        "当前已认证的活跃 MCP 会话。撤销后将立即断开该客户端并取消其待处理审批。";
    /// Active connected clients empty state
    clients_empty: "No MCP clients are currently connected.", "当前暂无已连接的 MCP 客户端。";
    /// Revoke button for one connected client
    clients_revoke: "Revoke", "撤销";
    /// Compact connected clients count badge in topbar popover
    clients_count: "{count} connected client(s)", "{count} 个活跃客户端";
    /// Connected timestamp label on one active MCP client row
    clients_connected_at: "Connected {when}", "连接于 {when}";
    /// Last active timestamp label on one active MCP client row
    clients_last_active: "Active {when}", "活跃于 {when}";
    /// Toast after revoking one connected MCP client
    toast_client_revoked: "Revoked MCP client session ({client})", "已撤销 MCP 客户端会话（{client}）";
    /// Token embed mode toggle: environment variable template
    token_mode_env: "Env var (${SHELLUNE_MCP_TOKEN})", "环境变量 (${SHELLUNE_MCP_TOKEN})";
    /// Token embed mode toggle: literal inline token
    token_mode_inline: "Inline token", "内联明文令牌";
    /// Git secret-leak hint when EnvVar mode is used for project-local config files
    preset_git_env_hint: "Project config files are often committed to Git. Using ${SHELLUNE_MCP_TOKEN} avoids leaking your token; export SHELLUNE_MCP_TOKEN in your shell environment.",
        "项目级配置文件常会被提交至 Git，默认使用 ${SHELLUNE_MCP_TOKEN} 可防止令牌泄露；请在 Shell 环境中导出 SHELLUNE_MCP_TOKEN。";
    /// Git secret-leak warning when Inline mode is chosen for project-local config files
    preset_git_inline_warning: "Warning: this project-local config file will contain a literal Bearer Token. Do not commit it to Git — add it to .gitignore or switch back to Env var mode.",
        "警告：当前项目级配置将包含明文 Bearer Token，切勿提交到 Git 仓库！请加入 .gitignore 或切回环境变量模式。";
    /// Linux AppImage temporary mount warning for stdio presets
    preset_appimage_warning: "Shellune is running from a temporary AppImage mount (/tmp/.mount_*). Replace the command path with your permanent .AppImage file path so stdio clients keep working after restart.",
        "当前正从临时 AppImage 挂载路径 (/tmp/.mount_*) 运行，请将配置中的命令路径替换为固定的 .AppImage 文件路径，以免重启后 stdio 客户端失效。";
}

/// The MCP strings of one language.
#[must_use]
pub fn mcp_for(locale: Locale) -> &'static McpStrings {
    match locale {
        Locale::English => &ENGLISH_MCP,
        Locale::Chinese => &CHINESE_MCP,
    }
}

// ---------------------------------------------------------------------------
// Shared pieces of the AI, notes and MCP surfaces: rendered Markdown code blocks,
// the drop-down picker and toast actions (ADR-1, ADR-2, ADR-3).
// ---------------------------------------------------------------------------

/// Declares [`SharedStrings`] and its two tables from one list.
macro_rules! shared_strings {
    ($($(#[doc = $doc:literal])* $field:ident: $en:literal, $zh:literal;)*) => {
        /// Strings of the pieces the AI panel, the notes and MCP share.
        pub struct SharedStrings {
            $($(#[doc = $doc])* pub $field: &'static str,)*
        }

        impl SharedStrings {
            /// Every string of the table, in declaration order, for the completeness test.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code))]
            pub fn all(&self) -> Vec<&'static str> {
                vec![$(self.$field),*]
            }
        }

        /// The shared strings in English.
        pub static ENGLISH_SHARED: SharedStrings = SharedStrings { $($field: $en,)* };
        /// The shared strings in Chinese.
        pub static CHINESE_SHARED: SharedStrings = SharedStrings { $($field: $zh,)* };
    };
}

shared_strings! {
    /// Label of a code block that names no language
    code_plain: "Code", "代码";
    /// Copy button of a rendered code block
    code_copy: "Copy", "复制";
    /// Tooltip of a code block's copy button
    code_copy_hint: "Copy code", "复制代码";
    /// Insert button of a rendered code block
    code_insert: "Insert", "插入";
    /// Tooltip of a code block's insert button
    code_insert_hint: "Insert into the terminal (not run)", "插入到终端（不执行）";
    /// Run button of a rendered code block
    code_run: "Run…", "运行…";
    /// Tooltip of a code block's run button
    code_run_hint: "Run… (runs after you confirm)", "运行…（确认后执行）";
    /// Tooltip of a risky code block's run button
    code_run_risky_hint: "Caution: destructive command — review carefully before confirming",
        "注意：包含高风险操作 — 确认执行前请仔细核对";
    /// Callout heading: Note
    callout_note: "Note", "说明";
    /// Callout heading: Tip
    callout_tip: "Tip", "提示";
    /// Callout heading: Important
    callout_important: "Important", "重要";
    /// Callout heading: Warning
    callout_warning: "Warning", "警告";
    /// Callout heading: Caution
    callout_caution: "Caution", "危险";
    /// Tooltip of insert/run while no terminal can take the code
    code_no_terminal: "Open a live terminal session to insert or run code",
        "打开一个已连接的终端会话后才能插入或运行";
    /// Placeholder of a drop-down trigger with nothing chosen
    select_placeholder: "Choose…", "请选择…";
    /// Placeholder of a picker's search field
    picker_search: "Type to filter", "输入关键字筛选";
    /// A picker's search matched nothing
    picker_no_match: "No matches", "没有匹配项";
    /// A picker has nothing to offer
    picker_empty: "Nothing to choose from", "暂无可选项";
    /// The keys a picker answers
    picker_keys: "↑↓ move · Enter choose · Esc close", "↑↓ 移动 · Enter 选择 · Esc 关闭";
    /// Action button on a toast about a saved note
    toast_open_note: "Open note", "打开笔记";
    /// Transient copied label on copy buttons
    copied_short: "Copied", "已复制";
    /// Tooltip of a side panel's close button
    close_panel: "Close panel", "关闭面板";
    /// The side panel's AI tab
    side_tab_ai: "AI", "AI 助手";
    /// The side panel's notes tab
    side_tab_notes: "Runbooks", "运维手册";
    /// Name of the session bar's sidebar toggle when it opens both AI and notes
    side_panel_ai_and_notes: "AI assistant and notes", "AI 助手与笔记";
    /// Side panel drag divider tooltip
    side_panel_divider_hint: "Drag to resize · Double-click to reset", "拖拽调整宽度 · 双击重置";
    /// Tooltip hint on a safe Markdown link
    md_link_tooltip: "{url} · Right-click to copy", "{url} · 右键复制链接";
    /// Toast when a Markdown link is copied
    md_link_copied: "Link copied", "已复制链接";
    /// Table actions in Chat and Runbooks
    md_table_title: "Table", "表格";
    md_table_size: "{rows} × {cols}", "{rows} 行 · {cols} 列";
    md_table_expand: "Expand", "放大查看";
    md_table_copy: "Copy table", "复制表格";
    md_table_copy_tip: "Copy just this table as Markdown", "仅复制这张表格的 Markdown 源码";
    /// Command palette group heading for Runbook notes
    palette_group_notes: "Runbook notes", "运维笔记";
    /// Top-bar and navigation label for full-screen AI workspace
    nav_ai: "AI", "AI 助手";
    /// Navigation summary for full-screen AI workspace
    nav_ai_summary: "Full-screen AI chat and troubleshooting workspace",
        "全屏 AI 对话与终端排障工作区";
    /// Top-bar and navigation label for full-screen Runbook notes workspace
    nav_notes: "Runbooks", "运维手册";
    /// Navigation summary for full-screen Runbook notes workspace
    nav_notes_summary: "Full-screen Runbook notes and knowledge workspace",
        "全屏运维笔记与知识库工作区";
    /// Side panel header button to expand to the full-screen workspace
    expand_fullscreen: "Expand to full screen", "展开到全屏";
    /// Full-screen workspace header button to dock back beside the active terminal
    dock_side_panel: "Dock to side panel", "停靠回终端侧栏";
    /// Disabled tooltip when no terminal session exists to dock beside
    dock_no_terminal: "Open a terminal session to dock in side panel",
        "打开终端会话后可停靠到侧栏";
    /// Tooltip of a code block's Save-to-Snippet button
    code_save_snippet: "Save as snippet", "存为快捷命令";
    /// Tooltip of a code block's Save-to-Note button
    code_save_note: "Save as note", "存为运维笔记";
    /// Badge label inside a safe Markdown image card
    md_image_badge: "Image", "图片";
    /// Safety caption for external http(s) Markdown image cards
    md_image_external_hint: "External image link (not fetched automatically)",
        "外部图片链接（不会自动发起网络请求）";
    /// Safety caption for local or non-http Markdown image cards
    md_image_local_hint: "Image reference (not loaded automatically)",
        "图片引用（不会自动加载）";
    /// Warning shown in single-host delete dialog when Runbook notes are bound to that host
    host_delete_bound_notes_warning: "{count} Runbook notes are bound to this host and will become unlinked (notes are kept).",
        "有 {count} 条运维笔记关联了此主机，删除后关联将失效（笔记内容会保留）。";
    /// Warning shown in batch-host delete dialog when Runbook notes are bound to selected hosts
    host_batch_delete_bound_notes_warning: "{count} Runbook notes are bound to the selected hosts and will become unlinked (notes are kept).",
        "有 {count} 条运维笔记关联了所选主机，删除后关联将失效（笔记内容会保留）。";
    /// App close confirmation heading when only an unsaved Runbook note draft blocks closing
    close_app_unsaved_note_heading: "Unsaved changes will be lost",
        "以下未保存的修改将丢失";
    /// Item line inside app close confirmation for an unsaved note draft
    close_app_unsaved_note_item: "Unsaved note draft: {title}", "未保存的笔记草稿：{title}";
    /// Fallback label when an unsaved note draft has an empty title
    close_app_unsaved_note_untitled: "Untitled note", "未命名笔记";
}

/// The shared strings of the current language.
#[must_use]
pub fn shared() -> &'static SharedStrings {
    shared_for(Locale::current())
}

/// The shared strings of one language.
#[must_use]
pub fn shared_for(locale: Locale) -> &'static SharedStrings {
    match locale {
        Locale::English => &ENGLISH_SHARED,
        Locale::Chinese => &CHINESE_SHARED,
    }
}

/// Why an AI provider configuration cannot be saved, in a language.
#[must_use]
pub fn ai_provider_problem_text(
    problem: &shellune_core::AiProviderProblem,
    locale: Locale,
) -> String {
    let strings = ai_for(locale);
    match problem {
        shellune_core::AiProviderProblem::EmptyName => strings.problem_empty_name.to_owned(),
        shellune_core::AiProviderProblem::NameTooLong { max } => {
            fill(strings.problem_name_long, &[("max", &max.to_string())])
        }
        shellune_core::AiProviderProblem::ControlCharacterInName => {
            strings.problem_name_control.to_owned()
        }
        shellune_core::AiProviderProblem::EmptyBaseUrl => strings.problem_empty_url.to_owned(),
        shellune_core::AiProviderProblem::BaseUrlTooLong { max } => {
            fill(strings.problem_url_long, &[("max", &max.to_string())])
        }
        shellune_core::AiProviderProblem::InvalidBaseUrl => strings.problem_invalid_url.to_owned(),
        shellune_core::AiProviderProblem::InsecureHttpNotConfirmed { host } => {
            fill(strings.problem_insecure_http, &[("host", host)])
        }
        shellune_core::AiProviderProblem::EmptyModel => strings.problem_empty_model.to_owned(),
        shellune_core::AiProviderProblem::ModelTooLong { max } => {
            fill(strings.problem_model_long, &[("max", &max.to_string())])
        }
        shellune_core::AiProviderProblem::ControlCharacterInModel => {
            strings.problem_model_control.to_owned()
        }
        shellune_core::AiProviderProblem::Unknown { .. } => strings.problem_unknown.to_owned(),
    }
}

/// Why an AI provider book extended option, system rule, or custom slash template
/// cannot be saved, in a language (R2).
#[must_use]
pub fn ai_book_problem_text(problem: &shellune_core::AiBookProblem, locale: Locale) -> String {
    let strings = ai_for(locale);
    match problem {
        shellune_core::AiBookProblem::InvalidModel(inner) => {
            ai_provider_problem_text(inner, locale)
        }
        shellune_core::AiBookProblem::TooManyModels { max } => fill(
            strings.problem_too_many_models,
            &[("max", &max.to_string())],
        ),
        shellune_core::AiBookProblem::InvalidTemperature => {
            strings.problem_invalid_temperature.to_owned()
        }
        shellune_core::AiBookProblem::InvalidOutputLimit { max } => fill(
            strings.problem_invalid_output_limit,
            &[("max", &max.to_string())],
        ),
        shellune_core::AiBookProblem::SystemPromptTooLong { max } => fill(
            strings.problem_system_prompt_long,
            &[("max", &max.to_string())],
        ),
        shellune_core::AiBookProblem::EmptyHostRulePrompt => {
            strings.problem_empty_host_rule.to_owned()
        }
        shellune_core::AiBookProblem::TooManyHostRules { max } => fill(
            strings.problem_too_many_host_rules,
            &[("max", &max.to_string())],
        ),
        shellune_core::AiBookProblem::EmptySlashCommand => {
            strings.problem_empty_slash_cmd.to_owned()
        }
        shellune_core::AiBookProblem::SlashCommandTooLong { max } => {
            fill(strings.problem_slash_cmd_long, &[("max", &max.to_string())])
        }
        shellune_core::AiBookProblem::InvalidSlashCommand => {
            strings.problem_invalid_slash_cmd.to_owned()
        }
        shellune_core::AiBookProblem::DuplicateSlashCommand { command } => {
            fill(strings.problem_dup_slash_cmd, &[("command", command)])
        }
        shellune_core::AiBookProblem::EmptySlashTitle => {
            strings.problem_empty_slash_title.to_owned()
        }
        shellune_core::AiBookProblem::SlashTitleTooLong { max } => fill(
            strings.problem_slash_title_long,
            &[("max", &max.to_string())],
        ),
        shellune_core::AiBookProblem::ControlCharacterInSlashTitle => {
            strings.problem_slash_title_control.to_owned()
        }
        shellune_core::AiBookProblem::EmptySlashPrompt => {
            strings.problem_empty_slash_prompt.to_owned()
        }
        shellune_core::AiBookProblem::SlashPromptTooLong { max } => fill(
            strings.problem_slash_prompt_long,
            &[("max", &max.to_string())],
        ),
        shellune_core::AiBookProblem::TooManySlashTemplates { max } => {
            fill(strings.problem_too_many_slash, &[("max", &max.to_string())])
        }
        shellune_core::AiBookProblem::UnknownSlashTemplate { .. }
        | shellune_core::AiBookProblem::UnknownProvider { .. } => {
            strings.problem_unknown.to_owned()
        }
    }
}

/// Why a shortcut command cannot be saved, in a language.
///
/// The domain crate words its refusals in English so they stay language-neutral; the
/// dialog says them in the language of the window, with the limit filled in.
#[must_use]
pub fn snippet_problem_text(problem: &SnippetProblem, locale: Locale) -> String {
    let ux = ux_for(locale);
    match problem {
        SnippetProblem::EmptyName => ux.snippet_problem_name_empty.to_owned(),
        SnippetProblem::NameTooLong { max } => {
            fill(ux.snippet_problem_name_long, &[("max", &max.to_string())])
        }
        SnippetProblem::EmptyBody => ux.snippet_problem_body_empty.to_owned(),
        SnippetProblem::BodyTooLong { max } => {
            fill(ux.snippet_problem_body_long, &[("max", &max.to_string())])
        }
        SnippetProblem::Unknown { .. } => ux.snippet_problem_unknown.to_owned(),
        // Tags are the snippet library's labels (R2), entered in the editor.
        SnippetProblem::TagTooLong { max } => match locale {
            Locale::English => format!("A tag is limited to {max} characters."),
            Locale::Chinese => format!("标签最多 {max} 个字符。"),
        },
        SnippetProblem::InvalidTag => match locale {
            Locale::English => "A tag cannot contain control characters.".to_owned(),
            Locale::Chinese => "标签不能包含控制字符。".to_owned(),
        },
        SnippetProblem::TooManyTags { max } => match locale {
            Locale::English => format!("A shortcut command can carry at most {max} tags."),
            Locale::Chinese => format!("每条快捷命令最多 {max} 个标签。"),
        },
        SnippetProblem::LineDelayTooLong { max } => match locale {
            Locale::English => format!("Line delay cannot exceed {max} ms."),
            Locale::Chinese => format!("行间延迟不能超过 {max} 毫秒。"),
        },
    }
}

/// A problem in a shortcut command's variables, with the line and column it is at in
/// `body`, in the interface language (R2).
#[must_use]
pub fn template_problem_text(
    error: &shellune_core::TemplateError,
    body: &str,
    locale: Locale,
) -> String {
    use shellune_core::TemplateErrorKind;
    let strings = snippet_vars_for(locale);
    let (line, column) = error.line_column(body);
    let reason = match &error.kind {
        TemplateErrorKind::Unclosed => strings.problem_unclosed.to_owned(),
        TemplateErrorKind::EmptyName => strings.problem_empty_name.to_owned(),
        TemplateErrorKind::InvalidName => strings.problem_invalid_name.to_owned(),
        TemplateErrorKind::MissingValue { name } => fill(strings.fill_missing, &[("name", name)]),
    };
    fill(
        strings.template_problem,
        &[
            ("line", &line.to_string()),
            ("column", &column.to_string()),
            ("reason", &reason),
        ],
    )
}

/// The name of one tab colour in a language.
///
/// The colour is there to tell tabs apart, so it is also written out: a tab never
/// depends on being seen in colour to be identified.
#[must_use]
pub fn tab_accent_label(accent: TabAccent, locale: Locale) -> &'static str {
    let strings = locale.strings();
    match accent {
        TabAccent::Iris => strings.tab_accent_iris,
        TabAccent::Violet => strings.tab_accent_violet,
        TabAccent::Teal => strings.tab_accent_teal,
        TabAccent::Lime => strings.tab_accent_lime,
        TabAccent::Orchid => strings.tab_accent_orchid,
        TabAccent::Clay => strings.tab_accent_clay,
    }
}

/// How long ago something happened, said the way a list row says it.
///
/// A list of servers is scanned for "which one did I use last", which an absolute UTC
/// stamp answers only after arithmetic. The exact stamp stays one hover away; this is
/// the glanceable part. A moment in the future (a clock that moved back) reads as
/// "just now" instead of a negative age.
#[must_use]
pub fn relative_time(then_unix: u64, now_unix: u64, locale: Locale) -> String {
    let seconds = now_unix.saturating_sub(then_unix);
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    match locale {
        Locale::English => match () {
            () if minutes < 1 => "just now".to_owned(),
            () if hours < 1 => format!("{minutes} min ago"),
            () if days < 1 => format!("{hours} h ago"),
            () if days == 1 => "yesterday".to_owned(),
            () if days < 30 => format!("{days} days ago"),
            () if days < 365 => format!("{} mo ago", days / 30),
            () => format!("{} y ago", days / 365),
        },
        Locale::Chinese => match () {
            () if minutes < 1 => "刚刚".to_owned(),
            () if hours < 1 => format!("{minutes} 分钟前"),
            () if days < 1 => format!("{hours} 小时前"),
            () if days == 1 => "昨天".to_owned(),
            () if days < 30 => format!("{days} 天前"),
            () if days < 365 => format!("{} 个月前", days / 30),
            () => format!("{} 年前", days / 365),
        },
    }
}

/// Fills `{name}` placeholders and adjusts English singular/plural agreement when a
/// `"count"` placeholder is supplied.
#[must_use]
pub fn fill(template: &str, pairs: &[(&str, &str)]) -> String {
    let mut text = template.to_owned();
    let mut count_value: Option<&str> = None;
    for (name, value) in pairs {
        if *name == "count" {
            count_value = Some(*value);
        }
        text = text.replace(&format!("{{{name}}}"), value);
    }
    if let Some(count) = count_value {
        text = adjust_english_plural(text, count == "1");
    }
    text
}

/// Fills `{count}` in `template` with English singular/plural agreement.
#[must_use]
#[allow(dead_code)]
pub fn fill_count(template: &str, count: usize) -> String {
    fill(template, &[("count", &count.to_string())])
}

/// Normalises English singular/plural forms after `{count}` has been substituted.
/// Chinese strings contain none of these English patterns and pass through untouched.
fn adjust_english_plural(mut text: String, singular: bool) -> String {
    if singular {
        text = text.replace("1 folder(s) were", "1 folder was");
        text = text.replace("(s)", "");
        for (plural_phrase, singular_phrase) in [
            ("1 saved passwords are", "1 saved password is"),
            ("1 passwords were", "1 password was"),
            ("1 passwords no longer", "1 password no longer"),
            ("1 servers have", "1 server has"),
            ("1 servers had", "1 server had"),
            ("1 connections sign", "1 connection signs"),
            ("1 connections", "1 connection"),
            ("1 terminal sessions", "1 terminal session"),
            ("1 file transfers", "1 file transfer"),
            ("1 remote desktops", "1 remote desktop"),
            ("1 serial sessions", "1 serial session"),
            ("1 selected hosts", "1 selected host"),
            ("1 hosts", "1 host"),
            ("1 Runbook notes are", "1 Runbook note is"),
            ("1 earlier lines are", "1 earlier line is"),
            ("1 older runs are", "1 older run is"),
            ("1 lines", "1 line"),
            ("1 steps", "1 step"),
            ("1 jumps", "1 jump"),
            ("1 times", "1 time"),
            ("1 changes", "1 change"),
            ("1 paths", "1 path"),
            ("1 entries", "1 entry"),
        ] {
            if text.contains(plural_phrase) {
                text = text.replace(plural_phrase, singular_phrase);
            }
        }
    } else {
        text = text.replace("(s)", "s");
    }
    text
}

#[cfg(test)]
mod ux_tests {
    use super::*;

    // Discover slots instead of keeping a second list of placeholder names per table.
    fn placeholders(text: &str) -> std::collections::BTreeSet<&str> {
        text.split('{')
            .skip(1)
            .filter_map(|part| part.split_once('}').map(|(name, _)| name))
            .filter(|name| {
                !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
            .collect()
    }

    fn check_translations(table: &str, english: Vec<&str>, chinese: Vec<&str>) {
        assert_eq!(english.len(), chinese.len(), "{table}");
        for (i, (en, zh)) in english.into_iter().zip(chinese).enumerate() {
            assert!(
                !en.trim().is_empty() && !zh.trim().is_empty(),
                "{table} row {i}: {en:?} / {zh:?}"
            );
            assert_ne!(en, zh, "untranslated {table} row {i}: {en}");
            assert_eq!(placeholders(en), placeholders(zh), "{table}: {en} / {zh}");
        }
    }

    macro_rules! check_tables {
        ($($lookup:path),+ $(,)?) => {
            $(check_translations(stringify!($lookup),$lookup(Locale::English).all(), $lookup(Locale::Chinese).all());)+
        };
    }

    #[test]
    fn app_translations_have_matching_placeholders() {
        check_tables!(
            ux_for,
            backup_for,
            sync_for,
            proxy_for,
            telnet_for,
            import_for,
            automation_for,
            inband_for,
            broadcast_for,
            snippet_vars_for,
            guard_for,
            security_for,
            startup_for,
            update_for,
            notes_for,
            ai_for,
            mcp_for,
            shared_for,
            session_logs_for,
        );
        for zh in shared_for(Locale::Chinese).all() {
            assert!(
                zh.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "{zh} has no Chinese characters"
            );
        }
    }

    #[test]
    fn panel_translations_have_matching_placeholders() {
        check_tables!(
            ai_ux::ai_ux_for,
            chrome_redesign_ux::chrome_redesign_ux_for,
            file_search::for_locale,
            mcp_redesign_ux::mcp_redesign_ux_for,
            menus_redesign_ux::menus_redesign_ux_for,
            monitor_ux::monitor_ux_for,
            redesign_ux::redesign_ux_for,
            sftp_ux::sftp_ux_for,
            tabs_panes_ux::tabs_panes_ux_for,
            terminal_linkage_ux::terminal_linkage_for,
            terminal_pane_ux::terminal_pane_ux_for,
            tool_policy_ux::tool_policy_for,
            workbench_ux::workbench_ux_for,
        );
    }

    #[test]
    fn relative_time_reads_at_a_glance_in_both_languages() {
        let now = 1_700_000_000;
        assert_eq!(relative_time(now, now, Locale::English), "just now");
        assert_eq!(relative_time(now + 50, now, Locale::Chinese), "刚刚");
        assert_eq!(
            relative_time(now - 5 * 60, now, Locale::English),
            "5 min ago"
        );
        assert_eq!(
            relative_time(now - 3 * 3600, now, Locale::Chinese),
            "3 小时前"
        );
        assert_eq!(relative_time(now - 30 * 3600, now, Locale::Chinese), "昨天");
        assert_eq!(
            relative_time(now - 9 * 86_400, now, Locale::English),
            "9 days ago"
        );
        assert_eq!(
            relative_time(now - 70 * 86_400, now, Locale::Chinese),
            "2 个月前"
        );
        assert_eq!(
            relative_time(now - 800 * 86_400, now, Locale::English),
            "2 y ago"
        );
    }

    #[test]
    fn every_automation_refusal_is_said_in_the_window_language() {
        use shellune_core::AutomationProblem as Problem;
        let problems = [
            Problem::TooManySteps { max: 32 },
            Problem::EmptyExpect { step: 2 },
            Problem::ExpectTooLong { step: 3, max: 256 },
            Problem::SendTooLong { max: 1024 },
            Problem::TimeoutOutOfRange { step: 4, max: 600 },
            Problem::TooManyTriggers { max: 64 },
            Problem::EmptyTriggerName,
            Problem::TriggerNameTooLong { max: 64 },
            Problem::EmptyPattern,
            Problem::PatternTooLong { max: 512 },
            Problem::DuplicateTrigger {
                id: shellune_core::TriggerId::new(),
            },
        ];
        for problem in &problems {
            let english = automation_problem_text(problem, Locale::English);
            let chinese = automation_problem_text(problem, Locale::Chinese);
            assert!(!english.contains('{'), "{english}");
            assert!(!chinese.contains('{'), "{chinese}");
            assert_ne!(english, chinese, "{problem:?} is not translated");
            assert!(
                chinese
                    .chars()
                    .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "{chinese}"
            );
            assert_ne!(chinese, problem.to_string());
        }
        assert_eq!(
            automation_problem_text(&Problem::EmptyExpect { step: 2 }, Locale::Chinese),
            "第 2 步没有填写等待文本。"
        );
    }

    #[test]
    fn backup_and_sync_dataset_names_follow_the_locale() {
        assert_eq!(ENGLISH_BACKUP.locale(), Locale::English);
        assert_eq!(CHINESE_BACKUP.locale(), Locale::Chinese);
        assert_eq!(dataset_name("snippets", Locale::Chinese), "常用命令");
        assert_eq!(dataset_name("known_hosts", Locale::English), "trusted keys");
        assert_eq!(
            dataset_list(&["hosts", "groups"], Locale::Chinese),
            "主机、分组"
        );
        assert_eq!(
            dataset_list(&["hosts", "groups"], Locale::English),
            "hosts, groups"
        );
    }

    #[test]
    fn fill_replaces_every_placeholder() {
        assert_eq!(fill("{a} to {b}", &[("a", "x"), ("b", "y")]), "x to y");
    }

    #[test]
    fn fill_count_adjusts_english_singular_and_plural_without_touching_chinese() {
        assert_eq!(fill_count(ENGLISH_UX.hosts_moved, 1), "1 host moved");
        assert_eq!(fill_count(ENGLISH_UX.hosts_moved, 3), "3 hosts moved");
        assert_eq!(
            fill_count(ENGLISH_BACKUP.export_done_secrets, 1),
            "1 saved password is in the file, encrypted"
        );
        assert_eq!(
            fill_count(ENGLISH_BACKUP.export_done_secrets, 2),
            "2 saved passwords are in the file, encrypted"
        );
        assert_eq!(
            fill_count(ENGLISH_UPDATE.confirm_terminals, 1),
            "1 terminal session"
        );
        assert_eq!(
            fill_count(ENGLISH_UPDATE.confirm_terminals, 4),
            "4 terminal sessions"
        );
        assert_eq!(fill_count(ENGLISH_SECURITY.hosts_count, 1), "1 connection");
        assert_eq!(fill_count(ENGLISH_SECURITY.hosts_count, 0), "0 connections");
        assert_eq!(fill_count(CHINESE_UX.hosts_moved, 1), "已移动 1 台主机");
    }

    #[test]
    fn the_scp_hint_gives_each_direction_its_own_example() {
        // Upload types a remote *directory* and Download types the remote *file*; one
        // shared "~/report.txt" example would send the upload direction to a directory
        // that is really a file, and the task would fail on a correctly written path.
        assert!(
            ENGLISH
                .files_sftp_scp_hint
                .contains("remote directory (for example ~)")
        );
        assert!(
            ENGLISH
                .files_sftp_scp_hint
                .contains("remote file (for example ~/report.txt)")
        );
        assert!(CHINESE.files_sftp_scp_hint.contains("远端目录（例如 ~）"));
        assert!(
            CHINESE
                .files_sftp_scp_hint
                .contains("远端文件（例如 ~/报告.txt）")
        );
    }
}
