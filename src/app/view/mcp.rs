//! Local MCP Server controller wiring, `McpBackend` dispatch onto `ShelluneView`,
//! non-blocking window approval banner, and MCP Settings page (R1, R7, R8, R10, R11).

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures_channel::oneshot;
use gpui::prelude::*;
use gpui::{
    AnyElement, ClickEvent, Context, Div, FocusHandle, FontWeight, KeyDownEvent, MouseButton,
    SharedString, Stateful, Window, div, px, relative,
};
use shellune_core::diff::{DiffLineKind, TextDiff};
use shellune_core::monitor::{
    ContainerOverview, ContainerRuntimeDetails, CpuCoreUsage, DiskIoRate, MonitorModuleStatus,
    NetworkPortEntry, ProcessEntry, ResourceSampler, ResourceSnapshot, SystemServiceOverview,
    now_unix_ms, parse_container_ports,
};
use shellune_core::{HostId, NoteId, SecretString, SessionId, SessionKind, SessionState};
use shellune_mcp::{
    APPROVAL_GATED_TOOL_NAMES, ActiveMcpSession, AppendNoteResult, ApprovalOperation,
    ApprovalRiskReason, CreateNoteInput, DEFAULT_BLOCK_MAX_OUTPUT_BYTES,
    DEFAULT_EXECUTE_WAIT_TIMEOUT_SECS, EXPOSED_TOOL_NAMES, EditedApprovalPayload,
    ExecuteCommandOptions, ExecuteCommandResult, InsertTerminalResult,
    MAX_EXECUTE_WAIT_TIMEOUT_SECS, MAX_LIST_SNIPPETS_LIMIT, MAX_MONITOR_PROCESSES_LIMIT,
    MAX_MONITOR_RUNTIME_LIMIT, McpAuditEvent, McpAuditObserver, McpAuditOutcome, McpBackendError,
    McpClientPreset, McpCommandBlock, McpCommandBlocksResponse, McpCpuCoreMetric, McpDiskIoMetric,
    McpDiskMountMetric, McpHostSummary, McpMemoryMetric, McpMonitorContainerEntry,
    McpMonitorContainerPort, McpMonitorMetricsResult, McpMonitorPortEntry, McpMonitorProcessEntry,
    McpMonitorProcessSort, McpMonitorProcessesResult, McpMonitorRuntimeQuery,
    McpMonitorRuntimeResult, McpMonitorServiceEntry, McpNetInterfaceMetric, McpNoteDetail,
    McpNoteSearchResponse, McpNoteSummary, McpProbeError, McpServer, McpServerConfig,
    McpServerError, McpSessionSummary, McpSftpDeleteResult, McpSftpListDirResult,
    McpSftpReadFileResult, McpSftpRenameResult, McpSftpTransferResult, McpSftpWriteFileResult,
    McpSnippetListResponse, McpSnippetSummary, McpSwapMetric, McpTerminalOutput,
    ReadableTerminalOutput, SearchNotesQuery, SftpWriteDiff, SftpWritePreview,
    TerminalSessionPreflight, TokenEmbedMode, UpdateNoteInput, approval_channel,
    assess_approval_risk_with_context, enforce_bounded_terminal_text, generate_token,
    probe_local_mcp_endpoint, redact_sensitive_text_with_secret, truncate_tail_utf8,
};
use shellune_ssh::monitor::{ContainerEnginePreference, ContainerPrivilege};
use shellune_ssh::{Cancel, SharedSshTransport};
use shellune_storage::{
    AppSecret, DEFAULT_MCP_APPROVAL_TIMEOUT_SECS, MAX_MCP_APPROVAL_TIMEOUT_SECS,
    MIN_MCP_APPROVAL_TIMEOUT_SECS, McpSettings,
};
use shellune_terminal::BlockStatus;
use uuid::Uuid;

use super::ShelluneView;
use super::shell::{NoticeForm, notice_icon};
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy;
use crate::app::hub::{AppHub, HubBroadcast};
use crate::app::icons::{self, Icon};
use crate::app::layout::{Leaf, Node};
use crate::app::mcp::{
    GpuiMcpBackend, McpAsyncQueue, McpAuditFilter, McpBackendCall, McpProbeState, McpStop,
    ReviewedTerminalInput, audit_event_to_record, exec_sftp_delete_path, exec_sftp_download_file,
    exec_sftp_list_dir, exec_sftp_read_file, exec_sftp_rename_path, exec_sftp_upload_file,
    exec_sftp_write_file, format_audit_events_csv, format_audit_events_json, masked_token_preview,
    resolve_stdio_binary_path, spawn_sftp_operation,
};
use crate::app::notes::NoteSaveError;
use crate::app::notify::SystemNotice;
use crate::app::theme::{self, Elevation, Tone, palette, radius, spacing};

/// Width of the loopback port input field on the MCP Settings page, before zoom.
const MCP_PORT_FIELD_WIDTH: f32 = 124.0;

/// Key of the transient "fixed to port" line in the MCP header (ADR-3).
const MCP_PORT_FIXED_FEEDBACK: &str = "settings.mcp.port_fixed";

/// Maximum height of the scrollable full-content preview and inline editor in the approval banner, before zoom.
pub(super) const MCP_APPROVAL_CONTENT_MAX_HEIGHT: f32 = 160.0;

/// Limit the running commands strip to a few lines, before zoom.
const MCP_COMMAND_PROGRESS_MAX_HEIGHT: f32 = 56.0;

/// Maximum height of the inline read-only note preview inside the approval banner, before zoom.
const MCP_NOTE_PREVIEW_MAX_HEIGHT: f32 = 120.0;

/// Minimum width of the optional rejection reason input in the approval banner, before zoom.
const MCP_DENY_REASON_MIN_WIDTH: f32 = 180.0;

/// Minimum width of the Recent Activity search input in MCP Settings, before zoom.
const MCP_AUDIT_FILTER_MIN_WIDTH: f32 = 180.0;

/// Share of the window column the approval banner may take; its details scroll inside
/// it so the decision footer always stays on screen.
const MCP_APPROVAL_MAX_SHARE: f32 = 0.6;

/// Minimum readable width for grant scope text before wrapping the action.
const MCP_GRANT_DESCRIPTION_MIN_WIDTH: f32 = 180.0;

/// Narrowest the approval footer's timeout sentence gets before the buttons wrap
/// under it, before zoom.
const MCP_APPROVAL_HINT_MIN_WIDTH: f32 = 160.0;

/// Maximum height of the tool list on the settings page, before zoom; a longer list
/// scrolls inside it.
const MCP_TOOLS_MAX_HEIGHT: f32 = 260.0;

/// Maximum height of the live client configuration preview box, before zoom.
const MCP_PREVIEW_MAX_HEIGHT: f32 = 200.0;

/// Maximum height of the Recent Activity audit log list, before zoom.
const MCP_AUDIT_MAX_HEIGHT: f32 = 220.0;

/// Maximum height of the connected clients list in MCP Settings, before zoom.
const MCP_CLIENTS_MAX_HEIGHT: f32 = 180.0;

/// Width of the client drop-down in the connect-a-client card, before zoom.
const MCP_CLIENT_PICKER_WIDTH: f32 = 180.0;

/// Width of the ambient topbar MCP quick-status popover card, before zoom.
const MCP_POPOVER_WIDTH: f32 = 340.0;

/// Margin between the topbar popover card and the window edges, before zoom.
const MCP_POPOVER_EDGE_MARGIN: f32 = 12.0;

/// Auto-hide duration for a revealed Bearer Token in MCP Settings (R7).
const MCP_TOKEN_REVEAL_TIMEOUT: Duration = Duration::from_secs(30);

/// Proper-noun client brand labels for the MCP Client Configuration preset tabs.
const PRESET_CLAUDE_CODE: &str = "Claude Code";
const PRESET_CURSOR: &str = "Cursor";
const PRESET_VS_CODE: &str = "VS Code";
const PRESET_WINDSURF: &str = "Windsurf";
const PRESET_ZED: &str = "Zed";
const PRESET_GEMINI_CLI: &str = "Gemini CLI";
const PRESET_CLAUDE_DESKTOP: &str = "Claude Desktop";
const PRESET_CODEX: &str = "Codex";

/// Poll step for `execute_terminal_command(wait_for_completion = true)`.
const EXEC_WAIT_POLL_STEP: Duration = Duration::from_millis(50);

/// Quiet window after output stops before returning `completion_source = "output_idle"`
/// on terminals without OSC 133/633 shell integration.
const EXEC_WAIT_IDLE_SETTLE: Duration = Duration::from_millis(800);

/// Maximum wait window for `connect_host` after approval before timing out.
const CONNECT_HOST_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Poll step while waiting for an approved `connect_host` session to become connected.
const CONNECT_HOST_POLL_STEP: Duration = Duration::from_millis(100);

/// Grace padding added to the UI cleanup timer after the server approval timeout elapses.
const APPROVAL_PRUNE_GRACE: Duration = Duration::from_millis(60);

/// How often the approval banner repaints its countdown while a request waits.
const APPROVAL_TICK: Duration = Duration::from_secs(1);

/// How often the running MCP server polls `active_sessions()` so newly connected or
/// disconnected clients appear in MCP Settings and the topbar popover in real time (R9).
const CLIENTS_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// Approval content longer than this many lines starts folded in the banner.
const APPROVAL_FOLD_LINES: usize = 3;

/// Approval content longer than this many characters starts folded in the banner.
const APPROVAL_FOLD_CHARS: usize = 400;

/// At or below this many seconds left, the approval countdown turns to the danger tone.
const APPROVAL_URGENT_SECS: u64 = 10;

/// Maximum diff rows shown while an approval card/banner is collapsed.
const SFTP_DIFF_COLLAPSED_LINES: usize = 24;

/// Maximum diff rows shown when expanded so massive diffs stay responsive.
const SFTP_DIFF_EXPANDED_LINES: usize = 240;

/// Maximum characters rendered per diff line before truncating cleanly.
const SFTP_DIFF_MAX_LINE_CHARS: usize = 320;

/// Maximum characters rendered for a preflight read-failure explanation.
const SFTP_DIFF_MAX_REASON_CHARS: usize = 240;

/// Maximum height of the scrollable SFTP write diff box, before zoom.
const SFTP_DIFF_VIEW_MAX_HEIGHT: f32 = 220.0;

/// Fixed gutter width for one line-number column inside the SFTP diff preview, before zoom.
const SFTP_DIFF_LINE_NUM_WIDTH: f32 = 34.0;

/// Whether a Unicode scalar is a bidirectional override/isolate control that could
/// visually spoof code in an approval diff preview.
const fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Sanitizes control/escape/bidi characters and truncates `raw` cleanly to `max_chars`
/// for safe rendering inside approval diff previews (R7, R9).
pub(super) fn sanitize_diff_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars.saturating_add(4)));
    let mut count = 0usize;
    let mut truncated = false;
    for ch in raw.chars() {
        if count >= max_chars {
            truncated = true;
            break;
        }
        if ch == '\t' {
            let spaces = 4usize.min(max_chars.saturating_sub(count));
            for _ in 0..spaces {
                out.push(' ');
            }
            count += spaces;
        } else if is_bidi_control(ch) {
            out.push('\u{FFFD}');
            count += 1;
        } else if ch.is_control() {
            let escaped = format!("\\x{:02x}", ch as u32);
            for ec in escaped.chars() {
                if count >= max_chars {
                    truncated = true;
                    break;
                }
                out.push(ec);
                count += 1;
            }
            if truncated {
                break;
            }
        } else {
            out.push(ch);
            count += 1;
        }
    }
    if truncated {
        out.push('…');
    }
    out
}

/// Formats a byte count cleanly for SFTP write diff summaries.
pub(super) fn format_diff_byte_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Scrubs secrets from any `ReadFailed` error reason inside an [`SftpWritePreview`].
pub(super) fn redact_sftp_write_preview_error(
    preview: SftpWritePreview,
    active_token: Option<&SecretString>,
) -> SftpWritePreview {
    match preview.diff {
        SftpWriteDiff::ReadFailed(reason) => {
            let scrubbed = redact_sensitive_text_with_secret(&reason, active_token);
            SftpWritePreview::read_failed(scrubbed.text)
        }
        _ => preview,
    }
}

/// Counts total displayable rows (hunk headers + diff lines) in an [`SftpWriteDiff`].
fn sftp_write_diff_total_rows(diff: &SftpWriteDiff) -> usize {
    match diff {
        SftpWriteDiff::Modified(text_diff) if !text_diff.truncated => text_diff
            .hunks
            .iter()
            .map(|hunk| 1 + hunk.lines.len())
            .sum(),
        _ => 0,
    }
}

/// Whether `diff` has enough rows to offer an Expand/Collapse toggle.
pub(super) fn sftp_write_diff_is_long(diff: &SftpWriteDiff) -> bool {
    sftp_write_diff_total_rows(diff) > SFTP_DIFF_COLLAPSED_LINES
}

/// Whether `diff` already displays line-level hunks so the raw read-only well would be redundant.
pub(super) fn sftp_write_diff_replaces_raw_well(diff: &SftpWriteDiff) -> bool {
    matches!(
        diff,
        SftpWriteDiff::Modified(text_diff) if !text_diff.truncated && !text_diff.hunks.is_empty()
    )
}

/// Whether an approval preview has foldable content that justifies an Expand/Collapse toggle.
/// When a non-truncated `SftpWriteDiff::Modified` replaces the raw payload well, foldability
/// depends solely on the diff's own row count so short diffs on long files never render a no-op
/// Expand/Collapse control or extra keyboard stop (R7, R9).
pub(super) fn approval_has_long_preview(
    full_content: &str,
    sftp_write_diff: Option<&SftpWriteDiff>,
    editing: bool,
) -> bool {
    let diff_replaces_raw =
        !editing && sftp_write_diff.is_some_and(sftp_write_diff_replaces_raw_well);
    let diff_long = sftp_write_diff.is_some_and(sftp_write_diff_is_long);
    if diff_replaces_raw {
        diff_long
    } else {
        diff_long || approval_content_is_long(full_content)
    }
}

fn render_text_diff_hunks(
    prefix: &'static str,
    text_diff: &TextDiff,
    expanded: bool,
    metrics: theme::Metrics,
    locale: copy::Locale,
) -> Stateful<Div> {
    let strings = copy::ai_mention_diff_ux::ai_mention_diff_for(locale);
    let max_rows = if expanded {
        SFTP_DIFF_EXPANDED_LINES
    } else {
        SFTP_DIFF_COLLAPSED_LINES
    };
    let total_rows: usize = text_diff
        .hunks
        .iter()
        .map(|hunk| 1 + hunk.lines.len())
        .sum();
    let num_w = metrics.scale(SFTP_DIFF_LINE_NUM_WIDTH);
    let added_bg = theme::faded(theme::swatch(palette::POSITIVE), 0.14);
    let removed_bg = theme::faded(theme::swatch(palette::DANGER), 0.14);
    let hunk_bg = theme::faded(theme::swatch(palette::ACCENT), 0.10);

    let mut scroll = div()
        .id(SharedString::from(format!("{prefix}.diff.scroll")))
        .debug_selector(move || format!("{prefix}.diff.hunks"))
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .max_h(metrics.scale(SFTP_DIFF_VIEW_MAX_HEIGHT))
        .overflow_y_scroll()
        .font_family(crate::app::terminal::monospace_family())
        .text_size(metrics.caption_size());

    const SFTP_DIFF_HUNK_PAD_Y: f32 = 2.0;
    const SFTP_DIFF_MARKER_WIDTH: f32 = 12.0;
    let mut shown = 0usize;
    'outer: for hunk in &text_diff.hunks {
        if shown >= max_rows {
            break;
        }
        shown += 1;
        scroll = scroll.child(
            div()
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::HALF))
                .py(px(SFTP_DIFF_HUNK_PAD_Y))
                .bg(hunk_bg)
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .debug_selector(move || format!("{prefix}.diff.hunk"))
                .child(SharedString::from(hunk.header())),
        );
        for line in &hunk.lines {
            if shown >= max_rows {
                break 'outer;
            }
            shown += 1;
            let (bg, marker, marker_color, text_color, kind_sel) = match line.kind {
                DiffLineKind::Added => (
                    Some(added_bg),
                    "+",
                    theme::swatch(palette::POSITIVE),
                    theme::swatch(palette::TEXT_PRIMARY),
                    "added",
                ),
                DiffLineKind::Removed => (
                    Some(removed_bg),
                    "-",
                    theme::swatch(palette::DANGER),
                    theme::swatch(palette::TEXT_PRIMARY),
                    "removed",
                ),
                DiffLineKind::Context => (
                    None,
                    " ",
                    theme::swatch(palette::TEXT_MUTED),
                    theme::swatch(palette::TEXT_SECONDARY),
                    "context",
                ),
            };
            let old_num = line.old_line.map_or_else(String::new, |n| n.to_string());
            let new_num = line.new_line.map_or_else(String::new, |n| n.to_string());
            let safe_text = sanitize_diff_text(&line.text, SFTP_DIFF_MAX_LINE_CHARS);
            scroll = scroll.child(
                div()
                    .flex()
                    .items_start()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .px(metrics.scale(spacing::HALF))
                    .py(px(components::HAIRLINE_WIDTH))
                    .when_some(bg, |row, color| row.bg(color))
                    .debug_selector(move || format!("{prefix}.diff.{kind_sel}"))
                    .child(
                        div()
                            .flex_none()
                            .w(num_w)
                            .text_right()
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(old_num)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(num_w)
                            .text_right()
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(new_num)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(SFTP_DIFF_MARKER_WIDTH))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(marker_color)
                            .child(marker),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_color(text_color)
                            .child(SharedString::from(safe_text)),
                    ),
            );
        }
    }

    let omitted = total_rows.saturating_sub(shown);
    if omitted > 0 {
        let template = if expanded {
            strings.diff_cap_reached
        } else {
            strings.diff_more_lines
        };
        let note = copy::fill(template, &[("count", &omitted.to_string())]);
        scroll = scroll.child(
            div()
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::HALF))
                .py(metrics.scale(spacing::HAIRLINE))
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(move || format!("{prefix}.diff.omitted"))
                .child(SharedString::from(note)),
        );
    }

    scroll
}

/// Shared structured SFTP write change-preview component rendered inside both
/// the built-in AI approval card (`src/app/view/ai.rs`) and the external MCP
/// approval banner (`src/app/view/mcp.rs`) (R7, R9).
pub(super) fn render_sftp_write_diff_preview(
    prefix: &'static str,
    diff: &SftpWriteDiff,
    expanded: bool,
    live_editing: bool,
    metrics: theme::Metrics,
    locale: copy::Locale,
) -> Div {
    let strings = copy::ai_mention_diff_ux::ai_mention_diff_for(locale);
    let heading_text = if live_editing {
        strings.diff_live_heading
    } else {
        strings.diff_heading
    };

    let mut head = div()
        .flex()
        .flex_wrap()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(metrics.scale(spacing::TIGHT))
        .child(
            div()
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(heading_text),
        );

    let mut container = div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .min_w_0()
        .gap(metrics.scale(spacing::HAIRLINE))
        .p(metrics.scale(spacing::TIGHT))
        .rounded(px(radius::MEDIUM))
        .border_1()
        .border_color(if diff.is_overwrite_warning() {
            theme::faded(theme::swatch(palette::WARNING), 0.55)
        } else {
            theme::swatch(palette::BORDER_SUBTLE)
        })
        .bg(theme::swatch(palette::CANVAS))
        .debug_selector(move || format!("{prefix}.diff"));

    match diff {
        SftpWriteDiff::Modified(text_diff) if text_diff.truncated => {
            head = head
                .child(
                    components::chip(strings.diff_truncated_badge, Tone::Warning, metrics)
                        .debug_selector(move || format!("{prefix}.diff.truncated")),
                )
                .child(
                    components::chip(format!("+{}", text_diff.added), Tone::Positive, metrics)
                        .debug_selector(move || format!("{prefix}.diff.added_count")),
                )
                .child(
                    components::chip(format!("-{}", text_diff.removed), Tone::Danger, metrics)
                        .debug_selector(move || format!("{prefix}.diff.removed_count")),
                );
            let msg = copy::fill(
                strings.diff_truncated_summary,
                &[
                    ("old_lines", &text_diff.old_lines.to_string()),
                    ("new_lines", &text_diff.new_lines.to_string()),
                    ("added", &text_diff.added.to_string()),
                    ("removed", &text_diff.removed.to_string()),
                ],
            );
            container = container.child(head).child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .child(SharedString::from(msg)),
            );
        }
        SftpWriteDiff::Modified(text_diff) if text_diff.is_empty() => {
            head = head.child(
                components::chip(strings.diff_unchanged_badge, Tone::Neutral, metrics)
                    .debug_selector(move || format!("{prefix}.diff.unchanged")),
            );
            let msg = copy::fill(
                strings.diff_unchanged_summary,
                &[("lines", &text_diff.new_lines.to_string())],
            );
            container = container.child(head).child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(SharedString::from(msg)),
            );
        }
        SftpWriteDiff::Modified(text_diff) => {
            head = head
                .child(
                    components::chip(format!("+{}", text_diff.added), Tone::Positive, metrics)
                        .debug_selector(move || format!("{prefix}.diff.added_count")),
                )
                .child(
                    components::chip(format!("-{}", text_diff.removed), Tone::Danger, metrics)
                        .debug_selector(move || format!("{prefix}.diff.removed_count")),
                );
            container = container.child(head).child(render_text_diff_hunks(
                prefix, text_diff, expanded, metrics, locale,
            ));
        }
        SftpWriteDiff::NewFile { lines, bytes } => {
            head = head.child(
                components::chip(strings.diff_new_file_badge, Tone::Positive, metrics)
                    .debug_selector(move || format!("{prefix}.diff.new_file")),
            );
            let size = format_diff_byte_size(*bytes as u64);
            let msg = copy::fill(
                strings.diff_new_file_summary,
                &[("lines", &lines.to_string()), ("size", &size)],
            );
            container = container.child(head).child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(SharedString::from(msg)),
            );
        }
        SftpWriteDiff::BinaryOrTooLarge { remote_bytes } => {
            head = head.child(
                components::chip(strings.diff_overwrite_risk_badge, Tone::Warning, metrics)
                    .debug_selector(move || format!("{prefix}.diff.binary_or_large")),
            );
            let msg = match remote_bytes {
                Some(bytes) => copy::fill(
                    strings.diff_binary_or_large_sized,
                    &[("size", &format_diff_byte_size(*bytes))],
                ),
                None => strings.diff_binary_or_large.to_owned(),
            };
            container = container.child(head).child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .child(SharedString::from(msg)),
            );
        }
        SftpWriteDiff::ReadFailed(reason) => {
            head = head.child(
                components::chip(strings.diff_overwrite_risk_badge, Tone::Warning, metrics)
                    .debug_selector(move || format!("{prefix}.diff.read_failed")),
            );
            let safe_reason = sanitize_diff_text(reason, SFTP_DIFF_MAX_REASON_CHARS);
            let msg = copy::fill(strings.diff_read_failed, &[("reason", &safe_reason)]);
            container = container.child(head).child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .child(SharedString::from(msg)),
            );
        }
    }

    container
}

/// Whether approval content is long enough to start folded in the banner.
pub(super) fn approval_content_is_long(content: &str) -> bool {
    content.lines().count() > APPROVAL_FOLD_LINES || content.chars().count() > APPROVAL_FOLD_CHARS
}

/// The head of long approval content as the folded banner shows it: at most the fold's
/// lines and characters, with an ellipsis that says more follows.
pub(super) fn folded_approval_content(content: &str) -> String {
    let head: String = content
        .lines()
        .take(APPROVAL_FOLD_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    let mut head: String = head.chars().take(APPROVAL_FOLD_CHARS).collect();
    head.push('…');
    head
}

/// The one-line description of an exposed MCP tool on the settings page.
fn mcp_tool_description(strings: &copy::McpStrings, name: &str) -> &'static str {
    match name {
        "list_hosts" => strings.tool_list_hosts,
        "list_sessions" => strings.tool_list_sessions,
        "read_terminal_output" => strings.tool_read_terminal_output,
        "read_command_blocks" => strings.tool_read_command_blocks,
        "search_notes" => strings.tool_search_notes,
        "get_note" => strings.tool_get_note,
        "list_snippets" => strings.tool_list_snippets,
        "sftp_list_dir" => strings.tool_sftp_list_dir,
        "sftp_read_file" => strings.tool_sftp_read_file,
        "insert_terminal_text" => strings.tool_insert_terminal_text,
        "execute_terminal_command" => strings.tool_execute_terminal_command,
        "create_note" => strings.tool_create_note,
        "update_note" => strings.tool_update_note,
        "append_note" => strings.tool_append_note,
        "connect_host" => strings.tool_connect_host,
        "sftp_write_file" => strings.tool_sftp_write_file,
        "sftp_upload_file" => strings.tool_sftp_upload_file,
        "sftp_download_file" => strings.tool_sftp_download_file,
        "sftp_delete_path" => strings.tool_sftp_delete_path,
        "sftp_rename_path" => strings.tool_sftp_rename_path,
        _ => "",
    }
}

/// Localized label for one [`ApprovalOperation`] shown in banners and notifications.
pub(super) fn mcp_operation_label(
    strings: &copy::McpStrings,
    op: &ApprovalOperation,
) -> &'static str {
    match op {
        ApprovalOperation::InsertTerminalText { .. } => strings.op_insert_terminal,
        ApprovalOperation::ExecuteTerminalCommand { .. } => strings.op_execute_terminal,
        ApprovalOperation::CreateNote { .. } => strings.op_create_note,
        ApprovalOperation::UpdateNote { .. } => strings.op_update_note,
        ApprovalOperation::AppendNote { .. } => strings.op_append_note,
        ApprovalOperation::ConnectHost { .. } => strings.op_connect_host,
        ApprovalOperation::SftpWriteFile { .. } => strings.op_sftp_write_file,
        ApprovalOperation::SftpUploadFile { .. } => strings.op_sftp_upload_file,
        ApprovalOperation::SftpDownloadFile { .. } => strings.op_sftp_download_file,
        ApprovalOperation::SftpDeletePath { .. } => strings.op_sftp_delete_path,
        ApprovalOperation::SftpRenamePath { .. } => strings.op_sftp_rename_path,
    }
}

/// Whether an [`ApprovalOperation`] supports inline payload editing before approval (R8).
const fn approval_operation_is_editable(op: &ApprovalOperation) -> bool {
    matches!(
        op,
        ApprovalOperation::InsertTerminalText { .. }
            | ApprovalOperation::ExecuteTerminalCommand { .. }
            | ApprovalOperation::CreateNote { .. }
            | ApprovalOperation::UpdateNote { .. }
            | ApprovalOperation::AppendNote { .. }
            | ApprovalOperation::SftpWriteFile { .. }
    )
}

/// Builds an [`EditedApprovalPayload`] from inline editor text when the text differs
/// from `op.full_content()`.
fn build_edited_payload(
    op: &ApprovalOperation,
    edited_text: &str,
) -> Option<EditedApprovalPayload> {
    if edited_text == op.full_content() {
        return None;
    }
    match op {
        ApprovalOperation::InsertTerminalText { .. } => Some(EditedApprovalPayload::TerminalText {
            text: edited_text.to_owned(),
        }),
        ApprovalOperation::ExecuteTerminalCommand { .. } => {
            Some(EditedApprovalPayload::TerminalCommand {
                command: edited_text.to_owned(),
            })
        }
        ApprovalOperation::CreateNote { title, tags, .. } => {
            Some(EditedApprovalPayload::CreateNote {
                title: title.clone(),
                tags: tags.clone(),
                body: edited_text.to_owned(),
            })
        }
        ApprovalOperation::UpdateNote { title, tags, .. } => {
            Some(EditedApprovalPayload::UpdateNote {
                title: title.clone(),
                tags: tags.clone(),
                body: edited_text.to_owned(),
            })
        }
        ApprovalOperation::AppendNote { .. } => Some(EditedApprovalPayload::AppendNote {
            addition: edited_text.to_owned(),
        }),
        ApprovalOperation::SftpWriteFile { .. } => Some(EditedApprovalPayload::SftpWriteFile {
            content: edited_text.to_owned(),
        }),
        ApprovalOperation::ConnectHost { .. }
        | ApprovalOperation::SftpUploadFile { .. }
        | ApprovalOperation::SftpDownloadFile { .. }
        | ApprovalOperation::SftpDeletePath { .. }
        | ApprovalOperation::SftpRenamePath { .. } => None,
    }
}

/// Localized explanation for one deterministic [`ApprovalRiskReason`].
pub(super) fn mcp_risk_reason_label(
    strings: &copy::McpStrings,
    reason: ApprovalRiskReason,
) -> &'static str {
    match reason {
        ApprovalRiskReason::PrivilegeEscalation => strings.risk_privilege_escalation,
        ApprovalRiskReason::DestructiveFilesystem => strings.risk_destructive_filesystem,
        ApprovalRiskReason::SystemPowerControl => strings.risk_system_power_control,
        ApprovalRiskReason::ServiceOrProcessDisruption => {
            strings.risk_service_or_process_disruption
        }
        ApprovalRiskReason::RemotePipeToShell => strings.risk_remote_pipe_to_shell,
        ApprovalRiskReason::DestructiveSql => strings.risk_destructive_sql,
        ApprovalRiskReason::MultilineScript => strings.risk_multiline_script,
        ApprovalRiskReason::RecursivePermissionChange => strings.risk_recursive_permission_change,
        ApprovalRiskReason::FirewallOrScheduleDisruption => {
            strings.risk_firewall_or_schedule_disruption
        }
        ApprovalRiskReason::DestructiveVcsOrInfra => strings.risk_destructive_vcs_or_infra,
        ApprovalRiskReason::UnconditionalSqlDelete => strings.risk_unconditional_sql_delete,
        ApprovalRiskReason::RawDeviceOrEtcWrite => strings.risk_raw_device_or_etc_write,
        ApprovalRiskReason::ControlCharacters => strings.risk_control_characters,
        ApprovalRiskReason::AlternateScreenTui => strings.risk_alternate_screen_tui,
    }
}

/// Parameters that change the scope of an operation beyond its editable body.
pub(super) fn approval_scope_detail(
    op: &ApprovalOperation,
    words: &copy::tool_policy_ux::ToolPolicyStrings,
    strings: &copy::McpStrings,
) -> Option<String> {
    let labels = |tags: &[String]| {
        if tags.is_empty() {
            words.approval_clear_tags.to_owned()
        } else {
            copy::fill(words.approval_new_tags, &[("tags", &tags.join(", "))])
        }
    };
    match op {
        ApprovalOperation::UpdateNote { title, tags, .. } => {
            let title = copy::fill(words.approval_new_title, &[("title", title)]);
            Some(format!("{title}\n{}", labels(tags)))
        }
        ApprovalOperation::CreateNote { tags, .. } if !tags.is_empty() => {
            Some(format!("{} · {}", strings.approval_tags, tags.join(", ")))
        }
        ApprovalOperation::SftpDeletePath { recursive, .. } => Some(
            if *recursive {
                words.approval_recursive
            } else {
                words.approval_nonrecursive
            }
            .to_owned(),
        ),
        _ => None,
    }
}

/// Localized outcome badge label and tone for one [`McpAuditOutcome`].
fn mcp_audit_outcome_style(
    strings: &copy::McpStrings,
    words: &copy::tool_policy_ux::ToolPolicyStrings,
    outcome: McpAuditOutcome,
) -> (&'static str, Tone) {
    match outcome {
        McpAuditOutcome::Submitted => (words.submitted, Tone::Info),
        McpAuditOutcome::PolicySubmitted => (words.policy_submitted, Tone::Info),
        McpAuditOutcome::CommandTimedOut => (words.command_timed_out, Tone::Warning),
        McpAuditOutcome::CommandWaitCancelled => (words.command_wait_cancelled, Tone::Warning),
        McpAuditOutcome::CommandUnknown => (words.command_unknown, Tone::Warning),
        McpAuditOutcome::CommandSucceeded => (words.command_succeeded, Tone::Positive),
        McpAuditOutcome::PolicyCommandSucceeded => (words.policy_command_succeeded, Tone::Positive),
        McpAuditOutcome::ReadAllowed => (strings.audit_outcome_read, Tone::Neutral),
        McpAuditOutcome::Approved => (strings.audit_outcome_approved, Tone::Positive),
        McpAuditOutcome::Denied => (strings.audit_outcome_denied, Tone::Warning),
        McpAuditOutcome::Cancelled => (strings.audit_outcome_cancelled, Tone::Warning),
        McpAuditOutcome::TimedOut => (strings.audit_outcome_timed_out, Tone::Warning),
        McpAuditOutcome::Failed => (strings.audit_outcome_failed, Tone::Danger),
        McpAuditOutcome::PolicyApproved => (strings.audit_outcome_policy_approved, Tone::Info),
    }
}

/// Maps a secret-redacted [`McpProbeError`] to localized user copy.
fn mcp_probe_error_message(strings: &copy::McpStrings, error: &McpProbeError) -> String {
    match error {
        McpProbeError::Unauthorized => strings.test_endpoint_unauthorized.to_owned(),
        McpProbeError::Forbidden => strings.test_endpoint_forbidden.to_owned(),
        McpProbeError::TimedOut { timeout_ms } => copy::fill(
            strings.test_endpoint_timeout,
            &[("ms", &timeout_ms.to_string())],
        ),
        other => copy::fill(
            strings.test_endpoint_failed,
            &[("reason", &other.to_string())],
        ),
    }
}

/// Collects every leaf pane in a tab tree in left-to-right / top-to-bottom order.
fn collect_tab_leaves<'a>(node: &'a Node, out: &mut Vec<&'a Leaf>) {
    match node {
        Node::Leaf(leaf) => out.push(leaf),
        Node::Split { first, second, .. } => {
            collect_tab_leaves(first, out);
            collect_tab_leaves(second, out);
        }
    }
}

/// Parses a UUID-formatted [`SessionId`].
fn parse_session_id(raw: &str) -> Option<SessionId> {
    Uuid::parse_str(raw.trim()).ok().map(SessionId::from_uuid)
}

/// Parses a UUID-formatted [`NoteId`].
fn parse_note_id(raw: &str) -> Option<NoteId> {
    Uuid::parse_str(raw.trim()).ok().map(NoteId::from_uuid)
}

/// Parses a UUID-formatted [`HostId`].
fn parse_host_id(raw: &str) -> Option<HostId> {
    Uuid::parse_str(raw.trim()).ok().map(HostId::from_uuid)
}

/// A rejected write may be temporary (queue pressure or a file transfer).
fn input_refused() -> McpBackendError {
    McpBackendError::Internal {
        reason: "The terminal did not accept the input. Check its connection and input queue."
            .to_owned(),
    }
}

/// The same short reference is shown before, during and after execution.
fn command_reference(id: Uuid) -> String {
    format!("#{}", &id.simple().to_string()[..8])
}

/// Whether what the clipboard reads back is exactly what was written. Line endings are
/// compared loosely, because some platforms store text with CRLF.
fn clipboard_holds(expected: &str, read_back: Option<&str>) -> bool {
    read_back.is_some_and(|read| read.replace("\r\n", "\n") == expected.replace("\r\n", "\n"))
}

/// Returns `(binary_path, is_ephemeral_appimage_mount)` for `shellune mcp-stdio` snippets.
///
/// Prefers `$APPIMAGE` on Linux when set so AppImage users receive their stable
/// `.AppImage` path instead of a temporary `/tmp/.mount_*` FUSE mount (R9).
fn current_binary_info() -> (&'static str, bool) {
    static BINARY_INFO: std::sync::OnceLock<(String, bool)> = std::sync::OnceLock::new();
    let (path, is_ephemeral) = BINARY_INFO.get_or_init(|| {
        let appimage = std::env::var("APPIMAGE").ok();
        let current_exe = std::env::current_exe()
            .ok()
            .and_then(|path| path.to_str().map(str::to_owned));
        resolve_stdio_binary_path(appimage.as_deref(), current_exe.as_deref())
    });
    (path.as_str(), *is_ephemeral)
}

/// Returns the best-effort executable path for `shellune mcp-stdio` client config snippets.
fn current_binary_path() -> &'static str {
    current_binary_info().0
}

/// Keep approval acknowledgement separate from the later shell outcome.
/// Automatically approved submissions stay in the activity log without interrupting typing.
fn notify_mcp_command_outcome(
    event: &McpAuditEvent,
    data_root: &std::path::Path,
    fallback: &gpui::WeakEntity<ShelluneView>,
    app: &mut gpui::App,
) {
    if event.tool_name != "execute_terminal_command"
        || !matches!(
            event.outcome,
            McpAuditOutcome::Submitted
                | McpAuditOutcome::CommandSucceeded
                | McpAuditOutcome::PolicyCommandSucceeded
                | McpAuditOutcome::Cancelled
                | McpAuditOutcome::Failed
                | McpAuditOutcome::CommandUnknown
                | McpAuditOutcome::CommandTimedOut
                | McpAuditOutcome::CommandWaitCancelled
        )
    {
        return;
    }
    let show = |view: &mut ShelluneView, cx: &mut Context<ShelluneView>| {
        let locale = view.workspace.locale();
        let (label, tone) = mcp_audit_outcome_style(
            copy::mcp_for(locale),
            copy::tool_policy_ux::tool_policy_for(locale),
            event.outcome,
        );
        let title = format!(
            "{} · {label} · {}",
            command_reference(event.id),
            event.caller
        );
        view.toast(tone, title, event.target_summary.clone(), cx);
    };
    if let Some(window) =
        AppHub::approval_target_window(data_root, app).and_then(|id| AppHub::handle_of(id, app))
    {
        let _ = window.update(app, |view, _, cx| show(view, cx));
    } else {
        let _ = fallback.update(app, show);
    }
}

/// Notifies every open window for `data_root` that is currently viewing MCP Settings
/// or has the topbar MCP status popover open.
fn notify_mcp_ui_windows(
    data_root: &std::path::Path,
    fallback: &gpui::WeakEntity<ShelluneView>,
    app: &mut gpui::App,
) {
    let windows = AppHub::windows_for_root(data_root, app);
    if !windows.is_empty() {
        for (_, handle, _) in windows {
            let _ = handle.update(app, |view, _window, cx| {
                if view.mcp.status_popover_open
                    || (view.workspace.destination() == crate::app::nav::Destination::Settings
                        && view
                            .settings_nav
                            .shows_item(super::settings::Item::McpServer))
                {
                    cx.notify();
                }
            });
        }
    } else {
        let _ = fallback.update(app, |view, cx| {
            if view.mcp.status_popover_open
                || (view.workspace.destination() == crate::app::nav::Destination::Settings
                    && view
                        .settings_nav
                        .shows_item(super::settings::Item::McpServer))
            {
                cx.notify();
            }
        });
    }
}

/// Enqueues a pending MCP approval into the process-singleton [`SharedMcpState`],
/// sends an OS desktop notification when Shellune is unfocused, starts the App-level
/// countdown ticker, schedules timeout cleanup, and notifies all open windows for
/// `data_root` so the active window displays the approval banner (R5, R8).
fn enqueue_shared_approval(
    shared: &Rc<std::cell::RefCell<crate::app::hub::SharedMcpState>>,
    data_root: &std::path::Path,
    pending: shellune_mcp::PendingApproval,
    now: std::time::Instant,
    prune_after: Duration,
    fallback: &gpui::WeakEntity<ShelluneView>,
    cx: &mut gpui::App,
) {
    let notify_caller = pending.request().caller.display_label();
    let notify_op = pending.request().operation.clone();
    let notify_target = pending.request().operation.target_label();
    {
        let mut state = shared.borrow_mut();
        state.prune_cancelled_approvals();
        state.approval_received.insert(pending.request_id(), now);
        state.pending_approvals.push_back(pending);
        if state.approval_ticker.is_none() {
            let shared_tick = Rc::clone(shared);
            let root_tick = data_root.to_path_buf();
            let fallback_tick = fallback.clone();
            state.approval_ticker = Some(cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(APPROVAL_TICK).await;
                    let waiting = cx.update(|app| {
                        let waiting = {
                            let mut state = shared_tick.borrow_mut();
                            state.prune_cancelled_approvals();
                            !state.pending_approvals.is_empty()
                        };
                        if let Some(target_id) = AppHub::approval_target_window(&root_tick, app)
                            && let Some(handle) = AppHub::handle_of(target_id, app)
                        {
                            let _ = handle.update(app, |view, _window, cx| {
                                view.mcp_prune_and_report(cx);
                                cx.notify();
                            });
                        } else {
                            let _ = fallback_tick.update(app, |view, cx| {
                                view.mcp_prune_and_report(cx);
                                cx.notify();
                            });
                        }
                        waiting
                    });
                    if !matches!(waiting, Ok(true)) {
                        let _ = cx.update(|_| {
                            shared_tick.borrow_mut().approval_ticker = None;
                        });
                        break;
                    }
                }
            }));
        }
    }
    // Send an OS desktop notification when no Shellune window for this data root is focused (R8).
    // Defer so we never call `WindowHandle::read_with` while a window is already on the GPUI stack.
    let notify_root = data_root.to_path_buf();
    let notify_fallback = fallback.clone();
    cx.defer(move |cx| {
        let windows = AppHub::windows_for_root(&notify_root, cx);
        let any_active = windows.iter().any(|(_, handle, _)| {
            handle
                .read_with(cx, |view, _| view.window_active)
                .unwrap_or(false)
        });
        if any_active {
            return;
        }
        if let Some(target_id) = AppHub::approval_target_window(&notify_root, cx)
            && let Some(handle) = AppHub::handle_of(target_id, cx)
        {
            let _ = handle.update(cx, |view, _window, cx| {
                view.mcp_notify_pending_approval(&notify_caller, &notify_op, &notify_target, cx);
            });
        } else {
            let _ = notify_fallback.update(cx, |view, cx| {
                if !view.window_active {
                    view.mcp_notify_pending_approval(
                        &notify_caller,
                        &notify_op,
                        &notify_target,
                        cx,
                    );
                }
            });
        }
    });
    if AppHub::window_count_for_root(data_root, cx) > 0 {
        AppHub::notify_all_for_root(data_root, cx);
    } else {
        let _ = fallback.update(cx, |_view, cx| cx.notify());
    }
    let shared_prune = Rc::clone(shared);
    let root_prune = data_root.to_path_buf();
    let fallback_prune = fallback.clone();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(prune_after).await;
        let _ = cx.update(|app| {
            let pruned = shared_prune.borrow_mut().prune_cancelled_approvals();
            if pruned {
                if let Some(target_id) = AppHub::approval_target_window(&root_prune, app)
                    && let Some(handle) = AppHub::handle_of(target_id, app)
                {
                    let _ = handle.update(app, |view, _window, cx| {
                        view.mcp_prune_and_report(cx);
                        cx.notify();
                    });
                } else {
                    let _ = fallback_prune.update(app, |view, cx| {
                        view.mcp_prune_and_report(cx);
                        cx.notify();
                    });
                }
                AppHub::notify_all_for_root(&root_prune, app);
            }
        });
    })
    .detach();
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // R1 Toggle & Server Lifecycle
    // -----------------------------------------------------------------------

    /// Whether the device-local MCP Server module is enabled in `mcp.json` (R1, R7).
    #[must_use]
    pub fn mcp_enabled(&self) -> bool {
        self.mcp.settings().enabled
    }

    /// Whether the loopback `127.0.0.1` MCP Server is actively listening right now.
    #[must_use]
    pub fn mcp_running(&self) -> bool {
        self.mcp.is_running()
    }

    /// Whether this window is currently designated to render the MCP approval banner (R5).
    ///
    /// Routes to the last-active window sharing this data root so approvals follow focus
    /// across windows without duplicating the banner across sibling windows.
    #[must_use]
    pub(super) fn mcp_owns_approval_banner(&self, cx: &gpui::App) -> bool {
        let Some(own_id) = self.window_id else {
            return true;
        };
        match AppHub::approval_target_window(self.store.root(), cx) {
            Some(target) => target == own_id,
            None => true,
        }
    }

    /// Active loopback Streamable HTTP URL (`http://127.0.0.1:<port>/mcp`), if running.
    #[must_use]
    pub fn mcp_endpoint_url(&self) -> Option<String> {
        self.mcp.endpoint_url()
    }

    /// Localized `mcp.json` read-problem message, when the file on disk could not be read.
    pub(super) fn mcp_read_problem_message(&self) -> Option<String> {
        let problem = self.mcp.read_problem.as_deref()?;
        let strings = copy::mcp_for(self.workspace.locale());
        Some(copy::fill(
            strings.error_read_problem,
            &[("reason", problem)],
        ))
    }

    /// Active MCP error banner text shown on both Feature Modules and MCP Settings pages
    /// (`read_problem` takes precedence over `status_error`). Never contains any secret.
    pub(super) fn mcp_visible_error(&self) -> Option<String> {
        self.mcp_read_problem_message()
            .or_else(|| self.mcp.status_error())
    }

    /// Hydrates an existing Bearer Token from the OS keyring without starting the server
    /// or generating a new token, so stopped MCP Settings can display/manage it (R7).
    pub(super) fn mcp_hydrate_token(&mut self) {
        let mut shared = self.mcp.shared.borrow_mut();
        if shared.token.is_some() || shared.token_hydrated {
            return;
        }
        shared.token_hydrated = true;
        if let Ok(Some(stored)) = self.secrets.load_app(AppSecret::McpToken)
            && !stored.expose().trim().is_empty()
        {
            shared.token = Some(stored);
        }
    }

    /// Starts the local MCP Server during startup ONLY if `mcp.json` explicitly
    /// has `enabled: true`, the window is online, and the process-singleton server is
    /// not already running for this data root.
    ///
    /// By default (`enabled: false`), this is a complete no-op and opens zero sockets (R1, R5, R7).
    pub(super) fn mcp_start_if_enabled(&mut self, cx: &mut Context<Self>) {
        if !self.mcp.online {
            return;
        }
        self.mcp_hydrate_token();
        if let Some(msg) = self.mcp_read_problem_message() {
            self.toast(Tone::Danger, msg, None, cx);
            return;
        }
        if !self.mcp.settings().enabled || self.mcp.is_running() {
            return;
        }
        self.mcp_start_server(cx);
    }

    /// Toggles the local MCP Server module on or off (R1, R5, R7).
    ///
    /// Turning it off ALWAYS stops loopback listening immediately, disconnects active
    /// clients, cancels every pending approval prompt, and preserves `port`,
    /// `approval_timeout_secs`, and `AppSecret::McpToken` — even if persisting
    /// `mcp.json` fails.
    pub fn set_mcp_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !enabled {
            // Unconditionally stop listening and cancel pending approvals first (R1).
            self.mcp.stop_server();
            self.mcp.token_revealed = false;
            self.mcp.token_reveal_timer = None;
            let current = self.mcp.settings();
            let next = McpSettings::new(false, current.port)
                .with_approval_timeout_secs(current.approval_timeout_secs);
            self.mcp.set_settings(next.clone());
            if let Some(msg) = self.mcp_read_problem_message() {
                self.toast(Tone::Danger, msg, None, cx);
                self.broadcast_hub(HubBroadcast::McpUpdated, cx);
                cx.notify();
                return;
            }
            if let Err(error) = self.mcp.store.save(&next) {
                let strings = copy::mcp_for(self.workspace.locale());
                let msg = copy::fill(strings.error_save_failed, &[("reason", &error.to_string())]);
                self.mcp.set_status_error(Some(msg.clone()));
                self.toast(Tone::Danger, msg, None, cx);
                self.broadcast_hub(HubBroadcast::McpUpdated, cx);
                cx.notify();
                return;
            }
            self.mcp.set_settings(next);
            self.mcp.set_status_error(None);
            self.broadcast_hub(HubBroadcast::McpUpdated, cx);
            cx.notify();
            return;
        }

        if let Some(msg) = self.mcp_read_problem_message() {
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }
        let current = self.mcp.settings();
        if current.enabled && self.mcp.is_running() {
            return;
        }
        let next = McpSettings::new(true, current.port)
            .with_approval_timeout_secs(current.approval_timeout_secs);
        if let Err(error) = self.mcp.store.save(&next) {
            let strings = copy::mcp_for(self.workspace.locale());
            let msg = copy::fill(strings.error_save_failed, &[("reason", &error.to_string())]);
            self.mcp.set_status_error(Some(msg.clone()));
            self.toast(Tone::Danger, msg, None, cx);
            self.broadcast_hub(HubBroadcast::McpUpdated, cx);
            cx.notify();
            return;
        }
        self.mcp.set_settings(next);
        self.mcp.set_status_error(None);
        self.mcp_start_server(cx);
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
        cx.notify();
    }

    /// Broadcasts MCP `notifications/*/list_changed` SSE notifications to all active
    /// connected clients when the exposed tool, resource, or prompt catalog changes (R7).
    pub(super) fn mcp_notify_catalog_changed(&self, tools: bool, resources: bool, prompts: bool) {
        let shared = self.mcp.shared.borrow();
        let Some(handle) = shared.handle.as_ref() else {
            return;
        };
        if tools {
            handle.notify_tools_list_changed();
        }
        if resources {
            handle.notify_resources_list_changed();
        }
        if prompts {
            handle.notify_prompts_list_changed();
        }
    }

    /// Sends an OS desktop notification for a pending MCP approval when Shellune is
    /// unfocused; clicking the notification activates the window and focuses the
    /// approval banner (R8). Never includes secrets or raw multi-line payloads.
    fn mcp_notify_pending_approval(
        &self,
        caller: &str,
        operation: &ApprovalOperation,
        target: &str,
        cx: &mut Context<Self>,
    ) {
        let strings = copy::mcp_for(self.workspace.locale());
        let op_label = mcp_operation_label(strings, operation);
        let notice = SystemNotice {
            title: strings.approval_desktop_notify_title.to_owned(),
            body: copy::fill(
                strings.approval_desktop_notify_body,
                &[
                    ("caller", caller),
                    ("operation", op_label),
                    ("target", target),
                ],
            ),
        };
        let notifier = self.notifier.clone();
        let (clicked_tx, clicked_rx) = oneshot::channel::<()>();
        let on_click: crate::app::notify::OnClick = Box::new(move || {
            let _ = clicked_tx.send(());
        });
        let shown = cx
            .background_executor()
            .spawn(async move { notifier.show(&notice, on_click) });
        let window_handle = self.window_handle;
        let window_id = self.window_id;
        cx.spawn(async move |this, cx| {
            if shown.await.is_err() {
                return;
            }
            if clicked_rx.await.is_err() {
                return;
            }
            if let Some(handle) = window_handle {
                let _ = cx.update_window(handle, |_view, window, app| {
                    window.deminiaturize_window();
                    window.activate_window();
                    if let Some(wid) = window_id {
                        AppHub::note_window_active(wid, app);
                    }
                    let _ = this.update(app, |view, cx| {
                        view.mcp_focus_banner(window, cx);
                    });
                });
            }
        })
        .detach();
    }

    /// Cancels any queued `create_note` / `append_note` approval prompts when the
    /// Runbook Notes module is turned off (R1, R8).
    pub(super) fn mcp_cancel_note_approvals(&mut self) {
        {
            let mut shared = self.mcp.shared.borrow_mut();
            let mut remaining =
                std::collections::VecDeque::with_capacity(shared.pending_approvals.len());
            while let Some(pending) = shared.pending_approvals.pop_front() {
                match pending.request().operation {
                    ApprovalOperation::CreateNote { .. }
                    | ApprovalOperation::UpdateNote { .. }
                    | ApprovalOperation::AppendNote { .. } => {
                        let request_id = pending.request_id();
                        let _ = pending.deny(Some(
                            "Runbook notes were disabled in Shellune settings".to_owned(),
                        ));
                        shared.remember_settled(request_id);
                    }
                    _ => remaining.push_back(pending),
                }
            }
            shared.pending_approvals = remaining;
        }
        self.mcp.forget_settled_approvals();
    }

    /// Ensures a device-local Bearer Token exists in memory and `AppSecret::McpToken`.
    fn mcp_ensure_token(&mut self) -> Result<SecretString, String> {
        if let Some(existing) = self.mcp.token()
            && !existing.expose().trim().is_empty()
        {
            return Ok(existing);
        }
        match self.secrets.load_app(AppSecret::McpToken) {
            Ok(Some(stored)) if !stored.expose().trim().is_empty() => {
                self.mcp.set_token(Some(stored.clone()));
                self.mcp.set_token_warning(None);
                return Ok(stored);
            }
            Ok(_) => {}
            Err(error) => {
                let strings = copy::mcp_for(self.workspace.locale());
                self.mcp.set_token_warning(Some(copy::fill(
                    strings.warning_keyring_ephemeral,
                    &[("reason", &error.to_string())],
                )));
            }
        }

        let fresh = generate_token().map_err(|error| error.to_string())?;
        match self.secrets.save_app(AppSecret::McpToken, &fresh) {
            Ok(()) => {
                self.mcp.set_token_warning(None);
            }
            Err(error) => {
                let strings = copy::mcp_for(self.workspace.locale());
                self.mcp.set_token_warning(Some(copy::fill(
                    strings.warning_keyring_ephemeral,
                    &[("reason", &error.to_string())],
                )));
            }
        }
        self.mcp.set_token(Some(fresh.clone()));
        Ok(fresh)
    }

    /// Binds `127.0.0.1:<port>` via [`McpServer::start_owned`] and attaches App-level
    /// process-singleton GPUI backend, approval, and audit tasks hosted by [`AppHub`] (R5).
    fn mcp_start_server(&mut self, cx: &mut Context<Self>) {
        self.mcp.stop_server();
        self.mcp.set_status_error(None);

        let token = match self.mcp_ensure_token() {
            Ok(token) => token,
            Err(reason) => {
                let strings = copy::mcp_for(self.workspace.locale());
                let msg = copy::fill(strings.error_bind_failed, &[("reason", &reason)]);
                self.mcp.set_status_error(Some(msg.clone()));
                self.toast(Tone::Danger, msg, None, cx);
                cx.notify();
                return;
            }
        };

        let queue = McpAsyncQueue::new();
        let backend = Arc::new(GpuiMcpBackend::new(Arc::clone(&queue)));
        let (approval_gate, mut approval_rx) = approval_channel();
        let audit_queue = McpAsyncQueue::new();
        let audit_tx = Arc::clone(&audit_queue);
        let audit_observer: McpAuditObserver = Arc::new(move |event: McpAuditEvent| {
            let _ = audit_tx.push(event);
        });
        let port = self.mcp.settings().port;
        // The server consults the tool policy before every prompt; later changes
        // reach it through this shared handle (R4).
        let config = McpServerConfig::localhost(port)
            .with_approval_timeout(self.mcp.approval_timeout)
            .with_tool_policy(shellune_mcp::McpToolPolicy::new(self.tool_policy()))
            .with_audit_observer(audit_observer);

        match McpServer::start_owned(config, token, backend, Arc::new(approval_gate)) {
            Ok(handle) => {
                let data_root = self.store.root().to_path_buf();
                let backend_queue = Arc::clone(&queue);
                let backend_root = data_root.clone();
                let fallback_view = cx.entity().downgrade();
                let backend_task = cx.spawn(async move |_this, cx| {
                    while let Some(queued) = backend_queue.next().await {
                        let Some(call) = queued.into_active_call() else {
                            continue;
                        };
                        let handled = cx
                            .update(|app| {
                                if AppHub::window_count_for_root(&backend_root, app) > 0 {
                                    AppHub::dispatch_mcp_backend_call(&backend_root, call, app);
                                    None
                                } else {
                                    Some(call)
                                }
                            })
                            .ok()
                            .flatten();
                        if let Some(call) = handled {
                            let ok = fallback_view.update(cx, |view, cx| {
                                view.handle_mcp_backend_call(call, cx);
                            });
                            if ok.is_err() {
                                break;
                            }
                        }
                    }
                });

                let initial_approval_timeout = self.mcp.approval_timeout;
                let approval_root = data_root.clone();
                let approval_shared = Rc::clone(&self.mcp.shared);
                let approval_fallback = cx.entity().downgrade();
                let approval_task = cx.spawn(async move |_this, cx| {
                    while let Some(pending) = approval_rx.recv().await {
                        let req_timeout_secs = pending.request().timeout_secs;
                        let effective_timeout = if initial_approval_timeout < Duration::from_secs(1)
                            && req_timeout_secs == 1
                        {
                            initial_approval_timeout
                        } else {
                            Duration::from_secs(req_timeout_secs)
                        };
                        let prune_after = effective_timeout.saturating_add(APPROVAL_PRUNE_GRACE);
                        let now = cx.background_executor().now();
                        let _ = cx.update(|app| {
                            enqueue_shared_approval(
                                &approval_shared,
                                &approval_root,
                                pending,
                                now,
                                prune_after,
                                &approval_fallback,
                                app,
                            );
                        });
                    }
                });

                let audit_rx = Arc::clone(&audit_queue);
                let audit_root = data_root.clone();
                let audit_shared = Rc::clone(&self.mcp.shared);
                let audit_store = self.mcp.audit_store.clone();
                let audit_fallback = cx.entity().downgrade();
                let audit_task = cx.spawn(async move |_this, cx| {
                    while let Some(event) = audit_rx.next().await {
                        let record = audit_event_to_record(&event);
                        let skip_disk_write = cx
                            .update(|app| {
                                notify_mcp_command_outcome(
                                    &event,
                                    &audit_root,
                                    &audit_fallback,
                                    app,
                                );
                                let mut shared = audit_shared.borrow_mut();
                                shared.push_audit_event(event);
                                let skip = shared.audit_read_problem.is_some();
                                drop(shared);
                                notify_mcp_ui_windows(&audit_root, &audit_fallback, app);
                                skip
                            })
                            .unwrap_or(true);
                        if skip_disk_write {
                            // Never overwrite a corrupt or newer-version `mcp_audit.json` (R10).
                            continue;
                        }
                        // Serialize disk appends in FIFO order on the background executor so burst
                        // tool calls cannot reorder or race, and surface any failure as a
                        // non-blocking warning without interrupting MCP server operation (R9).
                        let store_for_write = audit_store.clone();
                        let write_res = cx
                            .background_executor()
                            .spawn(async move { store_for_write.append(record) })
                            .await;
                        let _ = cx.update(|app| {
                            let next_warning = write_res.err().map(|error| error.to_string());
                            let changed = {
                                let mut shared = audit_shared.borrow_mut();
                                if shared.audit_write_warning != next_warning {
                                    shared.audit_write_warning = next_warning;
                                    true
                                } else {
                                    false
                                }
                            };
                            if changed {
                                notify_mcp_ui_windows(&audit_root, &audit_fallback, app);
                            }
                        });
                    }
                });

                let clients_root = data_root;
                let clients_shared = Rc::clone(&self.mcp.shared);
                let clients_fallback = cx.entity().downgrade();
                let clients_refresh_task = cx.spawn(async move |_this, cx| {
                    let mut last_snapshot: Vec<(String, u64, u64)> = Vec::new();
                    loop {
                        cx.background_executor()
                            .timer(CLIENTS_REFRESH_INTERVAL)
                            .await;
                        let keep_running = cx.update(|app| {
                            let (running, snapshot) = {
                                let shared = clients_shared.borrow();
                                if !shared.is_running() {
                                    (false, Vec::new())
                                } else {
                                    let snap = shared
                                        .active_sessions()
                                        .into_iter()
                                        .map(|s| (s.session_id, s.created_unix, s.last_active_unix))
                                        .collect();
                                    (true, snap)
                                }
                            };
                            if !running {
                                return false;
                            }
                            if snapshot != last_snapshot {
                                last_snapshot = snapshot;
                                notify_mcp_ui_windows(&clients_root, &clients_fallback, app);
                            }
                            true
                        });
                        if !matches!(keep_running, Ok(true)) {
                            break;
                        }
                    }
                });

                let mut shared = self.mcp.shared.borrow_mut();
                shared.handle = Some(handle);
                shared.backend_queue = Some(queue);
                shared.backend_task = Some(backend_task);
                shared.approval_task = Some(approval_task);
                shared.audit_queue = Some(audit_queue);
                shared.audit_task = Some(audit_task);
                shared.clients_refresh_task = Some(clients_refresh_task);
            }
            Err(error) => {
                queue.close();
                audit_queue.close();
                let strings = copy::mcp_for(self.workspace.locale());
                let msg = match error {
                    McpServerError::PortInUse { port } => {
                        copy::fill(strings.error_port_in_use, &[("port", &port.to_string())])
                    }
                    other => {
                        copy::fill(strings.error_bind_failed, &[("reason", &other.to_string())])
                    }
                };
                self.mcp.set_status_error(Some(msg.clone()));
                self.toast(Tone::Danger, msg, None, cx);
            }
        }
        cx.notify();
    }

    /// Queues one approval prompt from the MCP server: notes when it arrived, starts the
    /// one-second countdown beat, and schedules cleanup once the server's timeout passes
    /// so a timed-out banner disappears without further interaction. Never moves focus.
    #[cfg(any(test, feature = "ui-capture"))]
    fn mcp_enqueue_approval(
        &mut self,
        pending: shellune_mcp::PendingApproval,
        prune_after: Duration,
        cx: &mut Context<Self>,
    ) {
        let now = cx.background_executor().now();
        let data_root = self.store.root().to_path_buf();
        let shared = Rc::clone(&self.mcp.shared);
        let fallback = cx.entity().downgrade();
        enqueue_shared_approval(
            &shared,
            &data_root,
            pending,
            now,
            prune_after,
            &fallback,
            cx,
        );
        self.mcp_prune_and_report(cx);
        cx.notify();
    }

    /// Drafts are local to one request, even when the shared queue advances
    /// because a different window answered or the client cancelled.
    fn clear_stale_rejection_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.mcp.approval_deny_reason_open
            && self.mcp.displayed_approval_id() != Some(id)
        {
            self.mcp.approval_deny_reason_open = None;
            self.mcp
                .approval_deny_reason_field
                .update(cx, |field, cx| field.set_text("", cx));
            self.mcp.deny_menu.close();
        }
    }

    /// Drops approvals whose waiting call already ended and says so once, in one toast,
    /// for all the requests that ended since the last time. Returns whether any went.
    fn mcp_prune_and_report(&mut self, cx: &mut Context<Self>) -> bool {
        let pruned = self.mcp.prune_cancelled_approvals();
        self.clear_stale_rejection_draft(cx);
        let expired = {
            let mut shared = self.mcp.shared.borrow_mut();
            let count = shared.expired_unreported;
            shared.expired_unreported = 0;
            count
        };
        if expired > 0 {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.toast_approval_ended, None, cx);
        }
        pruned
    }

    /// Seconds left before the server rejects `request_id` on its own, counted from when
    /// the prompt reached the hub.
    fn mcp_approval_seconds_left(
        &self,
        request_id: Uuid,
        timeout_secs: u64,
        cx: &Context<Self>,
    ) -> u64 {
        let elapsed = self
            .mcp
            .shared
            .borrow()
            .approval_received
            .get(&request_id)
            .map(|received| {
                cx.background_executor()
                    .now()
                    .saturating_duration_since(*received)
                    .as_secs()
            })
            .unwrap_or(0);
        timeout_secs.saturating_sub(elapsed)
    }

    // -----------------------------------------------------------------------
    // Port, Token Rotation & One-Click Client Config Copy (R7)
    // -----------------------------------------------------------------------

    /// Relabels the MCP input field placeholders on locale change.
    pub(super) fn relabel_mcp_fields(&self, cx: &mut Context<Self>) {
        let strings = copy::mcp_for(self.workspace.locale());
        self.mcp
            .port_field
            .update(cx, |f, cx| f.set_placeholder(strings.port_placeholder, cx));
        self.mcp.timeout_field.update(cx, |f, cx| {
            f.set_placeholder(strings.timeout_placeholder, cx)
        });
        self.mcp.audit_filter_field.update(cx, |f, cx| {
            f.set_placeholder(strings.audit_filter_placeholder, cx)
        });
        self.mcp.approval_deny_reason_field.update(cx, |f, cx| {
            f.set_placeholder(strings.approval_deny_reason_placeholder, cx)
        });
    }

    /// Applies the port typed into the MCP Settings port field.
    pub fn mcp_apply_port(&mut self, cx: &mut Context<Self>) {
        if let Some(msg) = self.mcp_read_problem_message() {
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }
        let raw = self.mcp.port_field.read(cx).text().trim().to_owned();
        let parsed = if raw.is_empty() {
            Ok(0u16)
        } else {
            raw.parse::<u16>()
        };
        let Ok(port) = parsed else {
            let strings = copy::mcp_for(self.workspace.locale());
            let msg = strings.port_invalid.to_owned();
            self.mcp.set_status_error(Some(msg.clone()));
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        };
        self.mcp_set_port(port, cx);
    }

    /// Switches the loopback port to `0` (automatic free port selection) and restarts if enabled.
    pub fn mcp_use_auto_port(&mut self, cx: &mut Context<Self>) {
        self.mcp.port_field.update(cx, |f, cx| f.set_text("0", cx));
        self.mcp_set_port(0, cx);
    }

    /// Persists `port` to device-local `mcp.json` and restarts the loopback listener if enabled.
    pub fn mcp_set_port(&mut self, port: u16, cx: &mut Context<Self>) {
        if !self.mcp_store_port(port, cx) {
            return;
        }
        if self.mcp.settings().enabled {
            self.mcp_start_server(cx);
        } else {
            cx.notify();
        }
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
    }

    /// Saves `port` to device-local `mcp.json` and shows it in the port field, without
    /// touching the listener. Returns whether it was saved; a failure says why.
    fn mcp_store_port(&mut self, port: u16, cx: &mut Context<Self>) -> bool {
        if let Some(msg) = self.mcp_read_problem_message() {
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return false;
        }
        let current = self.mcp.settings();
        let next = McpSettings::new(current.enabled, port)
            .with_approval_timeout_secs(current.approval_timeout_secs);
        if let Err(error) = self.mcp.store.save(&next) {
            let strings = copy::mcp_for(self.workspace.locale());
            let msg = copy::fill(strings.error_save_failed, &[("reason", &error.to_string())]);
            self.mcp.set_status_error(Some(msg.clone()));
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return false;
        }
        self.mcp.set_settings(next);
        self.mcp.set_status_error(None);
        let text = port.to_string();
        self.mcp
            .port_field
            .update(cx, |f, cx| f.set_text(&text, cx));
        true
    }

    /// Parses the approval timeout field (`15..=600` seconds; empty means default 120s).
    fn mcp_timeout_field_value(&self, cx: &gpui::App) -> Option<u64> {
        let raw = self.mcp.timeout_field.read(cx).text().trim().to_owned();
        if raw.is_empty() {
            return Some(DEFAULT_MCP_APPROVAL_TIMEOUT_SECS);
        }
        let parsed = raw.parse::<u64>().ok()?;
        (MIN_MCP_APPROVAL_TIMEOUT_SECS..=MAX_MCP_APPROVAL_TIMEOUT_SECS)
            .contains(&parsed)
            .then_some(parsed)
    }

    /// Marks the approval timeout field invalid when outside `15..=600`.
    pub(super) fn mcp_timeout_field_changed(&mut self, cx: &mut Context<Self>) {
        let invalid = self.mcp_timeout_field_value(cx).is_none();
        self.mcp
            .timeout_field
            .update(cx, |field, cx| field.set_invalid(invalid, cx));
        cx.notify();
    }

    /// Whether "Apply timeout" can be pressed (valid and differs from current saved value).
    fn mcp_timeout_apply_enabled(&self, cx: &gpui::App) -> bool {
        self.mcp_timeout_field_value(cx)
            .is_some_and(|secs| secs != self.mcp.settings().effective_approval_timeout_secs())
    }

    /// Applies the typed approval timeout (`15..=600` seconds) live and persists `mcp.json` (R8, R9).
    pub fn mcp_apply_timeout(&mut self, cx: &mut Context<Self>) {
        if let Some(msg) = self.mcp_read_problem_message() {
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }
        let Some(secs) = self.mcp_timeout_field_value(cx) else {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Danger, strings.timeout_invalid, None, cx);
            cx.notify();
            return;
        };
        let persisted = (secs != DEFAULT_MCP_APPROVAL_TIMEOUT_SECS).then_some(secs);
        self.mcp_set_approval_timeout(persisted, cx);
    }

    /// Resets the approval timeout to the 120-second default.
    pub fn mcp_reset_timeout(&mut self, cx: &mut Context<Self>) {
        self.mcp_set_approval_timeout(None, cx);
    }

    /// Persists `approval_timeout_secs` to `mcp.json` and updates the live MCP server
    /// timeout without restarting the listener (R8, R9).
    pub fn mcp_set_approval_timeout(&mut self, secs: Option<u64>, cx: &mut Context<Self>) {
        if let Some(msg) = self.mcp_read_problem_message() {
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }
        let current = self.mcp.settings();
        let next = McpSettings::new(current.enabled, current.port).with_approval_timeout_secs(secs);
        if let Err(error) = self.mcp.store.save(&next) {
            let strings = copy::mcp_for(self.workspace.locale());
            let msg = copy::fill(strings.error_save_failed, &[("reason", &error.to_string())]);
            self.mcp.set_status_error(Some(msg.clone()));
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }
        let effective = next.effective_approval_timeout_secs();
        let duration = Duration::from_secs(effective);
        self.mcp.approval_timeout = duration;
        self.mcp.set_settings(next);
        self.mcp.set_status_error(None);
        {
            let shared = self.mcp.shared.borrow();
            if let Some(handle) = shared.handle.as_ref() {
                handle.set_approval_timeout(duration);
            }
        }
        let text = effective.to_string();
        self.mcp
            .timeout_field
            .update(cx, |f, cx| f.set_text(&text, cx));
        let strings = copy::mcp_for(self.workspace.locale());
        self.toast(
            Tone::Positive,
            copy::fill(
                strings.toast_timeout_updated,
                &[("seconds", &effective.to_string())],
            ),
            None,
            cx,
        );
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
        cx.notify();
    }

    /// Generates a fresh random Bearer Token, activates it live on the running server
    /// (immediately invalidating the old token, closing active sessions, and cancelling
    /// all pending approvals), and persists it in `AppSecret::McpToken` (R7, R8).
    pub fn mcp_rotate_token(&mut self, cx: &mut Context<Self>) {
        self.mcp.token_rotate_confirm = false;
        let fresh = match generate_token() {
            Ok(token) => token,
            Err(error) => {
                let strings = copy::mcp_for(self.workspace.locale());
                let msg = copy::fill(strings.error_bind_failed, &[("reason", &error.to_string())]);
                self.mcp.set_status_error(Some(msg.clone()));
                self.toast(Tone::Danger, msg, None, cx);
                cx.notify();
                return;
            }
        };

        let rotate_err = {
            let shared = self.mcp.shared.borrow();
            shared
                .handle
                .as_ref()
                .and_then(|handle| handle.rotate_token(fresh.clone()).err())
        };
        if let Some(error) = rotate_err {
            let strings = copy::mcp_for(self.workspace.locale());
            let msg = copy::fill(strings.error_bind_failed, &[("reason", &error.to_string())]);
            self.mcp.set_status_error(Some(msg.clone()));
            self.toast(Tone::Danger, msg, None, cx);
            cx.notify();
            return;
        }

        // Immediately cancel every queued pending approval prompt across all windows so no
        // stale banner can be approved after token rotation (R8).
        {
            let mut shared = self.mcp.shared.borrow_mut();
            shared.cancel_all_pending_approvals("MCP Bearer Token was rotated in Shellune");
        }
        self.mcp.sync_local_approval_selection();

        let strings = copy::mcp_for(self.workspace.locale());
        let saved = match self.secrets.save_app(AppSecret::McpToken, &fresh) {
            Ok(()) => {
                self.mcp.set_token_warning(None);
                true
            }
            Err(error) => {
                self.mcp.set_token_warning(Some(copy::fill(
                    strings.warning_keyring_ephemeral,
                    &[("reason", &error.to_string())],
                )));
                false
            }
        };
        self.mcp.set_token(Some(fresh));
        self.mcp.probe_state = McpProbeState::Idle;
        self.mcp.probe_generation = self.mcp.probe_generation.wrapping_add(1);
        // A token kept only in memory is live, but saying "rotated" as a plain success
        // would hide that clients must be set up again after a restart.
        if saved {
            self.toast(Tone::Positive, strings.toast_token_rotated, None, cx);
        } else {
            self.toast(
                Tone::Warning,
                strings.toast_token_rotated_ephemeral,
                None,
                cx,
            );
        }
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
        cx.notify();
    }

    /// Toggles masked vs visible display of the Bearer Token in MCP Settings.
    /// Revealing arms a 30-second auto-hide timer so the token is never left visible (R7).
    pub fn mcp_toggle_token_reveal(&mut self, cx: &mut Context<Self>) {
        self.mcp.token_revealed = !self.mcp.token_revealed;
        if self.mcp.token_revealed {
            self.mcp.token_reveal_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(MCP_TOKEN_REVEAL_TIMEOUT)
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.mcp.token_revealed {
                        view.mcp.token_revealed = false;
                        view.mcp.token_reveal_timer = None;
                        cx.notify();
                    }
                });
            }));
        } else {
            self.mcp.token_reveal_timer = None;
        }
        cx.notify();
    }

    /// Resets Bearer Token reveal when leaving the MCP Settings page.
    pub(super) fn mcp_reset_reveal_if_hidden(&mut self) {
        let visible = self.workspace.destination() == crate::app::nav::Destination::Settings
            && self
                .settings_nav
                .shows_item(super::settings::Item::McpServer);
        if !visible {
            self.mcp.token_revealed = false;
            self.mcp.token_reveal_timer = None;
            self.mcp.token_rotate_confirm = false;
        }
    }

    /// Writes `text` to the clipboard and reads it back: only a matching read-back is
    /// reported as copied; anything else is a danger toast that never names the text,
    /// which may hold the token. Returns whether the copy held.
    fn mcp_copy_verified(
        &mut self,
        text: String,
        success: &'static str,
        detail: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let copied = self.write_verified_clipboard(text, cx);
        if copied {
            self.toast(Tone::Positive, success, detail, cx);
        }
        copied
    }

    fn write_verified_clipboard(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
        let read_back = cx.read_from_clipboard().and_then(|item| item.text());
        #[cfg(test)]
        let read_back = match self.mcp.clipboard_readback.clone() {
            Some(forced) => forced,
            None => read_back,
        };
        let strings = copy::mcp_for(self.workspace.locale());
        if clipboard_holds(&text, read_back.as_deref()) {
            true
        } else {
            self.toast(Tone::Danger, strings.toast_copy_failed, None, cx);
            false
        }
    }

    /// Navigates directly to Settings -> Workspace -> Local MCP Server while honoring
    /// unsaved Runbook Note and AI Provider editor draft guards (R2, R7).
    pub fn open_mcp_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp.status_popover_open = false;
        self.mcp_hydrate_token();
        if self.tool == Some(super::shell::Tool::Notes)
            && self
                .notes_panel
                .editor
                .as_ref()
                .is_some_and(|editor| editor.is_dirty(cx))
        {
            self.notes_leave_editor(crate::app::notes::LeaveEditor::CloseTool, cx);
            return;
        }
        if self.notes_hold_destination(crate::app::nav::Destination::Settings, cx) {
            return;
        }
        let mcp_index = super::settings::Category::Workspace
            .items()
            .iter()
            .position(|item| *item == super::settings::Item::McpServer)
            .unwrap_or(2);
        if self.workspace.destination() == crate::app::nav::Destination::Settings
            && self.settings_nav.current() != super::settings::Item::McpServer
        {
            self.remember_ai_provider_editor_focus(window, cx);
            self.settings_select_item(super::settings::Category::Workspace, mcp_index, cx);
            if self.settings_nav.current() == super::settings::Item::McpServer {
                self.tool = None;
                self.markdown_selection.clear();
            }
            cx.notify();
            return;
        }
        if self.tool.is_some() {
            if self.tool == Some(super::shell::Tool::Notes) {
                self.notes_panel.editor = None;
                self.notes_panel.reset_transient();
            }
            self.tool = None;
            self.remember_tool_focus_pending = false;
            self.markdown_selection.clear();
        }
        self.select(crate::app::nav::Destination::Settings, window, cx);
        if self.workspace.destination() == crate::app::nav::Destination::Settings {
            self.settings_select_item(super::settings::Category::Workspace, mcp_index, cx);
        }
        cx.notify();
    }

    /// Selects the active client configuration preset tab in MCP Settings (R7, R9).
    /// Resets the token embed mode override so project-local presets default to `EnvVar`.
    pub fn mcp_select_client_preset(&mut self, preset: McpClientPreset, cx: &mut Context<Self>) {
        self.mcp.client_preset = preset;
        self.mcp.token_embed_override = None;
        match preset {
            McpClientPreset::GenericHttp => self.mcp.generic_stdio = false,
            McpClientPreset::GenericStdio => self.mcp.generic_stdio = true,
            _ => {}
        }
        cx.notify();
    }

    /// Sets an explicit [`TokenEmbedMode`] (`EnvVar` vs `Inline`) for the current preset (R9).
    pub fn mcp_set_token_embed_mode(&mut self, mode: TokenEmbedMode, cx: &mut Context<Self>) {
        self.mcp.token_embed_override = Some(mode);
        cx.notify();
    }

    /// Copies the active client preset configuration when running, or warns when stopped (R2, R7).
    pub fn mcp_copy_active_config_or_warn(&mut self, cx: &mut Context<Self>) {
        if self.mcp.is_running() {
            self.mcp_copy_preset_config(self.mcp.client_preset, cx);
        } else {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.copy_needs_running, None, cx);
            cx.notify();
        }
    }

    /// Copies a ready-to-paste client configuration snippet for `preset` honoring the active
    /// [`TokenEmbedMode`] WITHOUT echoing the Bearer Token into any toast (R7, R9).
    pub fn mcp_copy_preset_config(&mut self, preset: McpClientPreset, cx: &mut Context<Self>) {
        let Some(endpoint_url) = self.mcp.endpoint_url() else {
            return;
        };
        let Ok(token) = self.mcp_ensure_token() else {
            return;
        };
        let mode = if preset == self.mcp.client_preset {
            self.mcp.effective_token_embed_mode()
        } else {
            preset.default_token_embed_mode()
        };
        let binary_path = current_binary_path();
        let snippet =
            preset.build_snippet_with_mode(binary_path, &endpoint_url, token.expose(), mode);
        let strings = copy::mcp_for(self.workspace.locale());
        let toast_title = match preset {
            McpClientPreset::GenericHttp => strings.toast_http_config_copied,
            McpClientPreset::ClaudeDesktop
            | McpClientPreset::Zed
            | McpClientPreset::GenericStdio => strings.toast_stdio_config_copied,
            _ => strings.toast_preset_config_copied,
        };
        if self.mcp_copy_verified(snippet, toast_title, None, cx) {
            self.mark_copied_feedback("settings.mcp.preset.copy", cx);
        }
    }

    /// Copies a ready-to-run shell command exporting `SHELLUNE_MCP_TOKEN` for EnvVar
    /// client presets without echoing the secret into any toast.
    fn mcp_copy_export_command(&mut self, cx: &mut Context<Self>) {
        let Ok(token) = self.mcp_ensure_token() else {
            return;
        };
        let cmd = if cfg!(windows) {
            format!("$env:SHELLUNE_MCP_TOKEN=\"{}\"", token.expose())
        } else {
            format!("export SHELLUNE_MCP_TOKEN=\"{}\"", token.expose())
        };
        let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(self.workspace.locale());
        if self.mcp_copy_verified(cmd, redesign.toast_export_copied, None, cx) {
            self.mark_copied_feedback("settings.mcp.preset.copy_export", cx);
        }
    }

    /// Revokes one connected MCP client session immediately and cancels its pending approvals (R9).
    pub fn mcp_revoke_client_session(
        &mut self,
        session_id: String,
        client_label: String,
        cx: &mut Context<Self>,
    ) {
        if self.mcp.revoke_session(&session_id) {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(
                Tone::Neutral,
                copy::fill(strings.toast_client_revoked, &[("client", &client_label)]),
                None,
                cx,
            );
            self.broadcast_hub(HubBroadcast::McpUpdated, cx);
            cx.notify();
        }
    }

    /// Runs an authenticated loopback `initialize` + `ping` self-test against the running
    /// local MCP endpoint off the UI thread (R7, R9).
    pub fn mcp_test_endpoint(&mut self, cx: &mut Context<Self>) {
        let Some(endpoint_url) = self.mcp.endpoint_url() else {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.copy_needs_running, None, cx);
            cx.notify();
            return;
        };
        let Ok(token) = self.mcp_ensure_token() else {
            return;
        };
        self.mcp.probe_generation = self.mcp.probe_generation.wrapping_add(1);
        let generation = self.mcp.probe_generation;
        self.mcp.probe_state = McpProbeState::Testing;
        cx.notify();

        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            let result = probe_local_mcp_endpoint(&endpoint_url, &token);
            let _ = tx.send(result);
        });

        cx.spawn(async move |view, cx| {
            if let Ok(result) = rx.await {
                let _ = view.update(cx, |this, cx| {
                    if this.mcp.probe_generation != generation || !this.mcp.is_running() {
                        return;
                    }
                    let strings = copy::mcp_for(this.workspace.locale());
                    this.mcp.probe_state = match result {
                        Ok(elapsed_ms) => McpProbeState::Ok { elapsed_ms },
                        Err(error) => McpProbeState::Err {
                            message: mcp_probe_error_message(strings, &error),
                        },
                    };
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Clears the device-local Recent Activity audit log in memory and on disk (R7, R9).
    pub fn mcp_clear_audit_events(&mut self, cx: &mut Context<Self>) {
        self.mcp.clear_audit_events();
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
        cx.notify();
    }

    /// Returns the active audit filter built from the Recent Activity filter controls (R9).
    fn mcp_audit_filter(&self, cx: &gpui::App) -> McpAuditFilter {
        McpAuditFilter {
            query: self.mcp.audit_filter_field.read(cx).text().to_owned(),
            outcome: self.mcp.audit_outcome_filter,
            high_risk_only: self.mcp.audit_high_risk_only,
        }
    }

    /// Returns filtered audit events in chronological order (oldest first).
    fn mcp_filtered_audit_events(&self, cx: &gpui::App) -> Vec<McpAuditEvent> {
        let filter = self.mcp_audit_filter(cx);
        self.mcp
            .audit_events_snapshot()
            .into_iter()
            .filter(|ev| filter.matches(ev))
            .collect()
    }

    /// Prompts for a destination path and exports the filtered redacted MCP audit log
    /// as JSON (`csv == false`) or CSV (`csv == true`) (R9).
    pub fn mcp_export_audit_events(&mut self, csv: bool, cx: &mut Context<Self>) {
        let events = self.mcp_filtered_audit_events(cx);
        if events.is_empty() {
            return;
        }
        let count = events.len();
        let content = if csv {
            format_audit_events_csv(&events)
        } else {
            format_audit_events_json(&events)
        };
        let suggested = if csv {
            "shellune-mcp-audit.csv"
        } else {
            "shellune-mcp-audit.json"
        };
        let directory = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| self.store.root().to_path_buf());
        let answer = cx.prompt_for_new_path(&directory, Some(suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = answer.await else {
                return;
            };
            let write_result = cx
                .background_executor()
                .spawn(async move { std::fs::write(&path, content.as_bytes()) })
                .await;
            let _ = this.update(cx, |view, cx| {
                let strings = copy::mcp_for(view.workspace.locale());
                match write_result {
                    Ok(()) => {
                        view.toast(
                            Tone::Positive,
                            copy::fill(
                                strings.toast_audit_exported,
                                &[("count", &count.to_string())],
                            ),
                            None,
                            cx,
                        );
                    }
                    Err(error) => {
                        view.toast(
                            Tone::Danger,
                            copy::fill(
                                strings.toast_audit_export_failed,
                                &[("reason", &error.to_string())],
                            ),
                            None,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// "Set fixed port" in the automatic-port warning: the port the listener holds right
    /// now becomes the saved fixed port, so the clients already set up keep working and
    /// the warning goes away (ADR-3). The listener is not restarted: it already listens
    /// there. From the keyboard, the keyboard moves on to the address's copy button,
    /// since the pressed button is gone.
    fn mcp_fix_current_port(&mut self, by_key: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(port) = self.mcp.listening_port() else {
            return;
        };
        if !self.mcp_store_port(port, cx) {
            return;
        }
        // Said in the header beside the address, not in a toast: a toast in the corner
        // would sit over the settings rows, "Custom…" among them, while it shows.
        self.mark_copied_feedback(MCP_PORT_FIXED_FEEDBACK, cx);
        if by_key {
            let handle = self.mcp_focus_handle(McpStop::CopyUrl, cx);
            window.focus(&handle);
        }
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
        cx.notify();
    }

    /// "Custom…" beside the quick fix: unfolds Advanced, gives the port field the
    /// keyboard and, on the frame that lays the field out, scrolls the page so the field
    /// is in view (ADR-3).
    fn mcp_open_custom_port(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp.advanced_open = true;
        self.mcp.reveal_port_pending.set(true);
        let handle = self.mcp_focus_handle(McpStop::Port, cx);
        window.focus(&handle);
        cx.notify();
    }

    /// Copies the loopback endpoint URL (non-secret) to the clipboard.
    pub fn mcp_copy_endpoint_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.mcp.endpoint_url() else {
            return;
        };
        if self.mcp_copy_verified(url.clone(), copy::ux().toast_copied, Some(url), cx) {
            self.mark_copied_feedback("settings.mcp.copy.url", cx);
        }
    }

    /// Copies the loopback endpoint URL from the ambient topbar status popover.
    fn mcp_copy_popover_endpoint_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.mcp.endpoint_url() else {
            return;
        };
        if self.mcp_copy_verified(url.clone(), copy::ux().toast_copied, Some(url), cx) {
            self.mark_copied_feedback("mcp.popover.copy_url", cx);
        }
    }

    /// Copies the Bearer Token to the clipboard WITHOUT echoing the secret into a toast.
    pub fn mcp_copy_token(&mut self, cx: &mut Context<Self>) {
        let Ok(token) = self.mcp_ensure_token() else {
            return;
        };
        let strings = copy::mcp_for(self.workspace.locale());
        if self.mcp_copy_verified(
            token.expose().to_owned(),
            strings.toast_token_copied,
            None,
            cx,
        ) {
            self.mark_copied_feedback("settings.mcp.copy.token", cx);
        }
    }

    /// Copies a ready-to-paste Streamable HTTP client config JSON snippet WITHOUT echoing
    /// the Bearer Token into any toast (R7).
    #[allow(dead_code)]
    pub fn mcp_copy_http_config(&mut self, cx: &mut Context<Self>) {
        self.mcp_copy_preset_config(McpClientPreset::GenericHttp, cx);
    }

    /// Copies a ready-to-paste `stdio` bridge client config JSON snippet WITHOUT echoing
    /// the Bearer Token into any toast (R7).
    #[allow(dead_code)]
    pub fn mcp_copy_stdio_config(&mut self, cx: &mut Context<Self>) {
        self.mcp_copy_preset_config(McpClientPreset::GenericStdio, cx);
    }

    // -----------------------------------------------------------------------
    // Non-Blocking Interactive Approval Actions (R8)
    // -----------------------------------------------------------------------

    /// Approves only the exact pending MCP approval matching `request_id` (R8, R10).
    ///
    /// If `request_id` already timed out or was cancelled before the click landed,
    /// surfaces an expiry toast once and prunes cancelled items without touching any
    /// unseen queued approval request. A second press for a request already answered
    /// does nothing and says nothing.
    #[cfg(test)]
    pub(crate) fn mcp_approve_request(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        self.mcp_decide(request_id, true, cx);
    }

    /// Rejects only the exact pending MCP approval matching `request_id` (R8, R10).
    ///
    /// Never advances into or mutates an unseen queued approval if `request_id`
    /// already timed out or was cancelled before the click arrived.
    #[cfg(test)]
    pub(crate) fn mcp_deny_request(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        self.mcp_decide(request_id, false, cx);
    }

    /// A saved connection may have been edited while its approval was open.
    pub(super) fn approval_host_is_current(&self, op: &ApprovalOperation) -> bool {
        let ApprovalOperation::ConnectHost { host_id, .. } = op else {
            return true;
        };
        self.mcp_preflight_connect_host(host_id)
            .is_ok_and(|live| ApprovalOperation::connect_host(live) == *op)
    }

    /// Resolve saved account and route details only for the local UI, after
    /// checking that the record still matches the original review.
    pub(super) fn approval_display_target(
        &self,
        operation: &ApprovalOperation,
        instance: Option<shellune_core::EventTag>,
        cx: &gpui::App,
    ) -> String {
        if let ApprovalOperation::ConnectHost {
            host_id,
            host_name,
            protocol,
            ..
        } = operation
        {
            if self.approval_host_is_current(operation)
                && let Some(target) = parse_host_id(host_id).and_then(|id| self.saved_target(id))
            {
                return format!("{host_name} · {protocol} · {target} · {host_id}");
            }
            let words = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
            return format!(
                "{} · {host_id} · {}",
                operation.target_label(),
                words.approval_stale
            );
        }
        let label = operation.target_label();
        match self.approval_endpoint(instance, cx) {
            Some(endpoint) => format!("{endpoint} · {label}"),
            None => label,
        }
    }

    /// Only the local review surface sees the connected login and endpoint.
    /// Never recover a target from a renamed host or a replacement pane.
    pub(super) fn approval_endpoint(
        &self,
        instance: Option<shellune_core::EventTag>,
        cx: &gpui::App,
    ) -> Option<String> {
        let tag = instance?;
        let endpoint = |view: &Self, _: &gpui::App| {
            let session = view.workspace.session(tag.session)?;
            if matches!(session.kind(), SessionKind::Local { .. }) {
                return None;
            }
            view.panes
                .iter()
                .find(|pane| pane.tag == tag)
                .map(|pane| pane.target.clone())
        };
        if self.pane_for(tag.session).is_some() {
            return endpoint(self, cx);
        }
        let (_, window) = AppHub::find_session_owner_for_root(
            self.window_id,
            self.store.root(),
            &tag.session.to_string(),
            cx,
        )?;
        window.read_with(cx, endpoint).ok().flatten()
    }

    /// Check a terminal even if the approval is being shown in a different window.
    fn mcp_validate_approval_target(
        &self,
        sid: &str,
        instance: shellune_core::EventTag,
        alternate: Option<bool>,
        submitting: bool,
        cx: &gpui::App,
    ) -> Result<(), &'static str> {
        let words = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
        let id = parse_session_id(sid).ok_or(words.approval_stale)?;
        let validate = |view: &Self, app: &gpui::App| {
            let pane = view.pane_for(id).ok_or(words.approval_stale)?.read(app);
            if pane.tag() != instance
                || !pane.is_live()
                || alternate.is_some_and(|expected| pane.is_alternate_screen() != expected)
            {
                return Err(words.approval_stale);
            }
            if submitting && pane.has_unsubmitted_input() {
                return Err(words.terminal_draft_conflict);
            }
            Ok(())
        };
        if self.pane_for(id).is_some() {
            return validate(self, cx);
        }
        AppHub::find_session_owner_for_root(self.window_id, self.store.root(), sid, cx)
            .and_then(|(_, window)| window.read_with(cx, validate).ok())
            .unwrap_or(Err(words.approval_stale))
    }

    fn mcp_decide(&mut self, request_id: Uuid, approve: bool, cx: &mut Context<Self>) -> bool {
        self.mcp_decide_with_scope(request_id, approve, false, cx)
    }

    fn mcp_decide_with_scope(
        &mut self,
        request_id: Uuid,
        approve: bool,
        permanent: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let strings = copy::mcp_for(self.workspace.locale());
        let words = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
        if self.mcp.approval_minimized == Some(request_id)
            || self.mcp.was_settled(request_id)
            || self.mcp.displayed_approval_id() != Some(request_id)
        {
            self.mcp_prune_and_report(cx);
            cx.notify();
            return false;
        }
        let Some((request, context, instance, cancelled)) =
            self.mcp.with_displayed_approval(|_, pending, _| {
                (
                    pending.request().clone(),
                    pending.context(),
                    pending.session_tag(),
                    pending.is_cancelled(),
                )
            })
        else {
            return false;
        };
        let edited_payload = if approve && self.mcp.approval_edited_for == Some(request_id) {
            build_edited_payload(
                &request.operation,
                self.mcp.approval_edit_area.read(cx).text(),
            )
        } else {
            None
        };
        let mut blocked = None;
        if cancelled || self.mcp_approval_seconds_left(request_id, request.timeout_secs, cx) == 0 {
            blocked = Some(strings.toast_approval_expired);
        } else if approve {
            let op = match &edited_payload {
                Some(payload) => match request.operation.apply_edit(payload) {
                    Ok(op) => op,
                    Err(reason) => {
                        self.toast(Tone::Warning, words.approval_invalid, Some(reason), cx);
                        return false;
                    }
                },
                None => request.operation,
            };
            if let Err(reason) = op.validate_terminal_input() {
                self.toast(Tone::Warning, words.approval_invalid, Some(reason), cx);
                return false;
            }
            let risk = assess_approval_risk_with_context(&op, context);
            let policy = self
                .mcp
                .shared
                .borrow()
                .handle
                .as_ref()
                .map(|handle| handle.tool_policy().snapshot())
                .unwrap_or_else(|| self.tool_policy());
            if let Some((sid, instance)) = op.session_id().zip(instance)
                && let Err(reason) = self.mcp_validate_approval_target(
                    sid,
                    instance,
                    op.terminal_input().map(|_| context.is_alternate_screen),
                    matches!(op, ApprovalOperation::ExecuteTerminalCommand { .. }),
                    cx,
                )
            {
                blocked = Some(reason);
            } else if !self.approval_host_is_current(&op) {
                blocked = Some(words.approval_stale);
            } else if matches!(
                policy.decide(op.tool_name(), op.terminal_input(), risk.is_high()),
                shellune_core::tool_policy::PolicyDecision::Deny(_)
            ) {
                blocked = Some(words.tool_status_policy_denied);
            } else if risk.is_high()
                && (permanent
                    || (edited_payload.is_some()
                        && !self
                            .mcp
                            .approval_recheck
                            .as_ref()
                            .is_some_and(|(id, text)| {
                                *id == request_id && text == op.full_content()
                            })))
            {
                self.mcp.approval_recheck = Some((request_id, op.full_content().to_owned()));
                self.mcp.approval_grants_open = None;
                self.mcp.approval_edit_request = None;
                self.mcp.approval_expanded = Some(request_id);
                self.mcp
                    .approval_body_scroll
                    .set_offset(gpui::point(px(0.), px(0.)));
                self.toast(Tone::Warning, words.approval_changed, None, cx);
                cx.notify();
                return false;
            }
        }
        let pending = {
            let mut shared = self.mcp.shared.borrow_mut();
            let position = shared
                .pending_approvals
                .iter()
                .position(|pending| pending.request_id() == request_id);
            shared.remember_settled(request_id);
            position.and_then(|pos| shared.pending_approvals.remove(pos))
        };
        let Some(pending) = pending else {
            self.mcp_prune_and_report(cx);
            self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
            cx.notify();
            return false;
        };
        if let Some(reason) = blocked {
            pending.deny(Some(reason.to_owned()));
            self.mcp_reset_approval_draft_fields(request_id, cx);
            self.toast(Tone::Warning, reason, None, cx);
            self.broadcast_hub(HubBroadcast::McpUpdated, cx);
            cx.notify();
            return false;
        }
        let custom_deny_reason =
            if !approve && self.mcp.approval_deny_reason_open == Some(request_id) {
                let raw = self
                    .mcp
                    .approval_deny_reason_field
                    .read(cx)
                    .text()
                    .trim()
                    .to_owned();
                (!raw.is_empty()).then_some(raw)
            } else {
                None
            };
        let delivered = if approve {
            match edited_payload {
                Some(payload) => pending.approve_with_edit(payload),
                None => pending.approve(),
            }
        } else {
            pending
                .deny(Some(custom_deny_reason.unwrap_or_else(|| {
                    "rejected by user in Shellune window".to_owned()
                })))
        };
        self.mcp_reset_approval_draft_fields(request_id, cx);
        match (delivered, approve) {
            (true, true) => {
                self.toast(Tone::Positive, strings.toast_approved, None, cx);
            }
            (true, false) => {
                self.toast(Tone::Neutral, strings.toast_rejected, None, cx);
            }
            (false, _) => {
                self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
            }
        }
        self.mcp_prune_and_report(cx);
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
        cx.notify();
        delivered
    }

    /// Clears transient edit and deny-reason inputs after a request is decided or switched.
    fn mcp_reset_approval_draft_fields(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        self.mcp.approval_grants_open = None;
        self.mcp.approval_recheck = None;
        if self.mcp.approval_edit_request == Some(request_id) {
            self.mcp.approval_edit_request = None;
        }
        if self.mcp.approval_edited_for == Some(request_id) {
            self.mcp.approval_edited_for = None;
            self.mcp
                .approval_edit_area
                .update(cx, |area, cx| area.replace_all("", cx));
        }
        if self.mcp.approval_deny_reason_open == Some(request_id) {
            self.mcp.approval_deny_reason_open = None;
        }
        self.mcp.deny_menu.close();
        self.mcp
            .approval_deny_reason_field
            .update(cx, |field, cx| field.set_text("", cx));
    }

    /// Toggles inline payload edit mode for `request_id` in the approval banner (R8).
    fn mcp_toggle_approval_edit(
        &mut self,
        request_id: Uuid,
        original_content: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mcp.approval_grants_open = None;
        self.mcp.approval_recheck = None;
        if self.mcp.approval_edit_request == Some(request_id) {
            self.mcp.approval_edit_request = None;
        } else {
            if self.mcp.approval_edited_for != Some(request_id) {
                self.mcp
                    .approval_edit_area
                    .update(cx, |area, cx| area.replace_all(&original_content, cx));
                self.mcp.approval_edited_for = Some(request_id);
            }
            self.mcp.approval_edit_request = Some(request_id);
            let handle = self.mcp.approval_edit_area.read(cx).focus_handle().clone();
            window.focus(&handle);
        }
        cx.notify();
    }

    /// Resets any inline payload edits for `request_id` back to the original content (R8).
    fn mcp_reset_approval_edit(
        &mut self,
        request_id: Uuid,
        original_content: String,
        cx: &mut Context<Self>,
    ) {
        self.mcp
            .approval_edit_area
            .update(cx, |area, cx| area.replace_all(&original_content, cx));
        // Keep tracking subsequent edits when the inline editor remains open; since
        // `build_edited_payload` compares against original content, identical text
        // immediately clears the edited badge while preserving live re-editing.
        self.mcp.approval_edited_for =
            (self.mcp.approval_edit_request == Some(request_id)).then_some(request_id);
        cx.notify();
    }

    /// Approves the front-most pending MCP approval without pruning first, so an
    /// expired front item never shifts the action onto an unseen queued request.
    #[cfg(test)]
    pub(crate) fn mcp_approve_current_for_test(&mut self, cx: &mut Context<Self>) {
        let pending = self.mcp.shared.borrow_mut().pending_approvals.pop_front();
        let Some(pending) = pending else {
            cx.notify();
            return;
        };
        self.mcp.remember_settled(pending.request_id());
        if !pending.approve() {
            let strings = copy::mcp_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.toast_approval_expired, None, cx);
        }
        self.mcp_prune_and_report(cx);
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
        cx.notify();
    }

    /// Returns whether this window currently owns `session_id` (used by `AppHub` to
    /// route session-targeted MCP tool calls across multiple windows, R5).
    #[must_use]
    pub(crate) fn owns_session_id_str(&self, raw: &str) -> bool {
        let Some(id) = parse_session_id(raw) else {
            return false;
        };
        self.pane_for(id).is_some()
            || self.desktop_for(id).is_some()
            || self.workspace.session(id).is_some()
    }

    /// Hub bridge: lists sessions owned by this window with `is_active` reflecting
    /// whether this window is the active window (R5).
    pub(crate) fn mcp_list_sessions_for_hub(
        &self,
        is_active_window: bool,
        cx: &Context<Self>,
    ) -> Vec<McpSessionSummary> {
        let mut sessions = self.mcp_list_sessions(cx);
        if !is_active_window {
            for item in &mut sessions {
                item.is_active = false;
            }
        }
        sessions
    }

    pub(crate) fn mcp_read_terminal_output_with_state_for_hub(
        &self,
        session_id: &str,
        max_lines: usize,
        max_bytes: usize,
        cx: &Context<Self>,
    ) -> Result<ReadableTerminalOutput, McpBackendError> {
        self.mcp_read_terminal_output_with_state(session_id, max_lines, max_bytes, cx)
    }

    pub(crate) fn mcp_read_command_blocks_for_hub(
        &self,
        session_id: &str,
        limit: usize,
        max_output_bytes: usize,
        cx: &Context<Self>,
    ) -> Result<McpCommandBlocksResponse, McpBackendError> {
        self.mcp_read_command_blocks(session_id, limit, max_output_bytes, cx)
    }

    pub(crate) fn mcp_preflight_terminal_session_info_for_hub(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> Result<TerminalSessionPreflight, McpBackendError> {
        self.mcp_preflight_terminal_session_info(session_id, cx)
    }

    /// Re-check synchronously on the window thread, immediately before writing.
    /// Reconnect preserves the session UUID but starts a new process generation.
    fn mcp_validate_input_target(
        &self,
        session_id: &str,
        input: &ReviewedTerminalInput,
        cx: &Context<Self>,
    ) -> Result<(), McpBackendError> {
        if input
            .request
            .as_ref()
            .is_some_and(shellune_mcp::McpWriteRequest::cancelled)
        {
            return Err(McpBackendError::RequestCancelled);
        }
        let live = self.mcp_preflight_terminal_session_info(session_id, cx)?;
        if live.session_tag != input.preflight.session_tag
            || live.is_alternate_screen != input.preflight.is_alternate_screen
        {
            return Err(McpBackendError::SessionClosed {
                session_id: session_id.to_owned(),
            });
        }
        if input.request_id.is_some() && live.input_revision != input.preflight.input_revision {
            return Err(McpBackendError::InvalidInput {
                reason: copy::tool_policy_ux::tool_policy_for(self.workspace.locale())
                    .terminal_draft_conflict
                    .to_owned(),
            });
        }
        Ok(())
    }

    pub(crate) fn mcp_insert_terminal_text_for_hub(
        &mut self,
        session_id: &str,
        text: &ReviewedTerminalInput,
        cx: &mut Context<Self>,
    ) -> Result<InsertTerminalResult, McpBackendError> {
        self.mcp_validate_input_target(session_id, text, cx)?;
        self.mcp_insert_terminal_text(session_id, &text.text, cx)
    }

    pub(crate) fn mcp_execute_terminal_command_for_hub(
        &mut self,
        session_id: &str,
        command: &ReviewedTerminalInput,
        options: ExecuteCommandOptions,
        reply: oneshot::Sender<Result<ExecuteCommandResult, McpBackendError>>,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.mcp_validate_input_target(session_id, command, cx) {
            let _ = reply.send(Err(err));
            return;
        }
        self.mcp_execute_terminal_command_async(
            session_id,
            &command.text,
            options,
            Some(command),
            reply,
            cx,
        );
    }

    pub(crate) fn mcp_resolve_sftp_transport_for_hub(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> Result<(SharedSshTransport, TerminalSessionPreflight), McpBackendError> {
        self.mcp_resolve_sftp_transport(session_id, cx)
    }

    pub(crate) fn mcp_read_monitor_metrics_for_hub(
        &mut self,
        session_id: &str,
        include_per_core: bool,
        include_disk_io: bool,
        reply: oneshot::Sender<Result<McpMonitorMetricsResult, McpBackendError>>,
        cx: &Context<Self>,
    ) {
        let rx = self.internal_tool_read_monitor_metrics(
            session_id,
            include_per_core,
            include_disk_io,
            cx,
        );
        cx.spawn(async move |_view, _cx| {
            let result = rx.await.unwrap_or_else(|_| {
                Err(McpBackendError::Internal {
                    reason: "Monitor metrics probe was cancelled".to_owned(),
                })
            });
            let _ = reply.send(result);
        })
        .detach();
    }

    pub(crate) fn mcp_list_monitor_processes_for_hub(
        &mut self,
        session_id: &str,
        query: Option<String>,
        sort_by: McpMonitorProcessSort,
        limit: usize,
        reply: oneshot::Sender<Result<McpMonitorProcessesResult, McpBackendError>>,
        cx: &Context<Self>,
    ) {
        let rx = self.internal_tool_list_monitor_processes(session_id, query, sort_by, limit, cx);
        cx.spawn(async move |_view, _cx| {
            let result = rx.await.unwrap_or_else(|_| {
                Err(McpBackendError::Internal {
                    reason: "Monitor process probe was cancelled".to_owned(),
                })
            });
            let _ = reply.send(result);
        })
        .detach();
    }

    pub(crate) fn mcp_list_monitor_runtime_for_hub(
        &mut self,
        session_id: &str,
        query: McpMonitorRuntimeQuery,
        reply: oneshot::Sender<Result<McpMonitorRuntimeResult, McpBackendError>>,
        cx: &Context<Self>,
    ) {
        let rx = self.internal_tool_list_monitor_runtime(session_id, query, cx);
        cx.spawn(async move |_view, _cx| {
            let result = rx.await.unwrap_or_else(|_| {
                Err(McpBackendError::Internal {
                    reason: "Monitor runtime probe was cancelled".to_owned(),
                })
            });
            let _ = reply.send(result);
        })
        .detach();
    }

    pub(crate) fn handle_mcp_backend_call_for_hub(
        &mut self,
        call: McpBackendCall,
        cx: &mut Context<Self>,
    ) {
        self.handle_mcp_backend_call(call, cx);
    }

    // -----------------------------------------------------------------------
    // McpBackend Dispatch onto Live ShelluneView State (R7, R8, R10, R11)
    // -----------------------------------------------------------------------

    fn handle_mcp_backend_call(&mut self, call: McpBackendCall, cx: &mut Context<Self>) {
        match call {
            McpBackendCall::ListHosts {
                query,
                group,
                reply,
            } => {
                let _ = reply.send(Ok(self.mcp_list_hosts(query, group)));
            }
            McpBackendCall::ListSessions { reply } => {
                let _ = reply.send(Ok(self.mcp_list_sessions(cx)));
            }
            McpBackendCall::ReadTerminalOutputWithState {
                session_id,
                max_lines,
                max_bytes,
                reply,
            } => {
                let _ = reply.send(self.mcp_read_terminal_output_with_state(
                    &session_id,
                    max_lines,
                    max_bytes,
                    cx,
                ));
            }
            McpBackendCall::ReadCommandBlocks {
                session_id,
                limit,
                max_output_bytes,
                reply,
            } => {
                let _ = reply.send(self.mcp_read_command_blocks(
                    &session_id,
                    limit,
                    max_output_bytes,
                    cx,
                ));
            }
            McpBackendCall::SearchNotes { query, reply } => {
                let _ = reply.send(self.mcp_search_notes(query));
            }
            McpBackendCall::GetNote { note_id, reply } => {
                let _ = reply.send(self.mcp_get_note(&note_id));
            }
            McpBackendCall::IsNotesEnabled { reply } => {
                let _ = reply.send(self.notes_enabled);
            }
            McpBackendCall::ListSnippets {
                query,
                tag,
                folder,
                limit,
                reply,
            } => {
                let _ = reply.send(self.mcp_list_snippets(query, tag, folder, limit));
            }
            McpBackendCall::PreflightTerminalSessionInfo { session_id, reply } => {
                let _ = reply.send(self.mcp_preflight_terminal_session_info(&session_id, cx));
            }
            McpBackendCall::PreflightNotesEnabled { reply } => {
                let _ = reply.send(self.mcp_preflight_notes_enabled());
            }
            McpBackendCall::PreflightAppendNote { note_id, reply } => {
                let _ = reply.send(self.mcp_preflight_append_note(&note_id));
            }
            McpBackendCall::PreflightUpdateNote { note_id, reply } => {
                let _ = reply.send(self.mcp_preflight_update_note(&note_id));
            }
            McpBackendCall::InsertTerminalText {
                session_id,
                text,
                reply,
            } => {
                let _ = reply.send(self.mcp_insert_terminal_text_for_hub(&session_id, &text, cx));
            }
            McpBackendCall::ExecuteTerminalCommand {
                session_id,
                command,
                options,
                reply,
            } => {
                self.mcp_execute_terminal_command_for_hub(
                    &session_id,
                    &command,
                    options,
                    reply,
                    cx,
                );
            }
            McpBackendCall::CreateNote { input, reply } => {
                let _ = reply.send(self.mcp_create_note(input, cx));
            }
            McpBackendCall::UpdateNote { input, reply } => {
                let _ = reply.send(self.mcp_update_note(input, cx));
            }
            McpBackendCall::AppendNote {
                note_id,
                addition,
                reply,
            } => {
                let _ = reply.send(self.mcp_append_note(&note_id, &addition, cx));
            }
            McpBackendCall::ResolveSftpTransport { session_id, reply } => {
                let _ = reply.send(self.mcp_resolve_sftp_transport(&session_id, cx));
            }
            McpBackendCall::PreflightConnectHost { host_id, reply } => {
                let _ = reply.send(self.mcp_preflight_connect_host(&host_id));
            }
            McpBackendCall::ConnectHost { reviewed, reply } => {
                // Compare in the same GPUI turn that starts dialing.
                if let Err(error) = self
                    .mcp_preflight_connect_host(&reviewed.id)
                    .and_then(|live| live.validate_reviewed_target(&reviewed))
                {
                    let _ = reply.send(Err(error));
                    return;
                }
                self.mcp_connect_host_async(&reviewed.id, reply, cx);
            }
            McpBackendCall::ReadMonitorMetrics {
                session_id,
                include_per_core,
                include_disk_io,
                reply,
            } => {
                self.mcp_read_monitor_metrics_for_hub(
                    &session_id,
                    include_per_core,
                    include_disk_io,
                    reply,
                    cx,
                );
            }
            McpBackendCall::ListMonitorProcesses {
                session_id,
                query,
                sort_by,
                limit,
                reply,
            } => {
                self.mcp_list_monitor_processes_for_hub(
                    &session_id,
                    query,
                    sort_by,
                    limit,
                    reply,
                    cx,
                );
            }
            McpBackendCall::ListMonitorRuntime {
                session_id,
                query,
                reply,
            } => {
                self.mcp_list_monitor_runtime_for_hub(&session_id, query, reply, cx);
            }
        }
    }

    fn mcp_list_hosts(&self, query: Option<String>, group: Option<String>) -> Vec<McpHostSummary> {
        let q = query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let g = group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        self.book
            .records()
            .iter()
            .map(McpHostSummary::from_connection)
            .filter(|host| {
                g.as_ref().is_none_or(|needle| {
                    host.group
                        .as_deref()
                        .is_some_and(|grp| grp.to_lowercase().starts_with(needle))
                })
            })
            .filter(|host| {
                q.as_ref().is_none_or(|needle| {
                    host.name.to_lowercase().contains(needle)
                        || host.protocol.to_lowercase().contains(needle)
                        || host
                            .address
                            .as_deref()
                            .is_some_and(|a| a.to_lowercase().contains(needle))
                        || host
                            .group
                            .as_deref()
                            .is_some_and(|grp| grp.to_lowercase().contains(needle))
                })
            })
            .collect()
    }

    fn mcp_list_sessions(&self, cx: &Context<Self>) -> Vec<McpSessionSummary> {
        let mut sessions = Vec::new();
        for tab in self.workspace.layout().tabs() {
            let mut leaves = Vec::new();
            collect_tab_leaves(tab.root(), &mut leaves);
            let split_pane_count = leaves.len();
            let tab_id = tab.id().to_string();
            let custom_tab_title = tab.custom_title().map(str::to_owned);

            for leaf in leaves {
                let Some(session_id) = leaf.session() else {
                    continue;
                };
                let Some(session) = self.workspace.session(session_id) else {
                    continue;
                };
                let (protocol, host_id) = match session.kind() {
                    SessionKind::Local { .. } => ("local", None),
                    SessionKind::Remote { host } => ("ssh", Some(*host)),
                    SessionKind::Serial { host } => ("serial", Some(*host)),
                    SessionKind::Rdp { host } => ("rdp", Some(*host)),
                    SessionKind::Vnc { host } => ("vnc", Some(*host)),
                    SessionKind::Telnet { host } => ("telnet", Some(*host)),
                };
                let host_name = host_id
                    .and_then(|id| self.book.connection(id))
                    .map(|record| record.name().to_owned());
                let terminal = self.pane_for(session_id);
                let supports_terminal_io = terminal.is_some();
                let (is_live, cwd, is_alternate_screen) = if let Some(pane) = terminal {
                    let read = pane.read(cx);
                    (read.is_live(), read.directory(), read.is_alternate_screen())
                } else {
                    (
                        matches!(session.state(), SessionState::Connected),
                        None,
                        false,
                    )
                };
                let title = session.title().to_owned();
                let tab_title = custom_tab_title.clone().unwrap_or_else(|| title.clone());
                sessions.push(McpSessionSummary {
                    session_id: session_id.to_string(),
                    pane_id: leaf.id().to_string(),
                    tab_id: tab_id.clone(),
                    tab_title,
                    title,
                    protocol: protocol.to_owned(),
                    host_id: host_id.map(|id| id.to_string()),
                    host_name,
                    is_live,
                    is_active: self.active == Some(session_id),
                    split_pane_count,
                    supports_terminal_io,
                    cwd,
                    is_alternate_screen,
                });
            }
        }
        sessions
    }

    /// Resolves any terminal pane (live, exited, or disconnected/lost) whose scrollback
    /// buffer and command blocks remain readable (R7).
    fn resolve_readable_terminal(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> Result<
        (
            SessionId,
            gpui::Entity<crate::app::terminal::TerminalPane>,
            String,
            bool,
        ),
        McpBackendError,
    > {
        let Some(id) = parse_session_id(session_id) else {
            return Err(McpBackendError::SessionNotFound {
                session_id: session_id.to_owned(),
            });
        };
        if self.desktop_for(id).is_some() {
            return Err(McpBackendError::SessionNotTerminal {
                session_id: session_id.to_owned(),
            });
        }
        let Some(pane) = self.pane_for(id).cloned() else {
            if self.workspace.session(id).is_some() {
                return Err(McpBackendError::SessionClosed {
                    session_id: session_id.to_owned(),
                });
            }
            return Err(McpBackendError::SessionNotFound {
                session_id: session_id.to_owned(),
            });
        };
        let is_live = pane.read(cx).is_live();
        let label = self
            .workspace
            .session(id)
            .map(|session| session.title().to_owned())
            .unwrap_or_else(|| session_id.to_owned());
        Ok((id, pane, label, is_live))
    }

    /// Resolves a strictly live terminal pane that accepts text or command input (R7, R8).
    fn resolve_live_terminal(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> Result<
        (
            SessionId,
            gpui::Entity<crate::app::terminal::TerminalPane>,
            String,
        ),
        McpBackendError,
    > {
        let (id, pane, label, is_live) = self.resolve_readable_terminal(session_id, cx)?;
        if !is_live {
            return Err(McpBackendError::SessionClosed {
                session_id: session_id.to_owned(),
            });
        }
        Ok((id, pane, label))
    }

    fn mcp_read_terminal_output_with_state(
        &self,
        session_id: &str,
        max_lines: usize,
        max_bytes: usize,
        cx: &Context<Self>,
    ) -> Result<ReadableTerminalOutput, McpBackendError> {
        let (_, pane, _, is_live) = self.resolve_readable_terminal(session_id, cx)?;
        let raw = pane.read(cx).tail_text(max_lines, max_bytes);
        Ok(ReadableTerminalOutput {
            output: enforce_bounded_terminal_text(raw, max_lines, max_bytes),
            is_live,
        })
    }

    fn mcp_read_command_blocks(
        &self,
        session_id: &str,
        limit: usize,
        max_output_bytes: usize,
        cx: &Context<Self>,
    ) -> Result<McpCommandBlocksResponse, McpBackendError> {
        let (_, pane, _, is_live) = self.resolve_readable_terminal(session_id, cx)?;
        let (total_blocks, recent) = pane.read(cx).recent_command_blocks(limit);
        let truncated = total_blocks > limit;
        let blocks = recent
            .map(|block| McpCommandBlock::from_terminal_block(&block, max_output_bytes))
            .collect();
        Ok(McpCommandBlocksResponse {
            session_id: session_id.to_owned(),
            blocks,
            total_blocks,
            truncated,
            redacted: false,
            is_live: Some(is_live),
        })
    }

    fn mcp_list_snippets(
        &self,
        query: Option<String>,
        tag: Option<String>,
        folder: Option<String>,
        limit: usize,
    ) -> Result<McpSnippetListResponse, McpBackendError> {
        if let Some(problem) = self.snippets.read_problem() {
            return Err(McpBackendError::Internal {
                reason: format!("Saved command snippets storage is unreadable: {problem}"),
            });
        }
        let q = query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let t = tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let f = folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let matched: Vec<McpSnippetSummary> = self
            .snippets
            .book()
            .snippets()
            .iter()
            .map(McpSnippetSummary::from_snippet)
            .filter(|snip| {
                t.as_ref().is_none_or(|needle| {
                    snip.tags.iter().any(|item| item.to_lowercase() == *needle)
                })
            })
            .filter(|snip| {
                f.as_ref().is_none_or(|needle| {
                    snip.folder
                        .as_deref()
                        .is_some_and(|dir| dir.to_lowercase().starts_with(needle))
                })
            })
            .filter(|snip| {
                q.as_ref().is_none_or(|needle| {
                    snip.name.to_lowercase().contains(needle)
                        || snip.body.to_lowercase().contains(needle)
                        || snip
                            .tags
                            .iter()
                            .any(|item| item.to_lowercase().contains(needle))
                        || snip
                            .folder
                            .as_deref()
                            .is_some_and(|dir| dir.to_lowercase().contains(needle))
                })
            })
            .collect();

        let cap = limit.clamp(1, MAX_LIST_SNIPPETS_LIMIT);
        let total_matched = matched.len();
        let truncated = total_matched > cap;
        let snippets = matched.into_iter().take(cap).collect();
        Ok(McpSnippetListResponse {
            snippets,
            total_matched,
            truncated,
        })
    }

    fn mcp_search_notes(
        &self,
        query: SearchNotesQuery,
    ) -> Result<McpNoteSearchResponse, McpBackendError> {
        if !self.notes_enabled {
            return Err(McpBackendError::NotesDisabled);
        }
        if let Some(problem) = self.notes.read_problem() {
            return Err(McpBackendError::Internal {
                reason: format!("Runbook notes storage is unreadable: {problem}"),
            });
        }
        let matched = self.notes.book().search(
            &query.query,
            query.tag.as_deref(),
            query.scope_filter.as_ref(),
        );
        let total_matched = matched.len();
        let truncated = total_matched > query.limit;
        let notes = matched
            .into_iter()
            .take(query.limit)
            .map(McpNoteSummary::from_note)
            .collect();
        Ok(McpNoteSearchResponse {
            notes,
            total_matched,
            truncated,
        })
    }

    fn mcp_get_note(&self, note_id: &str) -> Result<McpNoteDetail, McpBackendError> {
        if !self.notes_enabled {
            return Err(McpBackendError::NotesDisabled);
        }
        if let Some(problem) = self.notes.read_problem() {
            return Err(McpBackendError::Internal {
                reason: format!("Runbook notes storage is unreadable: {problem}"),
            });
        }
        let Some(id) = parse_note_id(note_id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        };
        let Some(note) = self.notes.get(id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        };
        Ok(McpNoteDetail::from_note(note))
    }

    fn mcp_preflight_terminal_session_info(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> Result<TerminalSessionPreflight, McpBackendError> {
        let (_, pane, label) = self.resolve_live_terminal(session_id, cx)?;
        let is_alternate_screen = pane.read(cx).is_alternate_screen();
        Ok(TerminalSessionPreflight {
            input_revision: pane.read(cx).input_revision(),
            session_tag: Some(pane.read(cx).tag()),
            label,
            is_alternate_screen,
        })
    }

    fn mcp_preflight_notes_enabled(&self) -> Result<(), McpBackendError> {
        if !self.notes_enabled {
            return Err(McpBackendError::NotesDisabled);
        }
        if let Some(problem) = self.notes.read_problem() {
            return Err(McpBackendError::Internal {
                reason: format!("Runbook notes storage is unreadable: {problem}"),
            });
        }
        Ok(())
    }

    fn mcp_preflight_append_note(&self, note_id: &str) -> Result<String, McpBackendError> {
        self.mcp_preflight_notes_enabled()?;
        let Some(id) = parse_note_id(note_id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        };
        let Some(note) = self.notes.get(id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        };
        Ok(note.title().to_owned())
    }

    fn mcp_preflight_update_note(&self, note_id: &str) -> Result<String, McpBackendError> {
        self.mcp_preflight_append_note(note_id)
    }

    fn mcp_insert_terminal_text(
        &mut self,
        session_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<InsertTerminalResult, McpBackendError> {
        let (_, pane, _) = self.resolve_live_terminal(session_id, cx)?;
        if !pane.update(cx, |pane, cx| pane.insert_reviewed_text(text, cx)) {
            return Err(input_refused());
        }
        Ok(InsertTerminalResult {
            session_id: session_id.to_owned(),
            inserted_bytes: text.len(),
            executed: false,
        })
    }

    fn mcp_execute_terminal_command_async(
        &mut self,
        session_id: &str,
        command: &str,
        options: ExecuteCommandOptions,
        request: Option<&ReviewedTerminalInput>,
        reply: oneshot::Sender<Result<ExecuteCommandResult, McpBackendError>>,
        cx: &mut Context<Self>,
    ) {
        if reply.is_canceled() {
            return;
        }
        let (_, pane, label) = match self.resolve_live_terminal(session_id, cx) {
            Ok(resolved) => resolved,
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };
        let tag = pane.read(cx).tag();
        let prev_progress = pane.read(cx).terminal_progress();
        let expected = match pane.update(cx, |pane, cx| pane.submit_reviewed_command(command, cx)) {
            Ok(block) => block,
            Err(crate::app::terminal::ReviewedInputError::Refused) => {
                let _ = reply.send(Err(input_refused()));
                return;
            }
            Err(crate::app::terminal::ReviewedInputError::Draft) => {
                let reason = copy::tool_policy_ux::tool_policy_for(self.workspace.locale())
                    .terminal_draft_conflict;
                self.toast(Tone::Warning, reason, None, cx);
                let _ = reply.send(Err(McpBackendError::InvalidInput {
                    reason: reason.to_owned(),
                }));
                return;
            }
        };
        let mut result = ExecuteCommandResult::submitted(
            session_id,
            command,
            "Command submitted. Read terminal output or command blocks to check progress.",
        );
        if !options.wait_for_completion {
            let _ = reply.send(Ok(result));
            return;
        }

        let Some(expected) = expected else {
            result.completed = Some(false);
            result.completion_source = Some("unverified".to_owned());
            result.hint = "Command submitted. The active program or queued input prevents attributing a shell exit to this request.".to_owned();
            let _ = reply.send(Ok(result));
            return;
        };
        let input_at_submission = pane.read(cx).last_unreviewed_input();
        let request_id = request.and_then(|request| request.request_id);
        let cancellation = request.and_then(|request| request.request.clone());
        // Built-in AI tracks its own pending tool. External requests keep their
        // approval ID across the wait, including when the owning window changes.
        if let Some(id) = request_id {
            self.mcp
                .shared
                .borrow_mut()
                .running_commands
                .push((id, label));
            self.broadcast_hub(HubBroadcast::McpUpdated, cx);
            cx.notify();
        }
        let shared = Rc::clone(&self.mcp.shared);
        let wait_secs = options
            .wait_timeout_secs
            .unwrap_or(DEFAULT_EXECUTE_WAIT_TIMEOUT_SECS)
            .clamp(1, MAX_EXECUTE_WAIT_TIMEOUT_SECS);
        let wait_budget = Duration::from_secs(wait_secs);
        let started = cx.background_executor().now();
        let active_token = self.mcp.token();

        cx.spawn(async move |view, cx| {
            let mut last_output_gen = prev_progress.output_generation;
            let mut last_output_change = None;
            result.completed = Some(false);
            result.timed_out = Some(false);
            result.completion_source = Some("unverified".to_owned());
            result.hint = "Could not associate a shell exit with this submission.".to_owned();
            while !reply.is_canceled() {
                let timer = cx.background_executor().timer(EXEC_WAIT_POLL_STEP);
                if let Some(request) = &cancellation {
                    if request.while_active(timer).await.is_none() {
                        result.completion_source = Some("wait_cancelled".to_owned());
                        result.hint = "Command submitted. Waiting was cancelled. The command may still be running.".to_owned();
                        break;
                    }
                } else {
                    timer.await;
                }
                let now = cx.background_executor().now();
                let elapsed = now.saturating_duration_since(started);
                let state = cx
                    .update(|app| {
                        let read = pane.read(app);
                        if read.tag() != tag || !read.is_live()
                            || read.last_unreviewed_input() != input_at_submission {
                            return None;
                        }
                        let block = read.finished_command_block(expected);
                        Some((read.terminal_progress(), block))
                    })
                    .ok()
                    .flatten();
                result.duration_ms = Some(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));

                let Some((progress, block)) = state else {
                    break;
                };
                if let Some(block) = block {
                    // Matching an ID alone is insufficient when input was already
                    // buffered or a shell issued a different command.
                    if block.command != result.command.trim() {
                        break;
                    }
                    let (sliced, clipped) =
                        truncate_tail_utf8(&block.output, DEFAULT_BLOCK_MAX_OUTPUT_BYTES);
                    let scrubbed = redact_sensitive_text_with_secret(sliced, active_token.as_ref());
                    result.completed = Some(true);
                    result.exit_code = match block.status {
                        BlockStatus::Exited(code) => Some(code),
                        BlockStatus::Running | BlockStatus::Unknown => None,
                    };
                    result.output = Some(scrubbed.text);
                    result.output_truncated = Some(block.output_omitted || clipped);
                    result.redacted = scrubbed.redacted;
                    result.completion_source = Some("command_block".to_owned());
                    result.hint =
                        "Command finished (captured from shell command block).".to_owned();
                    if let Some(duration) = block.duration {
                        result.duration_ms =
                            Some(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));
                    }
                    break;
                }
                if elapsed >= wait_budget {
                    result.hint = "Wait timed out. The command may still be running.".to_owned();
                    result.completion_source = Some("timed_out".to_owned());
                    result.timed_out = Some(true);
                    break;
                }
                if progress.output_generation != last_output_gen {
                    last_output_gen = progress.output_generation;
                    last_output_change = Some(now);
                }
                if progress.block_generation == prev_progress.block_generation
                    && last_output_change.is_some_and(|changed| {
                        now.saturating_duration_since(changed) >= EXEC_WAIT_IDLE_SETTLE
                    })
                {
                    // Without matching shell markers there is no safe way to
                    // attribute a scrollback delta to this particular request.
                    result.completion_source = Some("output_idle".to_owned());
                    break;
                }
            }
            if let Some(id) = request_id {
                shared
                    .borrow_mut()
                    .running_commands
                    .retain(|(key, _)| *key != id);
                let _ = view.update(cx, |view, cx| {
                    view.broadcast_hub(HubBroadcast::McpUpdated, cx);
                    cx.notify();
                });
            }
            let _ = reply.send(Ok(result));
        })
        .detach();
    }

    fn mcp_create_note(
        &mut self,
        input: CreateNoteInput,
        cx: &mut Context<Self>,
    ) -> Result<McpNoteDetail, McpBackendError> {
        self.mcp_preflight_notes_enabled()?;
        let id = self
            .notes
            .create(input.title, input.tags, input.scope, input.body)
            .map_err(|error| match error {
                NoteSaveError::Problem(problem) => McpBackendError::InvalidInput {
                    reason: problem.to_string(),
                },
                NoteSaveError::Write(reason) => McpBackendError::Internal { reason },
            })?;
        self.note_data_changed(cx);
        self.mcp_notify_catalog_changed(false, true, true);
        self.ensure_selected_note();
        cx.notify();
        let note = self
            .notes
            .get(id)
            .ok_or_else(|| McpBackendError::Internal {
                reason: "created note could not be read back".to_owned(),
            })?;
        Ok(McpNoteDetail::from_note(note))
    }

    fn mcp_update_note(
        &mut self,
        input: UpdateNoteInput,
        cx: &mut Context<Self>,
    ) -> Result<McpNoteDetail, McpBackendError> {
        self.mcp_preflight_notes_enabled()?;
        let Some(id) = parse_note_id(&input.note_id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: input.note_id,
            });
        };
        let Some(existing_scope) = self.notes.get(id).map(|note| note.scope().clone()) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: input.note_id,
            });
        };
        self.notes
            .update(id, input.title, input.tags, existing_scope, input.body)
            .map_err(|error| match error {
                NoteSaveError::Problem(problem) => McpBackendError::InvalidInput {
                    reason: problem.to_string(),
                },
                NoteSaveError::Write(reason) => McpBackendError::Internal { reason },
            })?;
        self.note_data_changed(cx);
        self.mcp_notify_catalog_changed(false, true, true);
        cx.notify();
        let note = self
            .notes
            .get(id)
            .ok_or_else(|| McpBackendError::Internal {
                reason: "updated note could not be read back".to_owned(),
            })?;
        Ok(McpNoteDetail::from_note(note))
    }

    fn mcp_append_note(
        &mut self,
        note_id: &str,
        addition: &str,
        cx: &mut Context<Self>,
    ) -> Result<AppendNoteResult, McpBackendError> {
        self.mcp_preflight_notes_enabled()?;
        let Some(id) = parse_note_id(note_id) else {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        };
        if self.notes.get(id).is_none() {
            return Err(McpBackendError::NoteNotFound {
                note_id: note_id.to_owned(),
            });
        }
        self.notes
            .append_body(id, addition)
            .map_err(|error| match error {
                NoteSaveError::Problem(problem) => McpBackendError::InvalidInput {
                    reason: problem.to_string(),
                },
                NoteSaveError::Write(reason) => McpBackendError::Internal { reason },
            })?;
        self.note_data_changed(cx);
        self.mcp_notify_catalog_changed(false, true, true);
        cx.notify();
        let title = self
            .notes
            .get(id)
            .map(|note| note.title().to_owned())
            .unwrap_or_default();
        Ok(AppendNoteResult {
            note_id: note_id.to_owned(),
            title,
            appended_bytes: addition.len(),
        })
    }

    /// Resolves the live [`SharedSshTransport`] backing `session_id` without touching
    /// Vault credentials or `FileViews` UI state (R7, R11).
    fn mcp_resolve_sftp_transport(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> Result<(SharedSshTransport, TerminalSessionPreflight), McpBackendError> {
        let (_, pane, label) = self.resolve_live_terminal(session_id, cx)?;
        let Some(transport) = pane.read(cx).shared_ssh_transport() else {
            return Err(McpBackendError::SftpUnavailable {
                session_id: session_id.to_owned(),
                reason: "target session is not backed by an authenticated SSH transport".to_owned(),
            });
        };
        if !transport.is_alive() {
            return Err(McpBackendError::SftpUnavailable {
                session_id: session_id.to_owned(),
                reason: "SSH transport is no longer connected".to_owned(),
            });
        }
        Ok((
            transport,
            TerminalSessionPreflight {
                input_revision: pane.read(cx).input_revision(),
                session_tag: Some(pane.read(cx).tag()),
                label,
                is_alternate_screen: pane.read(cx).is_alternate_screen(),
            },
        ))
    }

    /// Preflights a saved host for `connect_host`, returning only desensitized metadata (R7, R11).
    fn mcp_preflight_connect_host(&self, host_id: &str) -> Result<McpHostSummary, McpBackendError> {
        let Some(id) = parse_host_id(host_id) else {
            return Err(McpBackendError::HostNotFound {
                host_id: host_id.to_owned(),
            });
        };
        let Some(record) = self.book.connection(id) else {
            return Err(McpBackendError::HostNotFound {
                host_id: host_id.to_owned(),
            });
        };
        McpHostSummary::for_review(&record, |id| self.book.connection(id))
    }

    /// Opens a saved host connection via Shellune's native local Vault/auth UI
    /// (`connect_saved_connection`), awaiting connection establishment and returning
    /// ONLY a desensitized [`McpSessionSummary`] with zero Vault credential exposure (R7, R11).
    fn mcp_connect_host_async(
        &mut self,
        host_id: &str,
        reply: oneshot::Sender<Result<McpSessionSummary, McpBackendError>>,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = parse_host_id(host_id) else {
            let _ = reply.send(Err(McpBackendError::HostNotFound {
                host_id: host_id.to_owned(),
            }));
            return;
        };
        if self.book.connection(id).is_none() {
            let _ = reply.send(Err(McpBackendError::HostNotFound {
                host_id: host_id.to_owned(),
            }));
            return;
        }

        let before_ids: HashSet<SessionId> = self
            .workspace
            .sessions()
            .items()
            .iter()
            .map(|session| session.id())
            .collect();

        // Launch strictly through Shellune's native local UI dialer so Vault unlock,
        // biometrics, host-key trust prompts, and interactive auth stay local (R11).
        self.connect_saved_connection(id, cx);
        cx.notify();

        let host_id_owned = host_id.to_owned();
        let active_token = self.mcp.token();
        let started = cx.background_executor().now();

        cx.spawn(async move |this, cx| {
            let mut tracked_session: Option<SessionId> = None;

            loop {
                if reply.is_canceled() {
                    return;
                }
                cx.background_executor().timer(CONNECT_HOST_POLL_STEP).await;
                if reply.is_canceled() {
                    return;
                }
                let elapsed = cx
                    .background_executor()
                    .now()
                    .saturating_duration_since(started);

                enum ConnectPoll {
                    Connected(Box<McpSessionSummary>),
                    Failed(String),
                    Waiting,
                }

                let poll = this.update(cx, |view, cx| {
                    // Locate the newly created session for `id` if not yet latched.
                    if tracked_session.is_none() {
                        for session in view.workspace.sessions().items() {
                            if before_ids.contains(&session.id()) {
                                continue;
                            }
                            let matches_host = match session.kind() {
                                SessionKind::Remote { host }
                                | SessionKind::Serial { host }
                                | SessionKind::Telnet { host }
                                | SessionKind::Rdp { host }
                                | SessionKind::Vnc { host } => *host == id,
                                SessionKind::Local { .. } => false,
                            };
                            if matches_host {
                                tracked_session = Some(session.id());
                                break;
                            }
                        }
                    }

                    if let Some(sid) = tracked_session {
                        let sid_str = sid.to_string();
                        if let Some(summary) = view
                            .mcp_list_sessions(cx)
                            .into_iter()
                            .find(|item| item.session_id == sid_str)
                            && summary.is_live
                        {
                            return ConnectPoll::Connected(Box::new(summary));
                        }
                        if let Some(session) = view.workspace.session(sid) {
                            match session.state() {
                                SessionState::Connected => {
                                    if let Some(summary) = view
                                        .mcp_list_sessions(cx)
                                        .into_iter()
                                        .find(|item| item.session_id == sid_str)
                                    {
                                        return ConnectPoll::Connected(Box::new(summary));
                                    }
                                }
                                SessionState::Failed(reason) => {
                                    let text = reason.to_string();
                                    let scrubbed = redact_sensitive_text_with_secret(
                                        &text,
                                        active_token.as_ref(),
                                    );
                                    return ConnectPoll::Failed(scrubbed.text);
                                }
                                SessionState::Disconnected(reason) => {
                                    let text = reason.to_string();
                                    let scrubbed = redact_sensitive_text_with_secret(
                                        &text,
                                        active_token.as_ref(),
                                    );
                                    return ConnectPoll::Failed(scrubbed.text);
                                }
                                SessionState::Closed => {
                                    return ConnectPoll::Failed(
                                        "session closed before becoming live".to_owned(),
                                    );
                                }
                                SessionState::Idle
                                | SessionState::Connecting
                                | SessionState::VerifyingHost
                                | SessionState::Authenticating => {}
                            }
                        } else {
                            return ConnectPoll::Failed(
                                "connection tab was closed before connecting".to_owned(),
                            );
                        }
                    } else if let Some(panel) = view.remote.as_ref()
                        && panel.host().id() == id
                    {
                        if let crate::app::remote::RemoteStatus::Failed(reason) = panel.status() {
                            let scrubbed = redact_sensitive_text_with_secret(
                                reason.reason(),
                                active_token.as_ref(),
                            );
                            return ConnectPoll::Failed(scrubbed.text);
                        }
                    } else if !view.showing_connection_form
                        && !view.has_blocking_modal(cx)
                        && elapsed >= Duration::from_secs(2)
                    {
                        return ConnectPoll::Failed(
                            "connection flow was dismissed before opening a session".to_owned(),
                        );
                    }

                    if elapsed >= CONNECT_HOST_WAIT_TIMEOUT {
                        return ConnectPoll::Failed(
                            "timed out waiting for host connection (complete any local Vault unlock or interactive authentication in Shellune)".to_owned(),
                        );
                    }
                    ConnectPoll::Waiting
                });

                match poll {
                    Ok(ConnectPoll::Connected(summary)) => {
                        let _ = reply.send(Ok(*summary));
                        return;
                    }
                    Ok(ConnectPoll::Failed(reason)) => {
                        let _ = reply.send(Err(McpBackendError::ConnectFailed {
                            host_id: host_id_owned,
                            reason,
                        }));
                        return;
                    }
                    Ok(ConnectPoll::Waiting) => {}
                    Err(_) => {
                        let _ = reply.send(Err(McpBackendError::Internal {
                            reason: "Shellune window closed while connecting to host".to_owned(),
                        }));
                        return;
                    }
                }
            }
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Shared Internal Tool Helpers for Built-in Troubleshooting Assistant (T8, R3)
    //
    // Exposes the exact same secret-redacted, bounded, Vault-isolated execution
    // backend used by `GpuiMcpBackend` so T8's built-in AI assistant reuses one
    // canonical security and implementation core.
    // -----------------------------------------------------------------------

    /// Lists desensitized saved hosts for the built-in AI assistant (R3, R11).
    #[allow(dead_code)]
    pub(super) fn internal_tool_list_hosts(
        &self,
        query: Option<String>,
        group: Option<String>,
    ) -> Vec<McpHostSummary> {
        self.mcp_list_hosts(query, group)
    }

    /// Lists open sessions (with real CWD and alternate-screen flags) across the workspace (R3).
    #[allow(dead_code)]
    pub(super) fn internal_tool_list_sessions(&self, cx: &Context<Self>) -> Vec<McpSessionSummary> {
        self.mcp_list_sessions(cx)
    }

    /// Reads bounded, secret-redacted terminal output from a live or disconnected pane (R3, R8).
    #[allow(dead_code)]
    pub(super) fn internal_tool_read_terminal_output(
        &self,
        session_id: &str,
        max_lines: usize,
        max_bytes: usize,
        cx: &Context<Self>,
    ) -> Result<McpTerminalOutput, McpBackendError> {
        let max_lines = max_lines.clamp(1, shellune_mcp::MAX_READ_MAX_LINES);
        let max_bytes = max_bytes.clamp(1, shellune_mcp::MAX_READ_MAX_BYTES);
        let readable =
            self.mcp_read_terminal_output_with_state(session_id, max_lines, max_bytes, cx)?;
        let token = self.mcp.token();
        let scrubbed = redact_sensitive_text_with_secret(&readable.output.text, token.as_ref());
        Ok(McpTerminalOutput {
            session_id: session_id.to_owned(),
            text: scrubbed.text,
            lines_returned: readable.output.lines_returned,
            total_lines: readable.output.total_lines,
            truncated: readable.output.truncated,
            max_lines_applied: max_lines,
            max_bytes_applied: max_bytes,
            is_live: readable.is_live,
            redacted: scrubbed.redacted,
        })
    }

    /// Reads bounded, secret-redacted OSC 133/633 command blocks from a live or disconnected pane (R3, R8).
    #[allow(dead_code)]
    pub(super) fn internal_tool_read_command_blocks(
        &self,
        session_id: &str,
        limit: usize,
        max_output_bytes: usize,
        cx: &Context<Self>,
    ) -> Result<McpCommandBlocksResponse, McpBackendError> {
        let limit = limit.clamp(1, shellune_mcp::MAX_COMMAND_BLOCKS_LIMIT);
        let max_output_bytes = max_output_bytes.clamp(1, shellune_mcp::MAX_BLOCK_MAX_OUTPUT_BYTES);
        let mut resp = self.mcp_read_command_blocks(session_id, limit, max_output_bytes, cx)?;
        let token = self.mcp.token();
        let mut any_redacted = false;
        for block in &mut resp.blocks {
            let cmd = redact_sensitive_text_with_secret(&block.command, token.as_ref());
            block.command = cmd.text;
            let out = redact_sensitive_text_with_secret(&block.output, token.as_ref());
            block.output = out.text;
            any_redacted |= cmd.redacted || out.redacted;
        }
        resp.redacted = any_redacted;
        Ok(resp)
    }

    /// Searches Runbook notes when the Notes module is enabled (R3).
    #[allow(dead_code)]
    pub(super) fn internal_tool_search_notes(
        &self,
        query: SearchNotesQuery,
    ) -> Result<McpNoteSearchResponse, McpBackendError> {
        self.mcp_search_notes(query)
    }

    /// Reads one Runbook note by ID when the Notes module is enabled (R3).
    #[allow(dead_code)]
    pub(super) fn internal_tool_get_note(
        &self,
        note_id: &str,
    ) -> Result<McpNoteDetail, McpBackendError> {
        self.mcp_get_note(note_id)
    }

    /// Lists read-only saved shortcut command snippets (R3).
    #[allow(dead_code)]
    pub(super) fn internal_tool_list_snippets(
        &self,
        query: Option<String>,
        tag: Option<String>,
        folder: Option<String>,
        limit: usize,
    ) -> Result<McpSnippetListResponse, McpBackendError> {
        self.mcp_list_snippets(query, tag, folder, limit)
    }

    /// Preflights a live terminal pane (including alternate-screen TUI status) for AI approval cards (R3, R8).
    #[allow(dead_code)]
    pub(super) fn internal_tool_preflight_terminal(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> Result<TerminalSessionPreflight, McpBackendError> {
        self.mcp_preflight_terminal_session_info(session_id, cx)
    }

    /// Preflights a live SSH SFTP session for AI approval cards (R3, R7).
    #[allow(dead_code)]
    pub(super) fn internal_tool_preflight_sftp(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> Result<String, McpBackendError> {
        self.mcp_resolve_sftp_transport(session_id, cx)
            .map(|(_, target)| target.label)
    }

    /// Preflights a saved host for AI `connect_host` approval cards (R3, R11).
    #[allow(dead_code)]
    pub(super) fn internal_tool_preflight_connect_host(
        &self,
        host_id: &str,
    ) -> Result<McpHostSummary, McpBackendError> {
        self.mcp_preflight_connect_host(host_id)
    }

    /// Inserts approved draft text into a live terminal without submitting Enter (R3).
    #[allow(dead_code)]
    pub(super) fn internal_tool_insert_terminal_text(
        &mut self,
        session_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<InsertTerminalResult, McpBackendError> {
        self.mcp_insert_terminal_text(session_id, text, cx)
    }

    /// Executes an approved command in a live terminal with optional wait-for-completion and redaction (R3, R7).
    #[allow(dead_code)]
    pub(super) fn internal_tool_execute_terminal_command(
        &mut self,
        session_id: &str,
        command: &str,
        options: ExecuteCommandOptions,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<ExecuteCommandResult, McpBackendError>> {
        let (tx, rx) = oneshot::channel();
        self.mcp_execute_terminal_command_async(session_id, command, options, None, tx, cx);
        rx
    }

    /// Creates an approved Runbook note (R3).
    #[allow(dead_code)]
    pub(super) fn internal_tool_create_note(
        &mut self,
        input: CreateNoteInput,
        cx: &mut Context<Self>,
    ) -> Result<McpNoteDetail, McpBackendError> {
        self.mcp_create_note(input, cx)
    }

    /// Updates an approved Runbook note (R3).
    #[allow(dead_code)]
    pub(super) fn internal_tool_update_note(
        &mut self,
        input: UpdateNoteInput,
        cx: &mut Context<Self>,
    ) -> Result<McpNoteDetail, McpBackendError> {
        self.mcp_update_note(input, cx)
    }

    /// Appends approved Markdown text to an existing Runbook note (R3).
    #[allow(dead_code)]
    pub(super) fn internal_tool_append_note(
        &mut self,
        note_id: &str,
        addition: &str,
        cx: &mut Context<Self>,
    ) -> Result<AppendNoteResult, McpBackendError> {
        self.mcp_append_note(note_id, addition, cx)
    }

    /// Opens an approved saved host via Shellune's native local Vault/auth UI (R3, R11).
    #[allow(dead_code)]
    pub(super) fn internal_tool_connect_host(
        &mut self,
        host_id: &str,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<McpSessionSummary, McpBackendError>> {
        let (tx, rx) = oneshot::channel();
        self.mcp_connect_host_async(host_id, tx, cx);
        rx
    }

    /// Lists a remote directory via multiplexed SFTP over `SharedSshTransport` (R3, R7, R11).
    #[allow(dead_code)]
    pub(super) fn internal_tool_sftp_list_dir(
        &self,
        session_id: &str,
        path: String,
        limit: usize,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpSftpListDirResult, McpBackendError>> {
        match self.mcp_resolve_sftp_transport(session_id, cx) {
            Ok((transport, _)) => spawn_sftp_operation(exec_sftp_list_dir(
                transport,
                session_id.to_owned(),
                path,
                limit,
            )),
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                rx
            }
        }
    }

    /// Reads a bounded, secret-redacted UTF-8 text file via multiplexed SFTP (R3, R7, R8, R11).
    #[allow(dead_code)]
    pub(super) fn internal_tool_sftp_read_file(
        &self,
        session_id: &str,
        path: String,
        max_bytes: usize,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpSftpReadFileResult, McpBackendError>> {
        let active_token = self.mcp.token();
        match self.mcp_resolve_sftp_transport(session_id, cx) {
            Ok((transport, _)) => spawn_sftp_operation(exec_sftp_read_file(
                transport,
                session_id.to_owned(),
                path,
                max_bytes,
                active_token,
                true,
            )),
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                rx
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn mcp_set_approval_edit_text_for_test(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        self.mcp
            .approval_edit_area
            .update(cx, |area, cx| area.replace_all(text, cx));
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn mcp_banner_has_expand_stop_for_test(&self, cx: &gpui::App) -> bool {
        self.mcp_banner_stops(cx).contains(&McpStop::ApprovalExpand)
    }

    #[cfg(test)]
    pub(crate) fn sanitize_diff_text_for_test(raw: &str, max_chars: usize) -> String {
        sanitize_diff_text(raw, max_chars)
    }

    /// Reads a bounded raw UTF-8 text file via multiplexed SFTP for `sftp_write_file`
    /// preflight line-diff computation (R7).
    pub(super) fn internal_tool_sftp_read_file_for_diff(
        &self,
        session_id: &str,
        path: String,
        max_bytes: usize,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpSftpReadFileResult, McpBackendError>> {
        match self.mcp_resolve_sftp_transport(session_id, cx) {
            Ok((transport, _)) => spawn_sftp_operation(exec_sftp_read_file(
                transport,
                session_id.to_owned(),
                path,
                max_bytes,
                None,
                false,
            )),
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                rx
            }
        }
    }

    /// Writes approved UTF-8 text to a remote file via multiplexed SFTP (R3, R7, R11).
    #[allow(dead_code)]
    pub(super) fn internal_tool_sftp_write_file(
        &self,
        session_id: &str,
        path: String,
        content: String,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpSftpWriteFileResult, McpBackendError>> {
        match self.mcp_resolve_sftp_transport(session_id, cx) {
            Ok((transport, _)) => spawn_sftp_operation(exec_sftp_write_file(
                transport,
                session_id.to_owned(),
                path,
                content,
            )),
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                rx
            }
        }
    }

    /// Uploads an approved local file via multiplexed SFTP (R3, R7, R11).
    #[allow(dead_code)]
    pub(super) fn internal_tool_sftp_upload_file(
        &self,
        session_id: &str,
        local_path: String,
        remote_path: String,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpSftpTransferResult, McpBackendError>> {
        match self.mcp_resolve_sftp_transport(session_id, cx) {
            Ok((transport, _)) => spawn_sftp_operation(exec_sftp_upload_file(
                transport,
                session_id.to_owned(),
                local_path,
                remote_path,
            )),
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                rx
            }
        }
    }

    /// Downloads an approved remote file via multiplexed SFTP (R3, R7, R11).
    #[allow(dead_code)]
    pub(super) fn internal_tool_sftp_download_file(
        &self,
        session_id: &str,
        remote_path: String,
        local_path: String,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpSftpTransferResult, McpBackendError>> {
        match self.mcp_resolve_sftp_transport(session_id, cx) {
            Ok((transport, _)) => spawn_sftp_operation(exec_sftp_download_file(
                transport,
                session_id.to_owned(),
                remote_path,
                local_path,
            )),
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                rx
            }
        }
    }

    /// Deletes an approved remote file or directory via multiplexed SFTP (R3, R7, R11).
    #[allow(dead_code)]
    pub(super) fn internal_tool_sftp_delete_path(
        &self,
        session_id: &str,
        path: String,
        recursive: bool,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpSftpDeleteResult, McpBackendError>> {
        match self.mcp_resolve_sftp_transport(session_id, cx) {
            Ok((transport, _)) => spawn_sftp_operation(exec_sftp_delete_path(
                transport,
                session_id.to_owned(),
                path,
                recursive,
            )),
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                rx
            }
        }
    }

    /// Renames or moves an approved remote path via multiplexed SFTP (R3, R7, R11).
    #[allow(dead_code)]
    pub(super) fn internal_tool_sftp_rename_path(
        &self,
        session_id: &str,
        from_path: String,
        to_path: String,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpSftpRenameResult, McpBackendError>> {
        match self.mcp_resolve_sftp_transport(session_id, cx) {
            Ok((transport, _)) => spawn_sftp_operation(exec_sftp_rename_path(
                transport,
                session_id.to_owned(),
                from_path,
                to_path,
            )),
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                rx
            }
        }
    }

    // -----------------------------------------------------------------------
    // Read-Only System Monitor Tools (R5, R9)
    // Shared between `GpuiMcpBackend` (Shellune MCP Server) and built-in AI.
    // Strictly zero remote writes; redacts sensitive text before returning.
    // -----------------------------------------------------------------------

    fn resolve_monitor_tool_session(
        &self,
        session_id: &str,
    ) -> Result<(SessionId, crate::app::monitor::MonitorSourceKind), McpBackendError> {
        let sid = parse_session_id(session_id).ok_or_else(|| McpBackendError::SessionNotFound {
            session_id: session_id.to_owned(),
        })?;
        if self.workspace.session(sid).is_none() || self.is_closed(sid) {
            return Err(McpBackendError::SessionNotFound {
                session_id: session_id.to_owned(),
            });
        }
        let kind = self
            .monitor_source_kind(sid)
            .ok_or_else(|| McpBackendError::InvalidInput {
                reason: format!(
                    "session '{session_id}' does not support system monitoring (only local and SSH sessions are supported)"
                ),
            })?;
        Ok((sid, kind))
    }

    /// Reads zero-invasive system monitor resource metrics for `session_id` (R5, R9).
    ///
    /// Uses cached snapshot data when available, or triggers a single bounded
    /// read-only probe when the session is connected and has no cached sample yet.
    pub(super) fn internal_tool_read_monitor_metrics(
        &mut self,
        session_id: &str,
        include_per_core: bool,
        include_disk_io: bool,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpMonitorMetricsResult, McpBackendError>> {
        let (sid, kind) = match self.resolve_monitor_tool_session(session_id) {
            Ok(resolved) => resolved,
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                return rx;
            }
        };

        if let Some(state) = self.monitor.get(sid)
            && let Some(snap) = state.latest_resource.as_ref()
        {
            let result = convert_monitor_metrics(
                session_id.to_owned(),
                snap,
                &state.latest_cpu_cores,
                &state.latest_disk_io,
                include_per_core,
                include_disk_io,
            );
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Ok(result));
            return rx;
        }

        let sid_owned = session_id.to_owned();
        match kind {
            crate::app::monitor::MonitorSourceKind::Ssh => {
                let Some(transport) = self
                    .pane_for(sid)
                    .and_then(|pane| pane.read(cx).shared_ssh_transport())
                else {
                    let (tx, rx) = oneshot::channel();
                    let _ = tx.send(Err(McpBackendError::SessionClosed {
                        session_id: sid_owned,
                    }));
                    return rx;
                };
                spawn_sftp_operation(async move {
                    let cancel = Cancel::new();
                    let sample = shellune_ssh::monitor::probe_resources_extended(
                        &transport,
                        Duration::from_secs(10),
                        Some(&cancel),
                    )
                    .await
                    .map_err(|err| McpBackendError::Internal {
                        reason: format!("monitor metrics probe failed: {err}"),
                    })?;
                    let mut sampler = ResourceSampler::default();
                    let extended = sampler.record_extended_sample(sample);
                    Ok(convert_monitor_metrics(
                        sid_owned,
                        &extended.base,
                        &extended.cpu_cores,
                        &extended.disk_io,
                        include_per_core,
                        include_disk_io,
                    ))
                })
            }
            crate::app::monitor::MonitorSourceKind::Local => {
                let local = self.monitor.local_monitor();
                spawn_sftp_operation(async move {
                    let extended =
                        tokio::task::spawn_blocking(move || local.sample_resources_extended())
                            .await
                            .map_err(|err| McpBackendError::Internal {
                                reason: format!("local monitor task failed: {err}"),
                            })?
                            .map_err(|err| McpBackendError::Internal {
                                reason: format!("local monitor probe failed: {err}"),
                            })?;
                    Ok(convert_monitor_metrics(
                        sid_owned,
                        &extended.base,
                        &extended.cpu_cores,
                        &extended.disk_io,
                        include_per_core,
                        include_disk_io,
                    ))
                })
            }
        }
    }

    /// Lists bounded, secret-redacted running processes for `session_id` (R5, R9).
    pub(super) fn internal_tool_list_monitor_processes(
        &mut self,
        session_id: &str,
        query: Option<String>,
        sort_by: McpMonitorProcessSort,
        limit: usize,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpMonitorProcessesResult, McpBackendError>> {
        let (sid, kind) = match self.resolve_monitor_tool_session(session_id) {
            Ok(resolved) => resolved,
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                return rx;
            }
        };
        let active_token = self.mcp.token();

        if let Some(state) = self.monitor.get(sid)
            && !state.processes.is_empty()
        {
            let captured_at_ms = state.last_updated_ms.unwrap_or_else(now_unix_ms);
            let result = convert_monitor_processes(
                session_id.to_owned(),
                captured_at_ms,
                &state.processes,
                query.as_deref(),
                sort_by,
                limit,
                active_token.as_ref(),
            );
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Ok(result));
            return rx;
        }

        let sid_owned = session_id.to_owned();
        match kind {
            crate::app::monitor::MonitorSourceKind::Ssh => {
                let Some(transport) = self
                    .pane_for(sid)
                    .and_then(|pane| pane.read(cx).shared_ssh_transport())
                else {
                    let (tx, rx) = oneshot::channel();
                    let _ = tx.send(Err(McpBackendError::SessionClosed {
                        session_id: sid_owned,
                    }));
                    return rx;
                };
                spawn_sftp_operation(async move {
                    let cancel = Cancel::new();
                    let processes = shellune_ssh::monitor::probe_processes(
                        &transport,
                        Duration::from_secs(10),
                        Some(&cancel),
                    )
                    .await
                    .map_err(|err| McpBackendError::Internal {
                        reason: format!("monitor process probe failed: {err}"),
                    })?;
                    Ok(convert_monitor_processes(
                        sid_owned,
                        now_unix_ms(),
                        &processes,
                        query.as_deref(),
                        sort_by,
                        limit,
                        active_token.as_ref(),
                    ))
                })
            }
            crate::app::monitor::MonitorSourceKind::Local => {
                let local = self.monitor.local_monitor();
                spawn_sftp_operation(async move {
                    let processes = tokio::task::spawn_blocking(move || local.sample_processes())
                        .await
                        .map_err(|err| McpBackendError::Internal {
                            reason: format!("local process monitor task failed: {err}"),
                        })?
                        .map_err(|err| McpBackendError::Internal {
                            reason: format!("local process monitor failed: {err}"),
                        })?;
                    Ok(convert_monitor_processes(
                        sid_owned,
                        now_unix_ms(),
                        &processes,
                        query.as_deref(),
                        sort_by,
                        limit,
                        active_token.as_ref(),
                    ))
                })
            }
        }
    }

    /// Reads containers, listening ports, and system services for `session_id` with
    /// per-module graceful degradation and secret redaction (R5, R9).
    pub(super) fn internal_tool_list_monitor_runtime(
        &mut self,
        session_id: &str,
        query: McpMonitorRuntimeQuery,
        cx: &Context<Self>,
    ) -> oneshot::Receiver<Result<McpMonitorRuntimeResult, McpBackendError>> {
        let (sid, kind) = match self.resolve_monitor_tool_session(session_id) {
            Ok(resolved) => resolved,
            Err(err) => {
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Err(err));
                return rx;
            }
        };
        let active_token = self.mcp.token();

        if let Some(state) = self.monitor.get(sid) {
            let has_cached_containers =
                !query.include_containers || state.container_overview.is_some();
            let has_cached_ports =
                !query.include_ports || !matches!(state.ports, MonitorModuleStatus::NotProbed);
            let has_cached_services = !query.include_services
                || !matches!(state.services, MonitorModuleStatus::NotProbed);
            let any_cached = state.container_overview.is_some()
                || !matches!(state.ports, MonitorModuleStatus::NotProbed)
                || !matches!(state.services, MonitorModuleStatus::NotProbed);
            if any_cached && has_cached_containers && has_cached_ports && has_cached_services {
                let captured_at_ms = state.last_updated_ms.unwrap_or_else(now_unix_ms);
                let result = convert_monitor_runtime(
                    session_id.to_owned(),
                    captured_at_ms,
                    &query,
                    state.container_overview.as_ref(),
                    Some(&state.container_runtime),
                    &state.ports,
                    &state.services,
                    active_token.as_ref(),
                );
                let (tx, rx) = oneshot::channel();
                let _ = tx.send(Ok(result));
                return rx;
            }
        }

        let sid_owned = session_id.to_owned();
        let cached_containers = self
            .monitor
            .get(sid)
            .and_then(|st| st.container_overview.clone());
        let cached_runtime = self
            .monitor
            .get(sid)
            .map(|st| st.container_runtime.clone())
            .unwrap_or_default();
        let cached_ports = self
            .monitor
            .get(sid)
            .map(|st| st.ports.clone())
            .unwrap_or(MonitorModuleStatus::NotProbed);
        let cached_services = self
            .monitor
            .get(sid)
            .map(|st| st.services.clone())
            .unwrap_or(MonitorModuleStatus::NotProbed);

        match kind {
            crate::app::monitor::MonitorSourceKind::Ssh => {
                let Some(transport) = self
                    .pane_for(sid)
                    .and_then(|pane| pane.read(cx).shared_ssh_transport())
                else {
                    if cached_containers.is_some()
                        || !matches!(cached_ports, MonitorModuleStatus::NotProbed)
                        || !matches!(cached_services, MonitorModuleStatus::NotProbed)
                    {
                        let captured_at_ms = self
                            .monitor
                            .get(sid)
                            .and_then(|st| st.last_updated_ms)
                            .unwrap_or_else(now_unix_ms);
                        let result = convert_monitor_runtime(
                            sid_owned,
                            captured_at_ms,
                            &query,
                            cached_containers.as_ref(),
                            Some(&cached_runtime),
                            &cached_ports,
                            &cached_services,
                            active_token.as_ref(),
                        );
                        let (tx, rx) = oneshot::channel();
                        let _ = tx.send(Ok(result));
                        return rx;
                    }
                    let (tx, rx) = oneshot::channel();
                    let _ = tx.send(Err(McpBackendError::SessionClosed {
                        session_id: sid_owned,
                    }));
                    return rx;
                };
                spawn_sftp_operation(async move {
                    let cancel = Cancel::new();
                    let timeout = Duration::from_secs(10);
                    let mut containers = cached_containers;
                    let mut runtime = cached_runtime;
                    let mut containers_err: Option<String> = None;
                    if query.include_containers && containers.is_none() {
                        match shellune_ssh::monitor::probe_containers(
                            &transport,
                            ContainerEnginePreference::Auto,
                            ContainerPrivilege::CurrentUser,
                            timeout,
                            Some(&cancel),
                        )
                        .await
                        {
                            Ok(overview) => {
                                let running_ids: Vec<String> = overview
                                    .containers
                                    .iter()
                                    .filter(|c| c.state.eq_ignore_ascii_case("running"))
                                    .map(|c| c.id.clone())
                                    .collect();
                                let id_refs: Vec<&str> =
                                    running_ids.iter().map(String::as_str).collect();
                                if let Ok(rt) =
                                    shellune_ssh::monitor::probe_container_runtime_details(
                                        &transport,
                                        overview.engine,
                                        overview.privilege,
                                        &id_refs,
                                        timeout,
                                        Some(&cancel),
                                    )
                                    .await
                                {
                                    runtime = rt;
                                }
                                containers = Some(overview);
                            }
                            Err(err) => {
                                containers_err = Some(err.to_string());
                            }
                        }
                    }
                    let ports = if query.include_ports
                        && matches!(cached_ports, MonitorModuleStatus::NotProbed)
                    {
                        match shellune_ssh::monitor::probe_ports(&transport, timeout, Some(&cancel))
                            .await
                        {
                            Ok(st) => st,
                            Err(err) => MonitorModuleStatus::from_monitor_error(&err),
                        }
                    } else {
                        cached_ports
                    };
                    let services = if query.include_services
                        && matches!(cached_services, MonitorModuleStatus::NotProbed)
                    {
                        match shellune_ssh::monitor::probe_services(
                            &transport,
                            timeout,
                            Some(&cancel),
                        )
                        .await
                        {
                            Ok(st) => st,
                            Err(err) => MonitorModuleStatus::from_monitor_error(&err),
                        }
                    } else {
                        cached_services
                    };
                    let mut result = convert_monitor_runtime(
                        sid_owned,
                        now_unix_ms(),
                        &query,
                        containers.as_ref(),
                        Some(&runtime),
                        &ports,
                        &services,
                        active_token.as_ref(),
                    );
                    if let Some(reason) = containers_err
                        && query.include_containers
                    {
                        result.containers_status = "unavailable".to_owned();
                        result.containers_reason = Some(reason);
                    }
                    Ok(result)
                })
            }
            crate::app::monitor::MonitorSourceKind::Local => {
                let local = self.monitor.local_monitor();
                spawn_sftp_operation(async move {
                    let timeout = Duration::from_secs(10);
                    let mut containers = cached_containers;
                    let mut runtime = cached_runtime;
                    let mut containers_err: Option<String> = None;
                    if query.include_containers && containers.is_none() {
                        match shellune_terminal::probe_local_containers(
                            ContainerEnginePreference::Auto,
                            timeout,
                        )
                        .await
                        {
                            Ok(overview) => {
                                let running_ids: Vec<String> = overview
                                    .containers
                                    .iter()
                                    .filter(|c| c.state.eq_ignore_ascii_case("running"))
                                    .map(|c| c.id.clone())
                                    .collect();
                                let id_refs: Vec<&str> =
                                    running_ids.iter().map(String::as_str).collect();
                                runtime = shellune_terminal::sysmon::probe_local_container_runtime_details(
                                    ContainerEnginePreference::Auto,
                                    &id_refs,
                                    timeout,
                                )
                                .await;
                                containers = Some(overview);
                            }
                            Err(err) => {
                                containers_err = Some(err.to_string());
                            }
                        }
                    }
                    let ports = if query.include_ports
                        && matches!(cached_ports, MonitorModuleStatus::NotProbed)
                    {
                        local.probe_ports(timeout).await
                    } else {
                        cached_ports
                    };
                    let services = if query.include_services
                        && matches!(cached_services, MonitorModuleStatus::NotProbed)
                    {
                        shellune_terminal::sysmon::probe_local_services(timeout).await
                    } else {
                        cached_services
                    };
                    let mut result = convert_monitor_runtime(
                        sid_owned,
                        now_unix_ms(),
                        &query,
                        containers.as_ref(),
                        Some(&runtime),
                        &ports,
                        &services,
                        active_token.as_ref(),
                    );
                    if let Some(reason) = containers_err
                        && query.include_containers
                    {
                        result.containers_status = "unavailable".to_owned();
                        result.containers_reason = Some(reason);
                    }
                    Ok(result)
                })
            }
        }
    }

    /// Records a redacted audit event (e.g. from External MCP Client dispatch) into both
    /// the in-memory Recent Activity buffer and device-local `mcp_audit.json` (R7).
    pub(super) fn mcp_record_external_audit(
        &mut self,
        event: McpAuditEvent,
        cx: &mut Context<Self>,
    ) {
        let record = audit_event_to_record(&event);
        let skip_disk_write = {
            let mut shared = self.mcp.shared.borrow_mut();
            shared.push_audit_event(event);
            shared.audit_read_problem.is_some()
        };
        if !skip_disk_write {
            let store = self.mcp.audit_store.clone();
            let shared = Rc::clone(&self.mcp.shared);
            cx.spawn(async move |view, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { store.append(record) })
                    .await;
                let _ = view.update(cx, |_this, cx| {
                    let next_warning = res.err().map(|e| e.to_string());
                    let mut guard = shared.borrow_mut();
                    if guard.audit_write_warning != next_warning {
                        guard.audit_write_warning = next_warning;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Ambient Topbar Status Indicator & Quick Popover (R7)
    // -----------------------------------------------------------------------

    /// Whether the ambient topbar MCP status indicator should be rendered: ONLY when
    /// running, reporting an error, or holding pending approvals (hidden when stopped & healthy).
    #[must_use]
    pub(super) fn mcp_topbar_visible(&self) -> bool {
        self.mcp_running() || self.mcp_visible_error().is_some() || self.mcp.has_pending_approvals()
    }

    /// Closes the ambient topbar MCP status popover if open; returns whether it was open.
    pub(super) fn close_mcp_status_popover(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.mcp.status_popover_open {
            return false;
        }
        self.mcp.status_popover_open = false;
        cx.notify();
        true
    }

    /// Compact ambient MCP status indicator in the topbar (`mcp.status_pill`).
    /// Hidden completely when MCP is stopped and healthy with zero pending approvals (R7).
    pub(super) fn mcp_topbar_indicator(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.mcp_topbar_visible() {
            return None;
        }
        let strings = copy::mcp_for(self.workspace.locale());
        let metrics = self.metrics();
        let pending = self.mcp.pending_approval_count();
        let has_error = self.mcp_visible_error().is_some();

        let (tone, label, tooltip) = if pending > 0 {
            let count = pending.to_string();
            (
                Tone::Warning,
                copy::fill(strings.topbar_status_pending, &[("count", &count)]),
                copy::fill(strings.topbar_tooltip_pending, &[("count", &count)]),
            )
        } else if has_error {
            (
                Tone::Danger,
                strings.topbar_status_error.to_owned(),
                strings.topbar_tooltip_error.to_owned(),
            )
        } else {
            (
                Tone::Positive,
                strings.topbar_status_running.to_owned(),
                strings.topbar_tooltip_running.to_owned(),
            )
        };

        let toggle = cx.listener(|this, _event: &ClickEvent, _window, cx| {
            this.mcp.status_popover_open = !this.mcp.status_popover_open;
            cx.notify();
        });

        match self.topbar_notice_form() {
            NoticeForm::Words => Some(
                div()
                    .id("mcp.status_pill")
                    .debug_selector(|| "mcp.status_pill".to_owned())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::HALF))
                    .h(metrics.compact_control_height())
                    .px(metrics.scale(spacing::TIGHT))
                    .mr(metrics.scale(spacing::HALF))
                    .rounded_full()
                    .bg(tone.chip_background())
                    .border_1()
                    .border_color(if self.mcp.status_popover_open {
                        theme::swatch(palette::FOCUS_RING)
                    } else {
                        theme::swatch(palette::BORDER)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                    .tooltip(components::tooltip(SharedString::from(tooltip)))
                    .child(components::status_dot(tone, metrics))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tone.text())
                            .child(SharedString::from(label)),
                    )
                    .on_click(toggle),
            ),
            NoticeForm::Icon | NoticeForm::Folded => Some(
                notice_icon("mcp.status_pill", Icon::Plug, tone, tooltip, metrics)
                    .when(self.mcp.status_popover_open, |btn| {
                        btn.bg(theme::swatch(palette::SURFACE_SELECTED))
                    })
                    .on_click(toggle),
            ),
        }
    }

    /// Lightweight quick-action popover anchored under the topbar MCP status pill (R7).
    pub(super) fn mcp_status_popover_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.mcp.status_popover_open || !self.mcp_topbar_visible() {
            return None;
        }
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        let running = self.mcp_running();
        let pending = self.mcp.pending_approval_count();
        let error = self.mcp_visible_error();
        let has_error = error.is_some();

        let (status_tone, status_label) = if pending > 0 {
            (Tone::Warning, strings.status_running)
        } else if error.is_some() && !running {
            (Tone::Danger, strings.status_error)
        } else if running {
            (Tone::Positive, strings.status_running)
        } else {
            (Tone::Neutral, strings.status_stopped)
        };

        let edge = metrics.scale(MCP_POPOVER_EDGE_MARGIN);
        let max_width = (viewport.width - edge - edge).max(metrics.scale(MCP_PORT_FIELD_WIDTH));
        let card_width = metrics.scale(MCP_POPOVER_WIDTH).min(max_width);

        let mut card = div()
            .id("mcp.status_popover")
            .debug_selector(|| "mcp.status_popover".to_owned())
            .w(card_width)
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .p(metrics.scale(spacing::SNUG))
            .rounded(metrics.scale(radius::MEDIUM))
            .bg(theme::swatch(palette::OVERLAY))
            .border_1()
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .shadow(Elevation::Overlay.shadows())
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.scale(spacing::TIGHT))
                            .min_w_0()
                            .child(components::status_dot(status_tone, metrics))
                            .child(
                                div()
                                    .text_size(metrics.label_size())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(SharedString::from(strings.popover_title)),
                            ),
                    )
                    .child(components::chip(status_label, status_tone, metrics)),
            );

        if let Some(progress) = self.mcp_command_progress() {
            card = card.child(progress);
        }
        if let Some(err) = error {
            card = card.child(Self::mcp_notice(
                Tone::Danger,
                err,
                "mcp.popover.error",
                metrics,
            ));
        }

        if let Some(url) = self.mcp_endpoint_url() {
            let copied = self.is_copied_feedback("mcp.popover.copy_url");
            let copy_btn = if copied {
                components::compact_button("", Variant::Ghost, metrics)
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .text_color(theme::swatch(palette::POSITIVE))
                    .child(icons::icon(
                        Icon::Check,
                        metrics.small_icon_size(),
                        theme::swatch(palette::POSITIVE),
                    ))
                    .child(copy::shared_for(locale).copied_short)
            } else {
                components::compact_button(strings.copy_url, Variant::Ghost, metrics)
            };
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .min_w_0()
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(metrics.scale(radius::SMALL))
                    .bg(theme::swatch(palette::SURFACE))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .debug_selector(|| "mcp.popover.endpoint".to_owned())
                            .child(SharedString::from(url)),
                    )
                    .child(
                        copy_btn
                            .id("mcp.popover.copy_url")
                            .debug_selector(|| "mcp.popover.copy_url".to_owned())
                            .flex_none()
                            .on_click(cx.listener(|view, _event, _window, cx| {
                                view.mcp_copy_popover_endpoint_url(cx);
                            })),
                    ),
            );
        }

        let active_clients = if running {
            self.mcp.active_sessions()
        } else {
            Vec::new()
        };
        let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(self.workspace.locale());
        if !active_clients.is_empty() {
            let count_label = copy::fill(
                strings.clients_count,
                &[("count", &active_clients.len().to_string())],
            );
            let mut groups: Vec<(String, Vec<&_>)> = Vec::new();
            for session in &active_clients {
                let label = session.display_label();
                if let Some((_, members)) = groups.iter_mut().find(|(name, _)| name == &label) {
                    members.push(session);
                } else {
                    groups.push((label, vec![session]));
                }
            }
            let total_groups = groups.len();
            let mut clients_box = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .pt(metrics.scale(spacing::HAIRLINE))
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER))
                .debug_selector(|| "mcp.popover.clients".to_owned())
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(SharedString::from(count_label)),
                );
            for (idx, (label, members)) in groups.into_iter().take(4).enumerate() {
                let count = members.len();
                let sids: Vec<String> = members.iter().map(|m| m.session_id.clone()).collect();
                let revoke_label = label.clone();
                let btn_label = if count > 1 {
                    redesign.clients_revoke_all
                } else {
                    strings.clients_revoke
                };
                clients_box = clients_box.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::TIGHT))
                        .debug_selector(move || format!("mcp.popover.client.{idx}"))
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(metrics.scale(spacing::HAIRLINE))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(SharedString::from(label)),
                                )
                                .when(count > 1, |row| {
                                    row.child(
                                        components::settings_pill_badge(
                                            format!("×{count}"),
                                            Tone::Neutral,
                                            metrics,
                                        )
                                        .flex_none(),
                                    )
                                }),
                        )
                        .child(
                            components::compact_button(btn_label, Variant::Ghost, metrics)
                                .id(SharedString::from(format!(
                                    "mcp.popover.client.revoke.{idx}"
                                )))
                                .debug_selector(move || format!("mcp.popover.client.revoke.{idx}"))
                                .flex_none()
                                .on_click(cx.listener(move |view, _event, _window, cx| {
                                    if sids.len() == 1 {
                                        view.mcp_revoke_client_session(
                                            sids[0].clone(),
                                            revoke_label.clone(),
                                            cx,
                                        );
                                    } else {
                                        view.mcp_revoke_client_group(
                                            sids.clone(),
                                            revoke_label.clone(),
                                            cx,
                                        );
                                    }
                                })),
                        ),
                );
            }
            if total_groups > 4 {
                clients_box = clients_box.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "mcp.popover.clients.more".to_owned())
                        .child(copy::fill(
                            redesign.popover_more_clients,
                            &[("count", &(total_groups - 4).to_string())],
                        )),
                );
            }
            card = card.child(clients_box);
        }

        if pending > 0 {
            let pending_label = copy::fill(
                strings.popover_pending_count,
                &[("count", &pending.to_string())],
            );
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        components::chip(pending_label, Tone::Warning, metrics)
                            .debug_selector(|| "mcp.popover.pending".to_owned()),
                    )
                    .child(
                        components::compact_button(
                            strings.popover_review_approval,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("mcp.popover.focus_approval")
                        .debug_selector(|| "mcp.popover.focus_approval".to_owned())
                        .on_click(cx.listener(
                            |view, _event, window, cx| {
                                view.mcp.status_popover_open = false;
                                view.mcp_focus_banner(window, cx);
                            },
                        )),
                    ),
            );
        }

        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .pt(metrics.scale(spacing::HAIRLINE))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(
                        components::compact_button(
                            strings.popover_open_settings,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("mcp.popover.open_settings")
                        .debug_selector(|| "mcp.popover.open_settings".to_owned())
                        .on_click(cx.listener(
                            |view, _event, window, cx| {
                                view.mcp.status_popover_open = false;
                                view.open_mcp_settings(window, cx);
                            },
                        )),
                    )
                    .child(
                        components::compact_button(
                            redesign.manage_permissions,
                            Variant::Ghost,
                            metrics,
                        )
                        .id("mcp.popover.permissions")
                        .debug_selector(|| "mcp.popover.permissions".to_owned())
                        .on_click(cx.listener(
                            |view, _event, window, cx| {
                                view.mcp.status_popover_open = false;
                                view.open_tool_permissions(window, cx);
                            },
                        )),
                    ),
            );
        if has_error && self.mcp_enabled() && !running {
            actions = actions.child(
                components::compact_button(redesign.popover_retry, Variant::Secondary, metrics)
                    .id("mcp.popover.retry")
                    .debug_selector(|| "mcp.popover.retry".to_owned())
                    .on_click(cx.listener(|view, _event, _window, cx| {
                        view.mcp.status_popover_open = false;
                        view.mcp_start_server(cx);
                    })),
            );
        }
        if running || self.mcp_enabled() {
            actions = actions.child(
                components::compact_button(strings.popover_stop_server, Variant::Danger, metrics)
                    .id("mcp.popover.stop_server")
                    .debug_selector(|| "mcp.popover.stop_server".to_owned())
                    .on_click(cx.listener(|view, _event, _window, cx| {
                        view.mcp.status_popover_open = false;
                        view.set_mcp_enabled(false, cx);
                    })),
            );
        }
        card = card.child(actions);

        let top = metrics.header_height() + metrics.scale(spacing::HAIRLINE);
        Some(
            div()
                .absolute()
                .inset_0()
                .child(
                    div()
                        .id("mcp.status_popover.backdrop")
                        .debug_selector(|| "mcp.status_popover.backdrop".to_owned())
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_any_mouse_down(cx.listener(|view, _event, _window, cx| {
                            view.close_mcp_status_popover(cx);
                        })),
                )
                .child(div().absolute().top(top).right(edge).child(card)),
        )
    }

    // -----------------------------------------------------------------------
    // Non-Blocking Window Approval Banner (R8)
    // -----------------------------------------------------------------------

    /// Seconds left on the currently displayed approval and whether they are few enough
    /// to warn, as the banner's countdown shows them.
    fn mcp_front_approval_countdown(&self, cx: &Context<Self>) -> Option<(u64, bool)> {
        #[cfg(feature = "ui-capture")]
        if let Some(left) = self.mcp.capture_approval_seconds_left {
            return Some((left, left <= APPROVAL_URGENT_SECS));
        }
        let (request_id, timeout_secs) = self.mcp.with_displayed_approval(|_, pending, _| {
            let req = pending.request();
            (req.request_id, req.timeout_secs)
        })?;
        let left = self.mcp_approval_seconds_left(request_id, timeout_secs, cx);
        Some((left, left <= APPROVAL_URGENT_SECS))
    }

    /// Unfolds or folds the long content of the displayed approval.
    fn mcp_toggle_approval_expanded(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        self.mcp.approval_expanded = if self.mcp.approval_expanded == Some(request_id) {
            None
        } else {
            Some(request_id)
        };
        cx.notify();
    }

    /// Steps through queued approval requests (`delta` = `-1` for previous, `+1` for next) (R8).
    fn mcp_select_approval_delta(&mut self, delta: isize, cx: &mut Context<Self>) {
        let next_id = {
            let shared = self.mcp.shared.borrow();
            let len = shared.pending_approvals.len();
            if len <= 1 {
                return;
            }
            let current = self
                .mcp
                .selected_approval
                .and_then(|sel| {
                    shared
                        .pending_approvals
                        .iter()
                        .position(|p| p.request_id() == sel)
                })
                .unwrap_or(0);
            let next = (current as isize + delta).rem_euclid(len as isize) as usize;
            shared.pending_approvals.get(next).map(|p| p.request_id())
        };
        if let Some(next_id) = next_id {
            if self.mcp.approval_edit_request != Some(next_id) {
                self.mcp.approval_edit_request = None;
            }
            if self.mcp.selected_approval != Some(next_id) {
                self.mcp
                    .approval_deny_reason_field
                    .update(cx, |field, cx| field.set_text("", cx));
            }
            self.mcp.approval_grants_open = None;
            self.mcp.approval_recheck = None;
            self.mcp.selected_approval = Some(next_id);
            if self.mcp.approval_key_front.is_some() {
                self.mcp.approval_key_front = Some(next_id);
            }
        }
        cx.notify();
    }

    /// Rejects EVERY queued pending MCP approval at once (strictly NO Approve-all — R8, R10).
    pub fn mcp_reject_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let drained: Vec<shellune_mcp::PendingApproval> = {
            let mut shared = self.mcp.shared.borrow_mut();
            let list: Vec<_> = shared.pending_approvals.drain(..).collect();
            for pending in &list {
                shared.remember_settled(pending.request_id());
            }
            list
        };
        let count = drained.len();
        if count == 0 {
            return;
        }
        let was_focused = self.mcp_focused_banner_stop_with_cx(window, cx).is_some();
        let mut rejected = 0usize;
        for pending in drained {
            if pending.deny(Some("rejected all by user in Shellune window".to_owned())) {
                rejected += 1;
            }
        }
        self.mcp.approval_edit_request = None;
        self.mcp.approval_edited_for = None;
        self.mcp
            .approval_edit_area
            .update(cx, |area, cx| area.replace_all("", cx));
        self.mcp
            .approval_deny_reason_field
            .update(cx, |field, cx| field.set_text("", cx));
        self.mcp.approval_deny_reason_open = None;
        self.mcp.deny_menu.close();
        self.mcp.forget_settled_approvals();
        let strings = copy::mcp_for(self.workspace.locale());
        let label = copy::fill(
            strings.toast_rejected_all,
            &[("count", &rejected.max(count).to_string())],
        );
        self.toast(Tone::Neutral, label, None, cx);
        if was_focused {
            self.mcp_leave_banner(window, cx);
        }
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
        cx.notify();
    }

    /// Report success in place so copying does not cover a pending decision or a note draft.
    pub(super) fn copy_approval_content(
        &mut self,
        key: &str,
        content: String,
        cx: &mut Context<Self>,
    ) {
        if self.write_verified_clipboard(content, cx) {
            self.mark_copied_feedback(key.to_owned(), cx);
        }
    }

    /// Jumps to the target terminal session referenced by an approval prompt, activating
    /// the owning sibling window when the session lives in another Shellune window, and
    /// closing non-dirty modals when needed so the user can inspect the live terminal
    /// before deciding (R5, R8).
    ///
    /// Never moves focus into a hidden terminal behind an open blocking modal or dirty draft:
    /// a dirty Runbook Note editor triggers its discard prompt instead, and any other blocking
    /// modal (e.g. host/connection dialog) aborts the jump cleanly.
    fn mcp_jump_to_session(
        &mut self,
        raw_session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session_id) = parse_session_id(raw_session_id) else {
            return;
        };
        if self.workspace.tab_of_session(session_id).is_some() {
            self.mcp_jump_to_local_session(session_id, window, cx);
            return;
        }
        // Session lives in a sibling window: raise and activate that window cleanly (R8).
        if let Some((target_wid, target_handle)) = AppHub::find_session_owner_for_root(
            self.window_id,
            self.store.root(),
            raw_session_id,
            cx,
        ) {
            self.mcp.status_popover_open = false;
            cx.defer(move |cx| {
                let _ = target_handle.update(cx, |view, window, cx| {
                    window.deminiaturize_window();
                    window.activate_window();
                    view.mcp_jump_to_local_session(session_id, window, cx);
                });
                AppHub::note_window_active(target_wid, cx);
            });
        }
    }

    fn mcp_jump_to_local_session(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.tab_of_session(session_id).is_none() {
            return;
        }
        self.mcp.status_popover_open = false;
        if self.tool == Some(super::shell::Tool::Notes)
            && self
                .notes_panel
                .editor
                .as_ref()
                .is_some_and(|editor| editor.is_dirty(cx))
        {
            self.notes_leave_editor(crate::app::notes::LeaveEditor::CloseTool, cx);
            return;
        }
        if self.palette.is_some() {
            self.close_palette(window, cx);
        }
        if let Some(tool) = self.tool {
            if tool == super::shell::Tool::Notes {
                self.notes_panel.editor = None;
                self.notes_panel.reset_transient();
            } else if tool == super::shell::Tool::Ai {
                self.ai_reset_transient_ui();
                self.drop_ai_pickers();
            }
            self.tool = None;
            self.markdown_selection.clear();
            self.remember_tool_focus_pending = false;
        }
        if self.has_blocking_modal(cx) {
            cx.notify();
            return;
        }
        self.activate_in(session_id, window, cx);
        cx.notify();
    }

    /// Toggles the inline read-only preview of the target note for `AppendNote` approvals (R8).
    fn mcp_toggle_approval_note_preview(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        self.mcp.approval_note_preview = if self.mcp.approval_note_preview == Some(request_id) {
            None
        } else {
            Some(request_id)
        };
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Keyboard Stops: Visible Focus, Tab Order, Enter/Space (R4, R5)
    // -----------------------------------------------------------------------

    /// The focus handle of one stop. Input-field stops delegate to their field's own
    /// focus handle; the switch uses the settings search target handle while one exists.
    fn mcp_focus_handle(&self, stop: McpStop, cx: &mut Context<Self>) -> FocusHandle {
        match stop {
            McpStop::Port => return self.mcp.port_field.read(cx).focus_handle().clone(),
            McpStop::Timeout => return self.mcp.timeout_field.read(cx).focus_handle().clone(),
            McpStop::AuditFilter => {
                return self.mcp.audit_filter_field.read(cx).focus_handle().clone();
            }
            McpStop::ApprovalEditInput => {
                return self.mcp.approval_edit_area.read(cx).focus_handle().clone();
            }
            McpStop::ApprovalDenyReason => {
                return self
                    .mcp
                    .approval_deny_reason_field
                    .read(cx)
                    .focus_handle()
                    .clone();
            }
            McpStop::Enabled => {
                if let Some(handle) = self.settings_target_focus("settings.mcp.enabled") {
                    return handle;
                }
            }
            _ => {}
        }
        self.mcp
            .focus
            .get_or_init(|| (0..McpStop::COUNT).map(|_| cx.focus_handle()).collect())[stop.slot()]
        .clone()
    }

    /// Whether the advanced port, timeout, and token section is drawn unfolded: on request,
    /// and always while something in it needs an answer or reports a problem.
    fn mcp_advanced_shown(&self, cx: &gpui::App) -> bool {
        self.mcp.advanced_open || self.mcp_advanced_held(cx)
    }

    /// Whether something in the advanced section needs an answer or reports a
    /// problem, which holds the section open: the heading then says so and is not a
    /// toggle, since a press could not fold it.
    fn mcp_advanced_held(&self, cx: &gpui::App) -> bool {
        self.mcp.token_rotate_confirm
            || self.mcp.token_warning().is_some()
            || self.mcp_port_field_value(cx).is_none()
            || self.mcp_timeout_field_value(cx).is_none()
    }

    /// The settings page's stops in Tab order, as they are drawn right now; a disabled
    /// control is not a stop. Covers status switch, endpoint copy, ephemeral-port quick
    /// fix, preset tabs, protocol/token-mode switches, client actions, advanced section
    /// (port, timeout, token), and audit filter/export/clear (R4, R8, R9).
    fn mcp_settings_stops(&self, cx: &gpui::App) -> Vec<McpStop> {
        let running = self.mcp_running();
        let mut stops = vec![McpStop::Enabled];
        if running {
            stops.push(McpStop::CopyUrl);
            if self.mcp.settings().port == 0 {
                stops.extend([McpStop::PortEphemeralFix, McpStop::PortEphemeralCustom]);
            }
        }
        let enabled = self.mcp_enabled();
        if enabled {
            stops.push(McpStop::ClientPicker);
            if matches!(
                self.mcp.client_preset,
                McpClientPreset::GenericHttp | McpClientPreset::GenericStdio
            ) {
                stops.extend([McpStop::PresetGenericHttp, McpStop::PresetGenericStdio]);
            }
            stops.extend([McpStop::PresetTokenModeEnv, McpStop::PresetTokenModeInline]);
        }
        if running {
            stops.push(McpStop::CopyPreset);
            if !matches!(self.mcp.probe_state, McpProbeState::Testing) {
                stops.push(McpStop::TestEndpoint);
            }
        }
        if !self.mcp_advanced_held(cx) {
            stops.push(McpStop::Advanced);
        }
        if self.mcp_advanced_shown(cx) {
            stops.push(McpStop::Port);
            if self.mcp_port_apply_enabled(cx) {
                stops.push(McpStop::PortApply);
            }
            stops.push(McpStop::PortAuto);
            stops.push(McpStop::Timeout);
            if self.mcp_timeout_apply_enabled(cx) {
                stops.push(McpStop::TimeoutApply);
            }
            stops.push(McpStop::TimeoutDefault);
            if self.mcp.token().is_some() {
                stops.extend([McpStop::TokenReveal, McpStop::TokenCopy]);
            }
            stops.push(McpStop::TokenRotate);
            if self.mcp.token_rotate_confirm {
                stops.extend([McpStop::RotateConfirm, McpStop::RotateCancel]);
            }
        }
        if enabled {
            stops.push(McpStop::Tools);
        }
        stops.push(McpStop::Audit);
        if self.mcp.audit_open && !self.mcp.shared.borrow().audit_events.is_empty() {
            stops.push(McpStop::AuditFilter);
            if !self.mcp_filtered_audit_events(cx).is_empty() {
                stops.extend([McpStop::AuditExportJson, McpStop::AuditExportCsv]);
            }
            stops.push(McpStop::AuditClear);
        }
        stops
    }

    /// The approval card's stops in Tab order: queue prev/next, clickable target,
    /// edit/copy/expand, inline editor (when open), the rejection reason (once asked for
    /// from Reject's menu), Reject, Reject's menu, then Approve - so F6 landing on Reject
    /// puts Approve two Tabs away and leaves past Approve (R8, ADR-4).
    fn mcp_banner_stops(&self, cx: &gpui::App) -> Vec<McpStop> {
        let edit_request = self.mcp.approval_edit_request;
        let Some((
            request_id,
            has_clickable_target,
            editable,
            original_long,
            sftp_preview,
            has_content,
            total,
        )) = self.mcp.with_displayed_approval(|_, displayed, total| {
            let req = displayed.request();
            let clickable_target = matches!(
                req.operation,
                ApprovalOperation::InsertTerminalText { .. }
                    | ApprovalOperation::ExecuteTerminalCommand { .. }
                    | ApprovalOperation::AppendNote { .. }
                    | ApprovalOperation::UpdateNote { .. }
                    | ApprovalOperation::SftpWriteFile { .. }
                    | ApprovalOperation::SftpUploadFile { .. }
                    | ApprovalOperation::SftpDownloadFile { .. }
                    | ApprovalOperation::SftpDeletePath { .. }
                    | ApprovalOperation::SftpRenamePath { .. }
            );
            let editable = approval_operation_is_editable(&req.operation);
            let editing_req = edit_request == Some(req.request_id);
            let original_long = approval_has_long_preview(
                req.operation.full_content(),
                displayed.sftp_write_diff(),
                editing_req,
            );
            (
                req.request_id,
                clickable_target,
                editable,
                original_long,
                displayed.sftp_write_preview().cloned(),
                !matches!(req.operation, ApprovalOperation::ConnectHost { .. }),
                total,
            )
        })
        else {
            return Vec::new();
        };
        let editing = edit_request == Some(request_id);
        let long_content = if editable && self.mcp.approval_edited_for == Some(request_id) {
            let edited_text = self.mcp.approval_edit_area.read(cx).text();
            let edited_diff = sftp_preview
                .as_ref()
                .map(|preview| preview.recompute(edited_text));
            approval_has_long_preview(edited_text, edited_diff.as_ref(), editing)
        } else {
            original_long
        };
        let mut stops = Vec::new();
        if total > 1 {
            stops.extend([McpStop::ApprovalPrev, McpStop::ApprovalNext]);
        }
        if has_clickable_target && self.mcp.approval_minimized != Some(request_id) {
            stops.push(McpStop::ApprovalTarget);
        }
        stops.push(McpStop::ApprovalToggle);
        if self.mcp.approval_minimized == Some(request_id) {
            return stops;
        }
        if editable {
            stops.push(McpStop::ApprovalEdit);
        }
        if has_content {
            stops.push(McpStop::ApprovalCopy);
        }
        if has_content && long_content && !editing {
            stops.push(McpStop::ApprovalExpand);
        }
        if editing {
            stops.push(McpStop::ApprovalEditInput);
        }
        stops.push(McpStop::ApprovalGrants);
        if self.mcp.approval_grants_open == Some(request_id) {
            stops.push(McpStop::ApprovalManage);
            if self.mcp.with_displayed_approval(|_, pending, _| {
                let op = &pending.request().operation;
                let updated = (self.mcp.approval_edited_for == Some(request_id))
                    .then(|| build_edited_payload(op, self.mcp.approval_edit_area.read(cx).text()))
                    .flatten()
                    .and_then(|e| op.apply_edit(&e).ok());
                !assess_approval_risk_with_context(
                    updated.as_ref().unwrap_or(op),
                    pending.context(),
                )
                .is_high()
                    && shellune_core::tool_policy::Capability::for_tool(op.tool_name()).is_some()
            }) == Some(true)
            {
                stops.push(McpStop::ApprovalAlways);
            }
        }
        if self.mcp.approval_deny_reason_open == Some(request_id) {
            stops.push(McpStop::ApprovalDenyReason);
        }
        stops.extend([
            McpStop::ApprovalDeny,
            McpStop::ApprovalDenyMenu,
            McpStop::ApprovalApprove,
        ]);
        stops
    }

    /// Moves the keyboard from `from` to the next stop (or the previous one with `back`).
    /// The settings page wraps around and Escape leaves it as on every settings page;
    /// past either end of the banner the keyboard goes back to the work it came from.
    fn mcp_step_focus(
        &mut self,
        from: McpStop,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let in_banner = from.in_banner();
        let stops = if in_banner {
            self.mcp_banner_stops(cx)
        } else {
            self.mcp_settings_stops(cx)
        };
        let len = stops.len();
        let next = match stops.iter().position(|stop| *stop == from) {
            _ if len == 0 => None,
            Some(at) if in_banner => {
                if back {
                    at.checked_sub(1)
                } else {
                    (at + 1 < len).then_some(at + 1)
                }
            }
            Some(at) => Some(if back {
                (at + len - 1) % len
            } else {
                (at + 1) % len
            }),
            None => Some(0),
        };
        match next.map(|index| stops[index]) {
            Some(stop) => {
                let handle = self.mcp_focus_handle(stop, cx);
                window.focus(&handle);
            }
            None => self.mcp_leave_banner(window, cx),
        }
        cx.notify();
    }

    /// The banner stop that holds the keyboard, if one does.
    pub(super) fn mcp_focused_banner_stop(&self, window: &Window) -> Option<McpStop> {
        if let Some(handles) = self.mcp.focus.get() {
            for &stop in McpStop::BANNER_STOPS {
                if !matches!(
                    stop,
                    McpStop::ApprovalEditInput | McpStop::ApprovalDenyReason
                ) && handles[stop.slot()].is_focused(window)
                {
                    return Some(stop);
                }
            }
        }
        None
    }

    /// Banner stop check including input-field stops (`ApprovalEditInput`, `ApprovalDenyReason`).
    pub(super) fn mcp_focused_banner_stop_with_cx(
        &self,
        window: &Window,
        cx: &gpui::App,
    ) -> Option<McpStop> {
        if self
            .mcp
            .approval_edit_area
            .read(cx)
            .focus_handle()
            .is_focused(window)
        {
            return Some(McpStop::ApprovalEditInput);
        }
        if self
            .mcp
            .approval_deny_reason_field
            .read(cx)
            .focus_handle()
            .is_focused(window)
        {
            return Some(McpStop::ApprovalDenyReason);
        }
        self.mcp_focused_banner_stop(window)
    }

    /// Gives the banner the keyboard on its safe answer, Reject, and notes which
    /// request the keyboard is looking at. Where the keyboard came from is kept, so
    /// leaving the banner hands it back there (including back into an open modal).
    fn mcp_focus_banner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request_id) = self.mcp.displayed_approval_id() else {
            return;
        };
        if self.mcp_focused_banner_stop_with_cx(window, cx).is_none() {
            self.mcp.banner_return = window.focused(cx);
        }
        self.mcp.approval_minimized = None;
        self.mcp.approval_key_front = Some(request_id);
        let deny = self.mcp_focus_handle(McpStop::ApprovalDeny, cx);
        window.focus(&deny);
        cx.notify();
    }

    /// Hands the keyboard back from the banner to the work it came from: the control
    /// (terminal, form field, or open modal control) that had it before, falling back
    /// to [`Self::restore_focus`] when none was saved.
    pub(super) fn mcp_leave_banner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp.deny_menu.close();
        self.mcp.approval_key_front = None;
        match self.mcp.banner_return.take() {
            Some(handle) => window.focus(&handle),
            None => self.restore_focus(window, cx),
        }
        cx.notify();
    }

    /// The region step between the work (including an open modal) and a waiting approval
    /// (`mcp.approval_focus` / `mcp.approval_focus_prev`, default F6 / Shift+F6):
    /// from anywhere else it brings the keyboard to the banner's Reject, and from the
    /// banner it hands the keyboard back. It never answers a request. Returns whether
    /// the key was used (ignored while capturing a keybinding or when nothing waits).
    pub(super) fn mcp_region_step(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.mcp.has_pending_approvals()
            || !self.mcp_owns_approval_banner(cx)
            || self.key_capture.is_some()
        {
            return false;
        }
        if self.mcp_focused_banner_stop_with_cx(window, cx).is_some() {
            self.mcp_leave_banner(window, cx);
        } else {
            self.mcp_focus_banner(window, cx);
        }
        true
    }

    /// Keeps the keyboard from being stranded on a banner control that is no longer
    /// drawn. Run before each frame: when the banner went away under the keyboard (a
    /// timeout, a stop or disable, Notes being turned off, a pointer answer) the
    /// keyboard goes back to the work; when the banner now shows a request that has no
    /// such control, it lands on that request's Reject without counting it as read.
    pub(super) fn mcp_settle_banner_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_stale_rejection_draft(cx);
        let Some(stop) = self.mcp_focused_banner_stop_with_cx(window, cx) else {
            return;
        };
        if self.mcp_owns_approval_banner(cx) && self.mcp_banner_stops(cx).contains(&stop) {
            return;
        }
        if !self.mcp.has_pending_approvals() || !self.mcp_owns_approval_banner(cx) {
            self.mcp_leave_banner(window, cx);
        } else {
            let deny = self.mcp_focus_handle(McpStop::ApprovalDeny, cx);
            window.focus(&deny);
        }
    }

    /// Approves `request_id` and sets `capability` to always allow (R4). The grant
    /// changes only when the approval still reached a live request.
    fn mcp_approve_always(
        &mut self,
        request_id: Uuid,
        capability: shellune_core::tool_policy::Capability,
        cx: &mut Context<Self>,
    ) {
        if self.mcp.approval_grants_open == Some(request_id)
            && self.mcp_decide_with_scope(request_id, true, true, cx)
        {
            self.always_allow_capability(capability, cx);
        }
    }

    /// A press on Approve or Reject in the banner.
    ///
    /// From the keyboard, a request that took the front after the keyboard arrived is
    /// never answered by that press, Approve or Reject: the press only moves the
    /// keyboard to Reject so the new request is read first. After an answer the
    /// keyboard stays on the next request's Reject, or goes back to the work when
    /// nothing else waits. The pointer answers the request it was drawn for and leaves
    /// the keyboard alone.
    fn mcp_banner_answer(
        &mut self,
        request_id: Uuid,
        approve: bool,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if by_key && self.mcp.approval_key_front != Some(request_id) {
            self.mcp_focus_banner(window, cx);
            return;
        }
        self.mcp_decide(request_id, approve, cx);
        if by_key {
            if !self.mcp.has_pending_approvals() {
                self.mcp_leave_banner(window, cx);
            } else {
                self.mcp_focus_banner(window, cx);
            }
        }
    }

    /// One MCP control as a keyboard stop: a visible focus ring, Enter or Space
    /// presses it once (a held key does not repeat it), Tab and Shift+Tab walk the
    /// stops, and Escape in the banner hands the keyboard back. A pointer press runs
    /// the same action without taking the keyboard from the terminal or field that has
    /// it. `press` learns whether the keyboard pressed it.
    fn mcp_control(
        &self,
        stop: McpStop,
        control: Stateful<Div>,
        press: impl Fn(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let focus = self.mcp_focus_handle(stop, cx);
        let ring = theme::swatch(palette::FOCUS_RING);
        let press = Rc::new(press);
        let keyed = Rc::clone(&press);
        let in_banner = stop.in_banner();
        control
            .track_focus(&focus)
            .focus(move |style| style.border_2().border_color(ring))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _event, window, _cx| {
                    window.prevent_default();
                    // The banner's own press gives it the keyboard; a press on one of
                    // its buttons only answers.
                    if in_banner {
                        view.mcp.banner_button_down = true;
                    }
                }),
            )
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                let keystroke = &event.keystroke;
                let modifiers = &keystroke.modifiers;
                let bare = !modifiers.control && !modifiers.alt && !modifiers.platform;
                match keystroke.key.as_str() {
                    "enter" | "space" if bare && !modifiers.shift => {
                        cx.stop_propagation();
                        window.prevent_default();
                        if !event.is_held {
                            keyed(view, true, window, cx);
                        }
                    }
                    "tab" if bare => {
                        cx.stop_propagation();
                        view.mcp_step_focus(stop, modifiers.shift, window, cx);
                    }
                    "escape" if bare && in_banner => {
                        cx.stop_propagation();
                        view.mcp_leave_banner(window, cx);
                    }
                    _ => {}
                }
            }))
            .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                // Enter and Space were answered on key down; their key-up click is not
                // a second press.
                if matches!(event, ClickEvent::Keyboard(_)) {
                    return;
                }
                press(view, false, window, cx);
            }))
    }

    /// Wires Tab and Enter submit in the port, timeout, and audit filter fields, once (R2, R7, R8, R9).
    fn mcp_wire_settings_inputs(&self, cx: &mut Context<Self>) {
        if !self.mcp.port_tab_wired.replace(true) {
            let view_tab = cx.weak_entity();
            let view_submit = cx.weak_entity();
            self.mcp.port_field.update(cx, |field, _cx| {
                field.on_tab(move |back, window, app| {
                    let view = view_tab.clone();
                    window.defer(app, move |window, app| {
                        let _ = view.update(app, |view, cx| {
                            view.mcp_step_focus(McpStop::Port, back, window, cx);
                        });
                    });
                    true
                });
                field.on_submit(move |_value, window, app| {
                    let view = view_submit.clone();
                    window.defer(app, move |_window, app| {
                        let _ = view.update(app, |view, cx| {
                            if view.mcp_port_apply_enabled(cx)
                                || view.mcp_port_field_value(cx).is_none()
                            {
                                view.mcp_apply_port(cx);
                            }
                        });
                    });
                    true
                });
            });
        }
        if !self.mcp.timeout_tab_wired.replace(true) {
            let view_tab = cx.weak_entity();
            let view_submit = cx.weak_entity();
            self.mcp.timeout_field.update(cx, |field, _cx| {
                field.on_tab(move |back, window, app| {
                    let view = view_tab.clone();
                    window.defer(app, move |window, app| {
                        let _ = view.update(app, |view, cx| {
                            view.mcp_step_focus(McpStop::Timeout, back, window, cx);
                        });
                    });
                    true
                });
                field.on_submit(move |_value, window, app| {
                    let view = view_submit.clone();
                    window.defer(app, move |_window, app| {
                        let _ = view.update(app, |view, cx| {
                            if view.mcp_timeout_apply_enabled(cx)
                                || view.mcp_timeout_field_value(cx).is_none()
                            {
                                view.mcp_apply_timeout(cx);
                            }
                        });
                    });
                    true
                });
            });
        }
        if !self.mcp.audit_filter_tab_wired.replace(true) {
            let view_tab = cx.weak_entity();
            self.mcp.audit_filter_field.update(cx, |field, _cx| {
                field.on_tab(move |back, window, app| {
                    let view = view_tab.clone();
                    window.defer(app, move |window, app| {
                        let _ = view.update(app, |view, cx| {
                            view.mcp_step_focus(McpStop::AuditFilter, back, window, cx);
                        });
                    });
                    true
                });
            });
        }
    }

    /// Wires Tab navigation on the approval banner's inline editor and deny-reason inputs, once.
    fn mcp_wire_banner_inputs(&self, cx: &mut Context<Self>) {
        if self.mcp.banner_inputs_tab_wired.replace(true) {
            return;
        }
        let view_edit = cx.weak_entity();
        self.mcp.approval_edit_area.update(cx, |area, _cx| {
            area.on_tab(move |back, window, app| {
                let view = view_edit.clone();
                window.defer(app, move |window, app| {
                    let _ = view.update(app, |view, cx| {
                        view.mcp_step_focus(McpStop::ApprovalEditInput, back, window, cx);
                    });
                });
                true
            });
        });
        let view_reason = cx.weak_entity();
        self.mcp
            .approval_deny_reason_field
            .update(cx, |field, _cx| {
                field.on_tab(move |back, window, app| {
                    let view = view_reason.clone();
                    window.defer(app, move |window, app| {
                        let _ = view.update(app, |view, cx| {
                            view.mcp_step_focus(McpStop::ApprovalDenyReason, back, window, cx);
                        });
                    });
                    true
                });
            });
    }

    /// Keep waiting calls visible without occupying the full approval banner.
    fn mcp_command_progress(&self) -> Option<Div> {
        let shared = self.mcp.shared.borrow();
        if shared.running_commands.is_empty() {
            return None;
        }
        let words = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
        let metrics = self.metrics();
        let rows = shared.running_commands.iter().map(|(id, target)| {
            let selector = format!("mcp.command.waiting.{id}");
            div()
                .w_full()
                .min_w_0()
                .flex_none()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(move || selector.clone())
                .child(components::status_dot(Tone::Info, metrics))
                .child(
                    div()
                        .flex_none()
                        .text_color(Tone::Info.text())
                        .child(format!(
                            "MCP · {} · {}",
                            command_reference(*id),
                            words.command_running
                        )),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(target.clone()),
                )
        });
        Some(
            div()
                .flex_none()
                .w_full()
                .min_w_0()
                .bg(theme::swatch(palette::RAISED))
                .px(metrics.scale(spacing::BASE))
                .py(metrics.scale(spacing::TIGHT))
                .child(
                    div()
                        .id("mcp.command.progress")
                        .debug_selector(|| "mcp.command.progress".to_owned())
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .max_h(metrics.scale(MCP_COMMAND_PROGRESS_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .text_size(metrics.caption_size())
                        .children(rows),
                ),
        )
    }

    /// Non-blocking approval banner drawn in-flow when no modal is open, or in a
    /// non-blocking top-anchored floating overlay layer painted above `modal.scrim` and
    /// modal dialogs whenever `floating == true` (R5, R8, R10).
    #[allow(clippy::too_many_lines)]
    pub(super) fn mcp_approval_banner(
        &self,
        floating: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.mcp_owns_approval_banner(cx) {
            return None;
        }
        if !self.mcp.has_pending_approvals() {
            return if floating {
                None
            } else {
                self.mcp_command_progress()
            };
        }
        let (index, request, context, instance, sftp_write_preview, total) =
            self.mcp.with_displayed_approval(|idx, pending, total| {
                (
                    idx,
                    pending.request().clone(),
                    pending.context(),
                    pending.session_tag(),
                    pending.sftp_write_preview().cloned(),
                    total,
                )
            })?;
        self.mcp_wire_banner_inputs(cx);
        let request_id = request.request_id;
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let metrics = self.metrics();

        let editable = approval_operation_is_editable(&request.operation);
        let editing = editable && self.mcp.approval_edit_request == Some(request_id);
        let edited_text_opt = if editable && self.mcp.approval_edited_for == Some(request_id) {
            Some(self.mcp.approval_edit_area.read(cx).text().to_owned())
        } else {
            None
        };
        let edited_payload = edited_text_opt
            .as_deref()
            .and_then(|txt| build_edited_payload(&request.operation, txt));
        let is_edited = edited_payload.is_some();
        let effective_operation = edited_payload
            .as_ref()
            .and_then(|edit| request.operation.apply_edit(edit).ok())
            .unwrap_or_else(|| request.operation.clone());

        let is_exec = matches!(
            effective_operation,
            ApprovalOperation::ExecuteTerminalCommand { .. }
                | ApprovalOperation::SftpDeletePath { .. }
        );
        let risk = assess_approval_risk_with_context(&effective_operation, context);
        let tone = if risk.is_high() {
            Tone::Danger
        } else {
            Tone::Info
        };
        let op_icon = match effective_operation {
            ApprovalOperation::InsertTerminalText { .. }
            | ApprovalOperation::ExecuteTerminalCommand { .. }
            | ApprovalOperation::ConnectHost { .. } => Icon::Terminal,
            ApprovalOperation::CreateNote { .. }
            | ApprovalOperation::UpdateNote { .. }
            | ApprovalOperation::AppendNote { .. } => Icon::Pencil,
            ApprovalOperation::SftpWriteFile { .. }
            | ApprovalOperation::SftpUploadFile { .. }
            | ApprovalOperation::SftpDownloadFile { .. }
            | ApprovalOperation::SftpDeletePath { .. }
            | ApprovalOperation::SftpRenamePath { .. } => Icon::File,
        };
        let op_label = mcp_operation_label(strings, &effective_operation);
        let caller_label = if matches!(
            effective_operation,
            ApprovalOperation::ExecuteTerminalCommand { .. }
        ) {
            format!(
                "{} · {}",
                command_reference(request_id),
                request.caller.display_label()
            )
        } else {
            request.caller.display_label()
        };
        let target_label = self.approval_display_target(&effective_operation, instance, cx);
        let original_content = request.operation.full_content().to_owned();
        let full_content = effective_operation.full_content();
        let full_content_copy = full_content.to_owned();
        let sftp_write_diff = match &effective_operation {
            ApprovalOperation::SftpWriteFile { content, .. } => sftp_write_preview
                .as_ref()
                .map(|preview| preview.recompute(content)),
            _ => None,
        };
        let long_content =
            approval_has_long_preview(full_content, sftp_write_diff.as_ref(), editing);
        let expanded = !long_content || self.mcp.approval_expanded == Some(request_id);
        let shown_content = if expanded {
            full_content.to_owned()
        } else {
            folded_approval_content(full_content)
        };
        let (seconds_left, urgent) = self
            .mcp_front_approval_countdown(cx)
            .unwrap_or((request.timeout_secs, false));
        let countdown_label = copy::fill(
            strings.approval_seconds_left,
            &[("seconds", &seconds_left.to_string())],
        );
        let keyboard_hint = match self.keymap.label("mcp.approval_focus") {
            Some(key) => copy::fill(strings.approval_keyboard_hint_key, &[("key", &key)]),
            None => strings.approval_keyboard_hint.to_owned(),
        };

        let words = copy::tool_policy_ux::tool_policy_for(locale);
        let reviewed = self
            .mcp
            .approval_recheck
            .as_ref()
            .is_some_and(|(id, text)| *id == request_id && text == full_content);
        let approve_label = if is_edited && risk.is_high() && !reviewed {
            words.approval_review
        } else if is_exec {
            words.approval_execute_once
        } else {
            words.approval_allow_once
        };
        let approve_tip = if is_edited {
            strings.approval_approve_edited
        } else if is_exec {
            strings.approval_approve_exec
        } else {
            strings.approval_approve
        };
        let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(locale);
        // Approve is always the one primary action: how risky the request is is said by
        // the bar, the badge and the warning icon on the button, not by turning the
        // button itself red (ADR-4).
        let approve_variant = Variant::Primary;
        let card_fill = if floating {
            palette::OVERLAY
        } else {
            palette::RAISED
        };
        #[cfg(test)]
        self.mcp
            .approval_style_drawn
            .set(Some((card_fill, approve_variant)));

        // 1. The title row: what is asked, by whom, on what; the queue and the countdown
        //    at the far end.
        let countdown_tone = if urgent { Tone::Danger } else { Tone::Neutral };
        let mut title = div()
            .flex()
            .flex_wrap()
            .flex_1()
            .items_center()
            .min_w_0()
            .gap_x(metrics.scale(spacing::TIGHT))
            .gap_y(metrics.scale(spacing::HAIRLINE))
            .child(icons::icon(op_icon, metrics.icon_size(), tone.text()))
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "mcp.approval.operation".to_owned())
                    .child(SharedString::from(op_label)),
            );
        if risk.is_high() {
            title = title.child(
                components::chip(strings.approval_high_risk, Tone::Danger, metrics)
                    .debug_selector(|| "mcp.approval.high_risk".to_owned()),
            );
        }
        if is_edited {
            title = title.child(
                components::chip(strings.approval_edited_badge, Tone::Info, metrics)
                    .debug_selector(|| "mcp.approval.edited".to_owned()),
            );
        }
        title = title.child(
            div()
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .debug_selector(|| "mcp.approval.caller".to_owned())
                .child(SharedString::from(copy::fill(
                    redesign.approval_from,
                    &[("caller", &caller_label)],
                ))),
        );

        // The target: a link that jumps to the live terminal or shows the note, or the
        // plain name of what will be made.
        let target_link = |tip: &'static str, trailing: Icon| {
            let color = theme::swatch(palette::ACCENT);
            div()
                .id(SharedString::from(format!(
                    "mcp.approval.target.{request_id}"
                )))
                .debug_selector(|| "mcp.approval.target".to_owned())
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .min_w_0()
                .cursor_pointer()
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .hover(|style| style.underline())
                .tooltip(components::tooltip(tip))
                .child(icons::icon(
                    Icon::ArrowRight,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_MUTED),
                ))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .whitespace_normal()
                        .child(SharedString::from(target_label.clone())),
                )
                .child(icons::icon(trailing, metrics.small_icon_size(), color))
        };
        let target_control: AnyElement = match &effective_operation {
            ApprovalOperation::InsertTerminalText { session_id, .. }
            | ApprovalOperation::ExecuteTerminalCommand { session_id, .. }
            | ApprovalOperation::SftpWriteFile { session_id, .. }
            | ApprovalOperation::SftpUploadFile { session_id, .. }
            | ApprovalOperation::SftpDownloadFile { session_id, .. }
            | ApprovalOperation::SftpDeletePath { session_id, .. }
            | ApprovalOperation::SftpRenamePath { session_id, .. } => {
                let jump_session = session_id.clone();
                self.mcp_control(
                    McpStop::ApprovalTarget,
                    target_link(strings.approval_jump_session_tip, Icon::Terminal),
                    move |view, _by_key, window, cx| {
                        view.mcp_jump_to_session(&jump_session, window, cx);
                    },
                    cx,
                )
                .into_any_element()
            }
            ApprovalOperation::AppendNote { .. } | ApprovalOperation::UpdateNote { .. } => {
                let preview_open = self.mcp.approval_note_preview == Some(request_id);
                self.mcp_control(
                    McpStop::ApprovalTarget,
                    target_link(
                        strings.approval_preview_note_tip,
                        if preview_open {
                            Icon::ChevronUp
                        } else {
                            Icon::File
                        },
                    ),
                    move |view, _by_key, _window, cx| {
                        view.mcp_toggle_approval_note_preview(request_id, cx);
                    },
                    cx,
                )
                .into_any_element()
            }
            ApprovalOperation::CreateNote { .. } | ApprovalOperation::ConnectHost { .. } => div()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .min_w_0()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .debug_selector(|| "mcp.approval.target".to_owned())
                .child(icons::icon(
                    Icon::ArrowRight,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_MUTED),
                ))
                .child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .child(SharedString::from(target_label.clone())),
                )
                .into_any_element(),
        };
        let minimized = self.mcp.approval_minimized == Some(request_id);
        if minimized {
            title = title.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(target_label)),
            );
        }

        let mut queue_and_time = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        if total > 1 {
            let queue_label = copy::fill(
                strings.approval_queue,
                &[
                    ("current", &(index + 1).to_string()),
                    ("total", &total.to_string()),
                ],
            );
            queue_and_time = queue_and_time
                .child(
                    self.mcp_control(
                        McpStop::ApprovalPrev,
                        components::icon_only_button(Icon::ChevronLeft, metrics)
                            .id("mcp.approval.prev")
                            .debug_selector(|| "mcp.approval.prev".to_owned())
                            .tooltip(components::tooltip(strings.approval_prev_tip)),
                        |view, _by_key, _window, cx| {
                            view.mcp_select_approval_delta(-1, cx);
                        },
                        cx,
                    ),
                )
                .child(
                    components::chip(queue_label, Tone::Neutral, metrics)
                        .debug_selector(|| "mcp.approval.queue".to_owned()),
                )
                .child(
                    self.mcp_control(
                        McpStop::ApprovalNext,
                        components::icon_only_button(Icon::ChevronRight, metrics)
                            .id("mcp.approval.next")
                            .debug_selector(|| "mcp.approval.next".to_owned())
                            .tooltip(components::tooltip(strings.approval_next_tip)),
                        |view, _by_key, _window, cx| {
                            view.mcp_select_approval_delta(1, cx);
                        },
                        cx,
                    ),
                );
        }
        queue_and_time = queue_and_time.child(
            div()
                .id("mcp.approval.countdown.chip")
                .tooltip(components::tooltip(strings.approval_timeout_hint))
                .child(
                    components::chip(countdown_label, countdown_tone, metrics).debug_selector(
                        move || {
                            if urgent {
                                "mcp.approval.countdown.urgent".to_owned()
                            } else {
                                "mcp.approval.countdown".to_owned()
                            }
                        },
                    ),
                ),
        );
        let (toggle_icon, toggle_label) = if minimized {
            (Icon::ChevronDown, words.approval_restore)
        } else {
            (Icon::ChevronUp, words.approval_minimize)
        };
        queue_and_time = queue_and_time.child(
            self.mcp_control(
                McpStop::ApprovalToggle,
                components::icon_only_button(toggle_icon, metrics)
                    .id(SharedString::from(format!(
                        "mcp.approval.toggle.{request_id}"
                    )))
                    .debug_selector(|| "mcp.approval.toggle".to_owned())
                    .tooltip(components::tooltip(toggle_label)),
                move |view, _, window, cx| {
                    if view.mcp.displayed_approval_id() != Some(request_id) {
                        return;
                    }
                    if minimized {
                        view.mcp_focus_banner(window, cx);
                    } else {
                        view.mcp.approval_minimized = Some(request_id);
                        view.mcp.approval_grants_open = None;
                        view.mcp_leave_banner(window, cx);
                    }
                },
                cx,
            ),
        );
        let head = div()
            .flex()
            .flex_none()
            .items_start()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "mcp.approval.head".to_owned())
            .child(title)
            .child(queue_and_time);

        let detail = |label: String| {
            div()
                .flex_none()
                .min_w_0()
                .w_full()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(SharedString::from(label))
        };
        let scope = approval_scope_detail(&effective_operation, words, strings)
            .map(|scope| detail(scope).debug_selector(|| "mcp.approval.scope".to_owned()));
        let full_target = div()
            .flex_none()
            .min_w_0()
            .w_full()
            .debug_selector(|| "mcp.approval.full_target".to_owned())
            .child(target_control);

        // Optional inline read-only note preview for AppendNote / UpdateNote when toggled open.
        let note_preview = match &effective_operation {
            ApprovalOperation::AppendNote { note_id, .. }
            | ApprovalOperation::UpdateNote { note_id, .. }
                if self.mcp.approval_note_preview == Some(request_id) =>
            {
                let note_text = parse_note_id(note_id)
                    .and_then(|id| self.notes.get(id))
                    .map(|note| note.body().to_owned());
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .p(metrics.scale(spacing::TIGHT))
                        .rounded(px(radius::MEDIUM))
                        .bg(theme::swatch(palette::SURFACE_SUNKEN))
                        .border_1()
                        .border_color(theme::swatch(palette::BORDER_SUBTLE))
                        .debug_selector(|| "mcp.approval.note_preview".to_owned())
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(SharedString::from(strings.approval_note_preview_heading)),
                        )
                        .child(
                            div()
                                .id("mcp.approval.note_preview.body")
                                .track_scroll(&self.mcp.approval_note_preview_scroll)
                                .w_full()
                                .max_h(metrics.scale(MCP_NOTE_PREVIEW_MAX_HEIGHT))
                                .overflow_y_scroll()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(SharedString::from(note_text.unwrap_or_else(|| {
                                    strings.approval_note_preview_missing.to_owned()
                                }))),
                        ),
                )
            }
            _ => None,
        };

        // Why a command or TUI target was flagged high risk (R8).
        let risk_callout = risk.is_high().then(|| {
            let reason_text = risk
                .reasons
                .iter()
                .map(|reason| mcp_risk_reason_label(strings, *reason))
                .collect::<Vec<_>>()
                .join(" · ");
            Self::mcp_notice(
                Tone::Danger,
                reason_text,
                "mcp.approval.high_risk.reasons",
                metrics,
            )
        });

        // 2. The exact content in a read-only, selectable well; Edit, Reset (when
        //    edited), Copy and Show all / Collapse above its right edge.
        let copy_key = format!("mcp.approval.copy.{request_id}");
        let content_copied = self.is_copied_feedback(&copy_key);
        let copy_btn = if content_copied {
            components::icon_only_button(Icon::Check, metrics)
                .text_color(theme::swatch(palette::POSITIVE))
        } else {
            components::icon_only_button(Icon::Copy, metrics)
        };
        let mut content_actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        if editable {
            let orig_for_toggle = original_content.clone();
            let edit_button = if editing {
                components::compact_button(strings.approval_edit_done, Variant::Ghost, metrics)
            } else {
                components::icon_only_button(Icon::Pencil, metrics)
            };
            content_actions = content_actions.child(
                self.mcp_control(
                    McpStop::ApprovalEdit,
                    edit_button
                        .id(SharedString::from(format!(
                            "mcp.approval.edit.{request_id}"
                        )))
                        .debug_selector(|| "mcp.approval.edit".to_owned())
                        .tooltip(components::tooltip(redesign.approval_edit_tip)),
                    move |view, _by_key, window, cx| {
                        view.mcp_toggle_approval_edit(
                            request_id,
                            orig_for_toggle.clone(),
                            window,
                            cx,
                        );
                    },
                    cx,
                ),
            );
            if is_edited {
                let orig_for_reset = original_content;
                content_actions = content_actions.child(
                    components::compact_button(
                        strings.approval_edit_reset,
                        Variant::Ghost,
                        metrics,
                    )
                    .id(SharedString::from(format!(
                        "mcp.approval.edit_reset.{request_id}"
                    )))
                    .debug_selector(|| "mcp.approval.edit_reset".to_owned())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _event, window, _cx| {
                            window.prevent_default();
                            view.mcp.banner_button_down = true;
                        }),
                    )
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.mcp_reset_approval_edit(request_id, orig_for_reset.clone(), cx);
                    })),
                );
            }
        }
        content_actions = content_actions.child(
            self.mcp_control(
                McpStop::ApprovalCopy,
                copy_btn
                    .id(SharedString::from(format!(
                        "mcp.approval.copy.{request_id}"
                    )))
                    .debug_selector(|| "mcp.approval.copy".to_owned())
                    .tooltip(components::tooltip(redesign.approval_copy_tip)),
                move |view, _by_key, _window, cx| {
                    view.copy_approval_content(&copy_key, full_content_copy.clone(), cx);
                },
                cx,
            ),
        );
        if long_content && !editing {
            let toggle_label = if expanded {
                strings.approval_collapse
            } else {
                strings.approval_expand
            };
            content_actions = content_actions.child(
                self.mcp_control(
                    McpStop::ApprovalExpand,
                    components::compact_button(toggle_label, Variant::Ghost, metrics)
                        .id(SharedString::from(format!(
                            "mcp.approval.expand.{request_id}"
                        )))
                        .debug_selector(|| "mcp.approval.expand".to_owned()),
                    move |view, _by_key, _window, cx| {
                        view.mcp_toggle_approval_expanded(request_id, cx);
                    },
                    cx,
                ),
            );
        }
        let content_label = match &effective_operation {
            ApprovalOperation::SftpUploadFile { .. } => redesign.approval_sftp_upload_label,
            ApprovalOperation::SftpDownloadFile { .. } => redesign.approval_sftp_download_label,
            ApprovalOperation::SftpRenamePath { .. } => redesign.approval_sftp_rename_label,
            _ => strings.approval_content,
        };
        let content_head = div()
            .debug_selector(move || {
                if editing {
                    "mcp.approval.content.editing".to_owned()
                } else if !long_content {
                    "mcp.approval.content.head".to_owned()
                } else if expanded {
                    "mcp.approval.content.expanded".to_owned()
                } else {
                    "mcp.approval.content.folded".to_owned()
                }
            })
            .flex()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(content_label)),
            )
            .child(content_actions);

        let content_box = if editing {
            div()
                .w_full()
                .flex_none()
                .debug_selector(|| "mcp.approval.edit_input".to_owned())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _event, _window, _cx| {
                        view.mcp.banner_button_down = true;
                    }),
                )
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    let m = &event.keystroke.modifiers;
                    if event.keystroke.key == "escape"
                        && !m.control
                        && !m.alt
                        && !m.platform
                        && !m.shift
                    {
                        cx.stop_propagation();
                        view.mcp_leave_banner(window, cx);
                    }
                }))
                .child(self.mcp.approval_edit_area.clone())
                .into_any_element()
        } else {
            self.mcp_readonly_well("mcp.approval.content", &shown_content, cx)
                .track_scroll(&self.mcp.approval_scroll)
                .max_h(metrics.scale(MCP_APPROVAL_CONTENT_MAX_HEIGHT))
                .into_any_element()
        };

        // The rejection reason stays hidden until Reject's menu asks for it.
        let deny_reason_row = (self.mcp.approval_deny_reason_open == Some(request_id)).then(|| {
            div()
                .w_full()
                .min_w(metrics.scale(MCP_DENY_REASON_MIN_WIDTH))
                .debug_selector(|| "mcp.approval.deny_reason".to_owned())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _event, _window, _cx| {
                        view.mcp.banner_button_down = true;
                    }),
                )
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    let m = &event.keystroke.modifiers;
                    if event.keystroke.key == "escape"
                        && !m.control
                        && !m.alt
                        && !m.platform
                        && !m.shift
                    {
                        cx.stop_propagation();
                        view.mcp_leave_banner(window, cx);
                    }
                }))
                .child(self.mcp.approval_deny_reason_field.clone())
        });

        let grants_open = self.mcp.approval_grants_open == Some(request_id);
        let grant_button = self.mcp_control(
            McpStop::ApprovalGrants,
            components::compact_button(words.approval_grants, Variant::Ghost, metrics)
                .id(SharedString::from(format!(
                    "mcp.approval.grants.{request_id}"
                )))
                .debug_selector(|| "mcp.approval.grants".to_owned()),
            move |view, _, _, cx| {
                if view.mcp.displayed_approval_id() == Some(request_id) {
                    view.mcp.approval_grants_open = (!grants_open).then_some(request_id);
                    view.mcp
                        .approval_body_scroll
                        .set_offset(gpui::point(px(0.), px(0.)));
                    cx.notify();
                }
            },
            cx,
        );
        let grant_options = grants_open.then(|| {
            let mut row = div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    self.mcp_control(
                        McpStop::ApprovalManage,
                        components::compact_button(words.approval_manage, Variant::Ghost, metrics)
                            .id("mcp.approval.manage")
                            .debug_selector(|| "mcp.approval.manage".to_owned()),
                        |view, _, window, cx| view.open_tool_permissions(window, cx),
                        cx,
                    ),
                );
            if !risk.is_high()
                && let Some(capability) = shellune_core::tool_policy::Capability::for_tool(
                    effective_operation.tool_name(),
                )
            {
                let hint = copy::fill(
                    words.approval_grant_all,
                    &[(
                        "capability",
                        super::tool_policy::capability_label(words, capability),
                    )],
                );
                row = row
                    .child(
                        div()
                            .flex_1()
                            .min_w(metrics.scale(MCP_GRANT_DESCRIPTION_MIN_WIDTH))
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(SharedString::from(hint)),
                    )
                    .child(
                        self.mcp_control(
                            McpStop::ApprovalAlways,
                            components::compact_button(
                                words.approval_always_allow,
                                Variant::Secondary,
                                metrics,
                            )
                            .id(SharedString::from(format!(
                                "mcp.approval.always_allow.{request_id}"
                            )))
                            .debug_selector(|| "mcp.approval.always_allow".to_owned()),
                            move |view, by_key, window, cx| {
                                if by_key && view.mcp.approval_key_front != Some(request_id) {
                                    view.mcp_focus_banner(window, cx);
                                    return;
                                }
                                view.mcp_approve_always(request_id, capability, cx);
                                if by_key {
                                    if view.mcp.has_pending_approvals() {
                                        view.mcp_focus_banner(window, cx);
                                    } else {
                                        view.mcp_leave_banner(window, cx);
                                    }
                                }
                            },
                            cx,
                        ),
                    );
            }
            row
        });
        let diff_replaces_raw = !editing
            && sftp_write_diff
                .as_ref()
                .is_some_and(sftp_write_diff_replaces_raw_well);

        let body = div()
            .id("mcp.approval.body")
            .debug_selector(|| "mcp.approval.body".to_owned())
            .track_scroll(&self.mcp.approval_body_scroll)
            .flex()
            .flex_col()
            .flex_shrink()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .gap(metrics.scale(spacing::HALF))
            .children(grant_options)
            .children(scope)
            .child(full_target)
            .children(note_preview)
            .when(reviewed, |body| {
                body.child(Self::mcp_notice(
                    Tone::Danger,
                    words.approval_changed.to_owned(),
                    "mcp.approval.recheck",
                    metrics,
                ))
            })
            .when(!risk.is_high(), |body| {
                body.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "mcp.approval.standard".to_owned())
                        .child(words.approval_standard),
                )
            })
            .children(risk_callout)
            .when(
                !matches!(effective_operation, ApprovalOperation::ConnectHost { .. }),
                |body| {
                    let diff_preview = sftp_write_diff.as_ref().map(|diff| {
                        render_sftp_write_diff_preview(
                            "mcp.approval",
                            diff,
                            expanded,
                            editing,
                            metrics,
                            locale,
                        )
                    });
                    if editing {
                        body.child(content_head)
                            .child(content_box)
                            .children(diff_preview)
                    } else {
                        body.child(content_head)
                            .children(diff_preview)
                            .when(!diff_replaces_raw, |body| body.child(content_box))
                    }
                },
            )
            .children(deny_reason_row);

        // 3. The decision row, outside the scrolling part so it is always reachable:
        //    the keyboard hint at the left; Reject, its menu and Approve at the right.
        //    Strictly NO "Approve all" (R10).
        let deny_id = SharedString::from(format!("mcp.approval.deny.{request_id}"));
        let approve_id = SharedString::from(format!("mcp.approval.approve.{request_id}"));
        let approve_button = if risk.is_high() {
            components::icon_label_button_sized(
                Icon::AlertTriangle,
                approve_label,
                approve_variant,
                components::ButtonSize::Compact,
                metrics,
            )
        } else {
            components::compact_button(approve_label, approve_variant, metrics)
        };
        let action_buttons = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .child(grant_button)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(
                        self.mcp_control(
                            McpStop::ApprovalDeny,
                            components::compact_button(
                                strings.approval_deny,
                                Variant::Secondary,
                                metrics,
                            )
                            .id(deny_id)
                            .debug_selector(|| "mcp.approval.deny".to_owned()),
                            move |view, by_key, window, cx| {
                                view.mcp_banner_answer(request_id, false, by_key, window, cx);
                            },
                            cx,
                        ),
                    )
                    .child(self.mcp_deny_menu(request_id, total, cx)),
            )
            .child(
                self.mcp_control(
                    McpStop::ApprovalApprove,
                    approve_button
                        .id(approve_id)
                        .tooltip(components::tooltip(approve_tip))
                        .debug_selector(|| "mcp.approval.approve".to_owned()),
                    move |view, by_key, window, cx| {
                        view.mcp_banner_answer(request_id, true, by_key, window, cx);
                    },
                    cx,
                ),
            );

        let footer = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "mcp.approval.footer".to_owned())
            .child(
                div()
                    .flex_1()
                    .min_w(metrics.scale(MCP_APPROVAL_HINT_MIN_WIDTH))
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "mcp.approval.keyboard_hint".to_owned())
                    .child(SharedString::from(keyboard_hint)),
            )
            .child(action_buttons);

        let bar_inset = metrics.scale(spacing::BASE);
        let banner = div()
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .flex_none()
            .max_h(relative(MCP_APPROVAL_MAX_SHARE))
            .overflow_hidden()
            .bg(theme::swatch(card_fill))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .shadow(if floating {
                Elevation::Overlay.shadows()
            } else {
                Elevation::Raised.shadows()
            })
            .when(floating, |el| el.occlude())
            .pl(bar_inset + px(components::CALLOUT_BAR_WIDTH) + metrics.scale(spacing::SNUG))
            .pr(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "mcp.approval.banner".to_owned())
            // Pressing the banner itself, not one of its buttons, is the explicit
            // way to give it the keyboard; it lands on Reject.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _event, window, cx| {
                    if std::mem::take(&mut view.mcp.banner_button_down) {
                        return;
                    }
                    view.mcp_focus_banner(window, cx);
                    // A focusable ancestor would otherwise take the keyboard back on
                    // this same press.
                    window.prevent_default();
                }),
            )
            .child(
                div()
                    .debug_selector(|| "mcp.approval.bar".to_owned())
                    .absolute()
                    .left(bar_inset)
                    .top(metrics.scale(spacing::SNUG))
                    .bottom(metrics.scale(spacing::SNUG))
                    .w(px(components::CALLOUT_BAR_WIDTH))
                    .rounded_full()
                    .bg(tone.text()),
            )
            .child(head)
            .when(!minimized, |card| card.child(body).child(footer));

        if floating {
            // Non-blocking top-anchored overlay above modal.scrim and modal dialogs:
            // pointer events stay confined to the banner itself, leaving the rest of
            // the window interactive.
            Some(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .max_h(relative(MCP_APPROVAL_MAX_SHARE))
                    .flex()
                    .flex_col()
                    .debug_selector(|| "mcp.approval.overlay".to_owned())
                    .child(banner),
            )
        } else {
            Some(banner)
        }
    }

    /// Read-only monospace text in a sunken well that can be drag-selected into the
    /// window's shared selection, so Cmd/Ctrl+C copies the part selected (R4). A press
    /// in it selects text and leaves the keyboard where it is. The caller bounds its
    /// height; it scrolls inside.
    fn mcp_readonly_well(
        &self,
        selector: &'static str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let surface = self.readonly_surface();
        let options = crate::app::markdown::MarkdownOptions::new(selector, surface.locale)
            .with_selection(surface.selection.clone());
        let selectable = crate::app::markdown::selectable_plain_text(
            components::readonly_block_id(selector),
            text,
            &options,
        );
        let drawn = surface.drawn;
        let owned = self.mcp.approval_selection_owned.clone();
        div()
            .id(selector)
            .debug_selector(move || selector.to_owned())
            .relative()
            .w_full()
            .min_w_0()
            .flex_none()
            .overflow_y_scroll()
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::SURFACE_SUNKEN))
            .border_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .font_family(crate::app::terminal::monospace_family())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _event, _window, _cx| {
                    view.mcp.banner_button_down = true;
                    // The selection this press starts is the content's; the frame it
                    // causes must keep it, before the well has said it was drawn.
                    view.mcp.approval_selection_owned.set(true);
                    view.readonly_drawn.set(true);
                }),
            )
            // The window keeps a selection only on a surface still drawn; this well
            // says so only for a selection made in it, never for one elsewhere.
            .child(
                gpui::canvas(
                    move |_bounds, _window, _cx| {
                        if owned.get() {
                            drawn.set(true);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            )
            .child(
                div()
                    .debug_selector(move || format!("{selector}.text"))
                    .w_full()
                    .min_w_0()
                    .child(selectable),
            )
    }

    /// Takes entry `index` of Reject's menu for `request_id`: 0 asks for a reason (the
    /// reason field appears and takes the keyboard), 1 rejects every waiting request.
    fn mcp_deny_menu_pick(
        &mut self,
        request_id: Uuid,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mcp.deny_menu.close();
        if self.mcp.displayed_approval_id() != Some(request_id) {
            return;
        }
        match index {
            0 => {
                if self.mcp.approval_deny_reason_open != Some(request_id) {
                    self.mcp
                        .approval_deny_reason_field
                        .update(cx, |field, cx| field.set_text("", cx));
                }
                self.mcp.approval_deny_reason_open = Some(request_id);
                if self.mcp_focused_banner_stop_with_cx(window, cx).is_none() {
                    self.mcp.banner_return = window.focused(cx);
                }
                self.mcp.approval_key_front = Some(request_id);
                let handle = self.mcp_focus_handle(McpStop::ApprovalDenyReason, cx);
                window.focus(&handle);
            }
            _ => self.mcp_reject_all(window, cx),
        }
        cx.notify();
    }

    /// The "▾" beside Reject and, while open, its menu: "Reject with a reason…" and,
    /// with more than one request waiting, "Reject all (N)" (ADR-4). It is a keyboard
    /// stop between Reject and Approve: Down, Enter or Space opens the menu, Up and
    /// Down move in it, Enter takes an entry and Escape closes it (or, closed, hands
    /// the keyboard back like every banner stop).
    fn mcp_deny_menu(&self, request_id: Uuid, total: usize, cx: &mut Context<Self>) -> Div {
        let strings = copy::mcp_for(self.workspace.locale());
        let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(self.workspace.locale());
        let metrics = self.metrics();
        let mut options = vec![components::DropdownOption::new(redesign.deny_with_reason)];
        if total > 1 {
            options.push(components::DropdownOption::new(copy::fill(
                strings.approval_reject_all,
                &[("count", &total.to_string())],
            )));
        }
        let count = options.len();
        let state = self.mcp.deny_menu;
        let focus = self.mcp_focus_handle(McpStop::ApprovalDenyMenu, cx);
        let ring = theme::swatch(palette::FOCUS_RING);
        let picked = cx.entity().downgrade();
        let dismissed = cx.entity().downgrade();
        let menu = components::dropdown_menu(
            "mcp.approval.deny_menu",
            &options,
            state,
            None,
            gpui::size(self.viewport_width, self.viewport_height),
            Rc::new(move |index, window, cx| {
                let _ = picked.update(cx, |view, cx| {
                    view.mcp_deny_menu_pick(request_id, index, window, cx);
                });
            }),
            Rc::new(move |_window, cx| {
                let _ = dismissed.update(cx, |view, cx| {
                    view.mcp.deny_menu.close();
                    cx.notify();
                });
            }),
            metrics,
        );
        let trigger = components::icon_only_button(Icon::ChevronDown, metrics)
            .id(SharedString::from(format!(
                "mcp.approval.deny_menu.{request_id}"
            )))
            .debug_selector(|| "mcp.approval.deny_menu".to_owned())
            .tooltip(components::tooltip(redesign.deny_menu_tip))
            .track_focus(&focus)
            .focus(move |style| style.border_2().border_color(ring))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _event, window, _cx| {
                    window.prevent_default();
                    view.mcp.banner_button_down = true;
                }),
            )
            .on_click(cx.listener(move |view, event: &ClickEvent, _window, cx| {
                if matches!(event, ClickEvent::Keyboard(_)) {
                    return;
                }
                view.mcp.deny_menu.toggle(None);
                cx.notify();
            }))
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                let keystroke = &event.keystroke;
                let modifiers = &keystroke.modifiers;
                if modifiers.control || modifiers.alt || modifiers.platform {
                    return;
                }
                let key = keystroke.key.as_str();
                if key == "tab" {
                    view.mcp.deny_menu.close();
                    cx.stop_propagation();
                    view.mcp_step_focus(McpStop::ApprovalDenyMenu, modifiers.shift, window, cx);
                    return;
                }
                if modifiers.shift || (event.is_held && matches!(key, "enter" | "space")) {
                    return;
                }
                if key == "escape" && !view.mcp.deny_menu.is_open() {
                    cx.stop_propagation();
                    view.mcp_leave_banner(window, cx);
                    return;
                }
                match view.mcp.deny_menu.key(key, count, None) {
                    components::DropdownKey::Picked(index) => {
                        view.mcp_deny_menu_pick(request_id, index, window, cx);
                    }
                    components::DropdownKey::Opened
                    | components::DropdownKey::Moved
                    | components::DropdownKey::Closed => {}
                    components::DropdownKey::Ignored => return,
                }
                cx.stop_propagation();
                window.prevent_default();
                cx.notify();
            }));
        div().relative().flex_none().child(trigger).children(menu)
    }

    // -----------------------------------------------------------------------
    // MCP Settings Page (R1, R7, R11)
    // -----------------------------------------------------------------------

    /// What the port field holds: the port it parses to (an empty field means `0`,
    /// automatic), or `None` when it is not a port at all.
    fn mcp_port_field_value(&self, cx: &gpui::App) -> Option<u16> {
        let raw = self.mcp.port_field.read(cx).text().trim().to_owned();
        if raw.is_empty() {
            Some(0)
        } else {
            raw.parse::<u16>().ok()
        }
    }

    /// Marks the port field invalid the moment it stops holding a port; called whenever
    /// the field changes.
    pub(super) fn mcp_port_field_changed(&mut self, cx: &mut Context<Self>) {
        let invalid = self.mcp_port_field_value(cx).is_none();
        self.mcp
            .port_field
            .update(cx, |field, cx| field.set_invalid(invalid, cx));
        cx.notify();
    }

    /// Whether "Apply port" can be pressed: the field holds a port that differs from
    /// the saved one.
    fn mcp_port_apply_enabled(&self, cx: &gpui::App) -> bool {
        self.mcp_port_field_value(cx)
            .is_some_and(|port| port != self.mcp.settings().port)
    }

    /// Opens the inline question before the token is rotated.
    pub fn mcp_request_token_rotation(&mut self, cx: &mut Context<Self>) {
        self.mcp.token_rotate_confirm = true;
        cx.notify();
    }

    /// Closes the inline rotation question without touching the token.
    pub fn mcp_cancel_token_rotation(&mut self, cx: &mut Context<Self>) {
        self.mcp.token_rotate_confirm = false;
        cx.notify();
    }

    /// A client config snippet as the settings page previews it: the live endpoint
    /// with the token masked (or `${SHELLUNE_MCP_TOKEN}` in `EnvVar` mode), never the real token.
    fn mcp_preset_preview(&self, preset: McpClientPreset) -> Option<String> {
        let endpoint = self.mcp.endpoint_url()?;
        let mode = if preset == self.mcp.client_preset {
            self.mcp.effective_token_embed_mode()
        } else {
            preset.default_token_embed_mode()
        };
        let masked = self
            .mcp
            .token()
            .as_ref()
            .map_or_else(|| "••••••••".to_owned(), masked_token_preview);
        Some(preset.build_snippet_with_mode(current_binary_path(), &endpoint, &masked, mode))
    }

    /// One notice on the settings page: a [`components::callout_frame`] in `tone` - a
    /// calm card whose tone is said by its bar and icon - with `text` wrapping beside it.
    fn mcp_notice(
        tone: Tone,
        text: String,
        selector: &'static str,
        metrics: theme::Metrics,
    ) -> Div {
        components::callout_frame(tone, selector, metrics).child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(SharedString::from(text)),
        )
    }

    /// One part of the settings card, under a subtle hairline.
    fn mcp_page_part(selector: &'static str, metrics: theme::Metrics) -> Div {
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(move || selector.to_owned())
    }

    /// Settings page for the device-local loopback MCP Server (R1, R4, R7, R11; ADR-3).
    ///
    /// The page puts what is used most first: the state, its switch and the address;
    /// then connecting a client (the client drop-down, its transport and token mode,
    /// the configuration preview and its actions); then the clients connected, grouped
    /// by name and version. The advanced port, timeout and token, the exposed tools and
    /// the recent activity follow, each folded under a one-line heading.
    pub(super) fn settings_mcp_server_page(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let metrics = self.metrics();
        let active_tab = self.ext_mcp.settings_tab;
        let is_server_tab = active_tab == crate::app::mcp_client::McpSettingsTab::Server;
        let tab_bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::HALF))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(|| "settings.mcp.tabs".to_owned())
            .child(
                components::compact_button(
                    strings.settings_item,
                    if is_server_tab {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("settings.mcp.tab.server")
                .debug_selector(|| "settings.mcp.tab.server".to_owned())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ext_mcp.settings_tab = crate::app::mcp_client::McpSettingsTab::Server;
                    cx.notify();
                })),
            )
            .child(
                components::compact_button(
                    wb.ext_mcp_title,
                    if !is_server_tab {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("settings.mcp.tab.clients")
                .debug_selector(|| "settings.mcp.tab.clients".to_owned())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ext_mcp.settings_tab =
                        crate::app::mcp_client::McpSettingsTab::ExternalClients;
                    cx.notify();
                })),
            );

        if !is_server_tab {
            let mut card = self
                .settings_surface_card("mcp-server")
                .p(px(0.0))
                .gap(px(0.0))
                .overflow_hidden();
            card = card.child(tab_bar);
            return card.child(self.settings_ext_mcp_clients_page(cx));
        }

        self.mcp_wire_settings_inputs(cx);

        let running = self.mcp_running();
        let has_error = self.mcp.read_problem.is_some() || self.mcp.status_error().is_some();

        let mut card = self
            .settings_surface_card("mcp-server")
            .p(px(0.0))
            .gap(px(0.0))
            .overflow_hidden();

        card = card.child(tab_bar);
        card = card.child(self.mcp_status_section(running, has_error, cx));

        // Start and settings failures sit right under the state they explain.
        let notices = [
            self.mcp.read_problem.as_ref().map(|problem| {
                (
                    Tone::Danger,
                    copy::fill(strings.error_read_problem, &[("reason", problem)]),
                    "settings.mcp.read_problem",
                )
            }),
            self.mcp
                .status_error()
                .map(|err| (Tone::Danger, err, "settings.mcp.error")),
        ];
        for (tone, text, selector) in notices.into_iter().flatten() {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .pb(metrics.scale(spacing::SNUG))
                    .child(Self::mcp_notice(tone, text, selector, metrics)),
            );
        }

        // While off, the page is the status card and its note; only the folded
        // Advanced (port, timeout, token) and Recent activity stay below it, so
        // nothing that can be set or read while off goes out of reach (R2, R3).
        if !self.mcp_enabled() {
            card = card.child(self.mcp_advanced_section(cx));
            return card.child(self.mcp_audit_section(cx));
        }
        card = card.child(self.mcp_client_section(running, cx));
        if running {
            card = card.child(self.mcp_clients_section(cx));
        }
        card = card.child(self.mcp_advanced_section(cx));
        card = card.child(self.mcp_tools_section(cx));
        card.child(self.mcp_audit_section(cx))
    }

    /// The first part of the page: the state, its switch and, while running, the
    /// address and its copy button - and, on an automatic port, the warning that the
    /// port moves with its one-press fix.
    fn mcp_status_section(&self, running: bool, has_error: bool, cx: &mut Context<Self>) -> Div {
        let strings = copy::mcp_for(self.workspace.locale());
        let ux = copy::ux();
        let metrics = self.metrics();
        let (status_tone, status_label) = if running {
            (Tone::Positive, strings.status_running)
        } else if has_error {
            (Tone::Danger, strings.status_error)
        } else {
            (Tone::Neutral, strings.status_stopped)
        };
        let enabled = self.mcp_enabled();
        let switch = self.mcp_control(
            McpStop::Enabled,
            components::labelled_switch(
                enabled,
                if enabled { ux.notice_on } else { ux.notice_off },
                "settings.mcp.enabled",
                metrics,
            )
            .id("settings.mcp.enabled")
            .debug_selector(|| "settings.mcp.enabled".to_owned()),
            move |view, _by_key, _window, cx| view.set_mcp_enabled(!enabled, cx),
            cx,
        );
        let state_line = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(|| "settings.mcp.status".to_owned())
                    .child(components::status_dot(status_tone, metrics))
                    // The word keeps its own width: in a wrapping row a shrinkable
                    // label is laid out at nothing and broken into one letter a line.
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .debug_selector(|| "settings.mcp.status.label".to_owned())
                            .text_size(metrics.body_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(status_label)),
                    ),
            )
            .child(switch);
        let endpoint_line = match self.mcp_endpoint_url() {
            Some(url) => div()
                .flex()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "settings.mcp.endpoint".to_owned())
                        .child(SharedString::from(url)),
                )
                .child({
                    let copied = self.is_copied_feedback("settings.mcp.copy.url");
                    let button = if copied {
                        components::compact_button("", Variant::Ghost, metrics)
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .text_color(theme::swatch(palette::POSITIVE))
                            .child(icons::icon(
                                Icon::Check,
                                metrics.small_icon_size(),
                                theme::swatch(palette::POSITIVE),
                            ))
                            .child(copy::shared_for(self.workspace.locale()).copied_short)
                    } else {
                        components::icon_label_button_sized(
                            Icon::Copy,
                            strings.copy_url,
                            Variant::Ghost,
                            components::ButtonSize::Compact,
                            metrics,
                        )
                    };
                    self.mcp_control(
                        McpStop::CopyUrl,
                        button
                            .id("settings.mcp.copy.url")
                            .debug_selector(|| "settings.mcp.copy.url".to_owned()),
                        |view, _by_key, _window, cx| view.mcp_copy_endpoint_url(cx),
                        cx,
                    )
                    .flex_none()
                }),
            None => div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "settings.mcp.endpoint".to_owned())
                .child(SharedString::from(strings.endpoint_stopped)),
        };
        let ephemeral =
            (running && self.mcp.settings().port == 0).then(|| self.mcp_port_ephemeral_callout(cx));
        let port_fixed = (running
            && self.mcp.settings().port != 0
            && self.is_copied_feedback(MCP_PORT_FIXED_FEEDBACK))
        .then(|| {
            let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(self.workspace.locale());
            let port = self.mcp.settings().port.to_string();
            div()
                .flex()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::POSITIVE))
                .debug_selector(|| "settings.mcp.port_fixed_notice".to_owned())
                .child(icons::icon(
                    Icon::Check,
                    metrics.small_icon_size(),
                    theme::swatch(palette::POSITIVE),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(SharedString::from(copy::fill(
                            redesign.port_fixed_notice,
                            &[("port", &port)],
                        ))),
                )
        });
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .debug_selector(|| "settings.mcp.header".to_owned())
            .child(state_line)
            .child(endpoint_line)
            .children(port_fixed)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(strings.module_hint)),
            )
            .children(
                ephemeral.map(|callout| div().pt(metrics.scale(spacing::HALF)).child(callout)),
            )
    }

    /// The warning shown while the listener runs on an automatic port: the port moves
    /// with every restart. "Set fixed port" keeps the port it holds now; "Custom…"
    /// opens Advanced at the port field (ADR-3).
    fn mcp_port_ephemeral_callout(&self, cx: &mut Context<Self>) -> Div {
        let strings = copy::mcp_for(self.workspace.locale());
        let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(self.workspace.locale());
        let metrics = self.metrics();
        components::callout_frame(
            Tone::Warning,
            "settings.mcp.port_ephemeral_warning",
            metrics,
        )
        .flex_wrap()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(metrics.scale(MCP_APPROVAL_HINT_MIN_WIDTH))
                .gap(metrics.scale(spacing::HALF))
                .child(
                    div()
                        .min_w_0()
                        .font_weight(metrics.medium_weight())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(redesign.port_ephemeral_title)),
                )
                .child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(SharedString::from(redesign.port_ephemeral_body)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HALF))
                .child(
                    self.mcp_control(
                        McpStop::PortEphemeralFix,
                        components::compact_button(
                            strings.port_ephemeral_fix,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("settings.mcp.port_ephemeral.fix")
                        .debug_selector(|| "settings.mcp.port_ephemeral.fix".to_owned()),
                        |view, by_key, window, cx| view.mcp_fix_current_port(by_key, window, cx),
                        cx,
                    ),
                )
                .child(
                    self.mcp_control(
                        McpStop::PortEphemeralCustom,
                        components::compact_button(
                            redesign.port_ephemeral_custom,
                            Variant::Ghost,
                            metrics,
                        )
                        .id("settings.mcp.port_ephemeral.custom")
                        .debug_selector(|| "settings.mcp.port_ephemeral.custom".to_owned()),
                        |view, _by_key, window, cx| view.mcp_open_custom_port(window, cx),
                        cx,
                    ),
                ),
        )
    }

    /// The clients of the connect-a-client drop-down, in its order; the last is the
    /// generic configuration, in the transport last chosen for it.
    fn mcp_picker_entries(&self) -> [(&'static str, McpClientPreset); 9] {
        let strings = copy::mcp_for(self.workspace.locale());
        let generic = if self.mcp.generic_stdio {
            McpClientPreset::GenericStdio
        } else {
            McpClientPreset::GenericHttp
        };
        [
            (PRESET_CLAUDE_CODE, McpClientPreset::ClaudeCode),
            (PRESET_CURSOR, McpClientPreset::Cursor),
            (PRESET_VS_CODE, McpClientPreset::VsCode),
            (PRESET_WINDSURF, McpClientPreset::Windsurf),
            (PRESET_ZED, McpClientPreset::Zed),
            (PRESET_GEMINI_CLI, McpClientPreset::GeminiCli),
            (PRESET_CLAUDE_DESKTOP, McpClientPreset::ClaudeDesktop),
            (PRESET_CODEX, McpClientPreset::Codex),
            (strings.preset_generic, generic),
        ]
    }

    /// The drop-down entry of the client in force.
    fn mcp_picker_chosen(&self) -> usize {
        match self.mcp.client_preset {
            McpClientPreset::ClaudeCode => 0,
            McpClientPreset::Cursor => 1,
            McpClientPreset::VsCode => 2,
            McpClientPreset::Windsurf => 3,
            McpClientPreset::Zed => 4,
            McpClientPreset::GeminiCli => 5,
            McpClientPreset::ClaudeDesktop => 6,
            McpClientPreset::Codex => 7,
            McpClientPreset::GenericHttp | McpClientPreset::GenericStdio => 8,
        }
    }

    /// Takes entry `index` of the client drop-down and closes it.
    fn mcp_pick_client(&mut self, index: usize, cx: &mut Context<Self>) {
        self.mcp.client_picker.close();
        if let Some((_, preset)) = self.mcp_picker_entries().get(index).copied() {
            self.mcp_select_client_preset(preset, cx);
        }
        cx.notify();
    }

    /// The client drop-down (ADR-3): one keyboard stop; Down, Enter or Space opens it,
    /// Up and Down move in it, Enter or Space takes the marked client and Escape
    /// closes it. Tab closes it and walks on.
    fn mcp_client_picker(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let entries = self.mcp_picker_entries();
        let count = entries.len();
        let chosen = self.mcp_picker_chosen();
        let state = self.mcp.client_picker;
        let focus = self.mcp_focus_handle(McpStop::ClientPicker, cx);
        let ring = theme::swatch(palette::FOCUS_RING);
        let options: Vec<components::DropdownOption> = entries
            .iter()
            .map(|(label, _)| components::DropdownOption::new(*label))
            .collect();
        let picked = cx.entity().downgrade();
        let dismissed = cx.entity().downgrade();
        let menu = components::dropdown_menu(
            "settings.mcp.client_picker",
            &options,
            state,
            Some(chosen),
            gpui::size(self.viewport_width, self.viewport_height),
            Rc::new(move |index, _window, cx| {
                let _ = picked.update(cx, |view, cx| view.mcp_pick_client(index, cx));
            }),
            Rc::new(move |_window, cx| {
                let _ = dismissed.update(cx, |view, cx| {
                    view.mcp.client_picker.close();
                    cx.notify();
                });
            }),
            metrics,
        );
        let click_focus = focus.clone();
        let trigger = components::dropdown_trigger(
            "settings.mcp.client_picker",
            entries[chosen].0,
            None,
            state.is_open(),
            true,
            metrics,
        )
        .w(metrics.scale(MCP_CLIENT_PICKER_WIDTH))
        .track_focus(&focus)
        .focus(move |style| style.border_2().border_color(ring))
        .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
            if matches!(event, ClickEvent::Keyboard(_)) {
                return;
            }
            window.focus(&click_focus);
            view.mcp.client_picker.toggle(Some(chosen));
            cx.notify();
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            let keystroke = &event.keystroke;
            let modifiers = &keystroke.modifiers;
            if modifiers.control || modifiers.alt || modifiers.platform {
                return;
            }
            let key = keystroke.key.as_str();
            if key == "tab" {
                view.mcp.client_picker.close();
                cx.stop_propagation();
                view.mcp_step_focus(McpStop::ClientPicker, modifiers.shift, window, cx);
                return;
            }
            if modifiers.shift || (event.is_held && matches!(key, "enter" | "space")) {
                return;
            }
            match view.mcp.client_picker.key(key, count, Some(chosen)) {
                components::DropdownKey::Picked(index) => view.mcp_pick_client(index, cx),
                components::DropdownKey::Opened
                | components::DropdownKey::Moved
                | components::DropdownKey::Closed => {}
                components::DropdownKey::Ignored => return,
            }
            cx.stop_propagation();
            window.prevent_default();
            cx.notify();
        }));
        div()
            .relative()
            .flex()
            .flex_none()
            .child(trigger)
            .children(menu)
    }

    /// The second part of the page, connecting a client (ADR-3): one row with the
    /// client drop-down, the generic transport and the token mode; where the
    /// configuration goes; the warnings that apply, one a line; the configuration as
    /// a read-only block that can be drag-selected (its copy button and "Copy config"
    /// copy the real token); then Copy and the loopback self-test (R4, R7, R9).
    #[allow(clippy::too_many_lines)]
    fn mcp_client_section(&self, running: bool, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(locale);
        let metrics = self.metrics();
        let active_preset = self.mcp.client_preset;
        let active_token_mode = self.mcp.effective_token_embed_mode();
        let is_generic = matches!(
            active_preset,
            McpClientPreset::GenericHttp | McpClientPreset::GenericStdio
        );
        let (_binary_path, is_ephemeral_appimage) = current_binary_info();

        // Generic transport sub-switch (Streamable HTTP vs stdio bridge).
        let generic_switch = is_generic.then(|| {
            components::segmented(metrics)
                .flex_none()
                .debug_selector(|| "settings.mcp.preset.generic.transport".to_owned())
                .child(
                    self.mcp_control(
                        McpStop::PresetGenericHttp,
                        components::segment(
                            redesign.transport_http,
                            active_preset == McpClientPreset::GenericHttp,
                            metrics,
                        )
                        .id("settings.mcp.preset.generic.http")
                        .debug_selector(|| "settings.mcp.preset.generic.http".to_owned())
                        .tooltip(components::tooltip(strings.preset_transport_http)),
                        |view, _by_key, _window, cx| {
                            view.mcp_select_client_preset(McpClientPreset::GenericHttp, cx);
                        },
                        cx,
                    ),
                )
                .child(
                    self.mcp_control(
                        McpStop::PresetGenericStdio,
                        components::segment(
                            redesign.transport_stdio,
                            active_preset == McpClientPreset::GenericStdio,
                            metrics,
                        )
                        .id("settings.mcp.preset.generic.stdio")
                        .debug_selector(|| "settings.mcp.preset.generic.stdio".to_owned())
                        .tooltip(components::tooltip(strings.preset_transport_stdio)),
                        |view, _by_key, _window, cx| {
                            view.mcp_select_client_preset(McpClientPreset::GenericStdio, cx);
                        },
                        cx,
                    ),
                )
        });

        // Token embed mode toggle (`EnvVar` default for project-local configs vs `Inline`).
        let token_mode_switch = components::segmented(metrics)
            .flex_none()
            .debug_selector(|| "settings.mcp.preset.token_mode".to_owned())
            .child(
                self.mcp_control(
                    McpStop::PresetTokenModeEnv,
                    components::segment(
                        redesign.token_env,
                        active_token_mode == TokenEmbedMode::EnvVar,
                        metrics,
                    )
                    .id("settings.mcp.preset.token_mode.env")
                    .debug_selector(|| "settings.mcp.preset.token_mode.env".to_owned())
                    .tooltip(components::tooltip(strings.token_mode_env)),
                    |view, _by_key, _window, cx| {
                        view.mcp_set_token_embed_mode(TokenEmbedMode::EnvVar, cx);
                    },
                    cx,
                ),
            )
            .child(
                self.mcp_control(
                    McpStop::PresetTokenModeInline,
                    components::segment(
                        redesign.token_inline,
                        active_token_mode == TokenEmbedMode::Inline,
                        metrics,
                    )
                    .id("settings.mcp.preset.token_mode.inline")
                    .debug_selector(|| "settings.mcp.preset.token_mode.inline".to_owned())
                    .tooltip(components::tooltip(strings.token_mode_inline)),
                    |view, _by_key, _window, cx| {
                        view.mcp_set_token_embed_mode(TokenEmbedMode::Inline, cx);
                    },
                    cx,
                ),
            );

        let picker_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "settings.mcp.client_picker.row".to_owned())
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(SharedString::from(redesign.client_picker)),
            )
            .child(self.mcp_client_picker(cx))
            .children(generic_switch)
            .child(token_mode_switch);

        let project_git_notice = active_preset.is_project_local_config().then(|| {
            if active_token_mode == TokenEmbedMode::Inline {
                Self::mcp_notice(
                    Tone::Warning,
                    strings.preset_git_inline_warning.to_owned(),
                    "settings.mcp.preset.git_warning",
                    metrics,
                )
            } else {
                Self::mcp_notice(
                    Tone::Info,
                    strings.preset_git_env_hint.to_owned(),
                    "settings.mcp.preset.git_hint",
                    metrics,
                )
            }
        });

        let appimage_warning =
            (active_preset.uses_stdio_bridge() && is_ephemeral_appimage).then(|| {
                Self::mcp_notice(
                    Tone::Warning,
                    strings.preset_appimage_warning.to_owned(),
                    "settings.mcp.preset.appimage_warning",
                    metrics,
                )
            });

        // Copy active preset config button (primary when running; disabled with tooltip when stopped).
        let copy_button = if running {
            let copied = self.is_copied_feedback("settings.mcp.preset.copy");
            let button = if copied {
                let check_color = theme::swatch(palette::ON_ACCENT);
                components::compact_button("", Variant::Primary, metrics)
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .text_color(check_color)
                    .child(icons::icon(
                        Icon::Check,
                        metrics.small_icon_size(),
                        check_color,
                    ))
                    .child(copy::shared_for(locale).copied_short)
            } else {
                components::compact_button(strings.preset_copy, Variant::Primary, metrics)
            };
            self.mcp_control(
                McpStop::CopyPreset,
                button
                    .id("settings.mcp.preset.copy")
                    .debug_selector(|| "settings.mcp.preset.copy".to_owned()),
                move |view, _by_key, _window, cx| {
                    view.mcp_copy_preset_config(active_preset, cx);
                },
                cx,
            )
        } else {
            components::compact_button_with_state(
                strings.preset_copy,
                Variant::Primary,
                ControlState::Disabled,
                metrics,
            )
            .id("settings.mcp.preset.copy")
            .debug_selector(|| "settings.mcp.preset.copy".to_owned())
            .tooltip(components::tooltip(strings.copy_needs_running))
        };

        // Test endpoint self-test button (secondary when running; disabled when stopped).
        let testing = matches!(self.mcp.probe_state, McpProbeState::Testing);
        let test_label = if testing {
            strings.test_endpoint_testing
        } else {
            strings.test_endpoint
        };
        let test_button = if running && !testing {
            self.mcp_control(
                McpStop::TestEndpoint,
                components::compact_button(test_label, Variant::Secondary, metrics)
                    .id("settings.mcp.test_endpoint")
                    .debug_selector(|| "settings.mcp.test_endpoint".to_owned()),
                |view, _by_key, _window, cx| view.mcp_test_endpoint(cx),
                cx,
            )
        } else {
            let btn = components::compact_button_with_state(
                test_label,
                Variant::Secondary,
                ControlState::Disabled,
                metrics,
            )
            .id("settings.mcp.test_endpoint")
            .debug_selector(|| "settings.mcp.test_endpoint".to_owned());
            if running {
                btn
            } else {
                btn.tooltip(components::tooltip(strings.copy_needs_running))
            }
        };

        // Inline result badge for Test endpoint success; full-width wrapping notice for errors
        // so long diagnostic reasons never overflow at 720x480 / 115% zoom.
        let probe_ok_badge = match &self.mcp.probe_state {
            McpProbeState::Ok { elapsed_ms } => Some(
                components::chip(
                    copy::fill(strings.test_endpoint_ok, &[("ms", &elapsed_ms.to_string())]),
                    Tone::Positive,
                    metrics,
                )
                .debug_selector(|| "settings.mcp.test_endpoint.result".to_owned()),
            ),
            _ => None,
        };
        let probe_err_notice = match &self.mcp.probe_state {
            McpProbeState::Err { message } => Some(Self::mcp_notice(
                Tone::Danger,
                message.clone(),
                "settings.mcp.test_endpoint.result",
                metrics,
            )),
            _ => None,
        };

        let path_hint = copy::fill(
            strings.preset_path_hint,
            &[("path", active_preset.config_path_hint())],
        );
        let format_chip = active_preset.format_label().to_ascii_uppercase();

        let mut section = Self::mcp_page_part("settings.mcp.client", metrics)
            .gap(metrics.scale(spacing::SNUG))
            .child(
                self.settings_section_header(redesign.connect_title, Some(redesign.connect_hint)),
            )
            .child(picker_row)
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .debug_selector(|| "settings.mcp.preset.path".to_owned())
                            .child(SharedString::from(path_hint)),
                    )
                    .child(
                        components::settings_pill_badge(format_chip, Tone::Neutral, metrics)
                            .flex_none(),
                    ),
            )
            .children(project_git_notice)
            .children(appimage_warning);

        if running && let Some(body) = self.mcp_preset_preview(active_preset) {
            let copier = cx.entity().downgrade();
            let preview_hint = if active_token_mode == TokenEmbedMode::EnvVar {
                redesign.preview_hint_env
            } else {
                strings.preview_hint
            };
            section = section
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(preview_hint)),
                )
                .child(components::readonly_code_block(
                    "settings.mcp.preset.preview",
                    &body,
                    &self.readonly_surface(),
                    Some(metrics.scale(MCP_PREVIEW_MAX_HEIGHT)),
                    // The preview masks the token; its copy button copies what a client
                    // needs, as "Copy config" does.
                    Some(Rc::new(move |_window, cx| {
                        let _ = copier.update(cx, |view, cx| {
                            view.mcp_copy_preset_config(active_preset, cx);
                        });
                    })),
                    metrics,
                ));
        }

        let copy_export_button =
            (running && active_token_mode == TokenEmbedMode::EnvVar).then(|| {
                let copied = self.is_copied_feedback("settings.mcp.preset.copy_export");
                let button = if copied {
                    components::compact_button("", Variant::Secondary, metrics)
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .text_color(theme::swatch(palette::POSITIVE))
                        .child(icons::icon(
                            Icon::Check,
                            metrics.small_icon_size(),
                            theme::swatch(palette::POSITIVE),
                        ))
                        .child(copy::shared_for(locale).copied_short)
                } else {
                    components::compact_button(
                        redesign.copy_export_cmd,
                        Variant::Secondary,
                        metrics,
                    )
                };
                button
                    .id("settings.mcp.preset.copy_export")
                    .debug_selector(|| "settings.mcp.preset.copy_export".to_owned())
                    .tooltip(components::tooltip(redesign.copy_export_cmd_tip))
                    .on_click(cx.listener(|view, _event, _window, cx| {
                        view.mcp_copy_export_command(cx);
                    }))
            });

        section = section
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(copy_button)
                    .children(copy_export_button)
                    .child(test_button)
                    .children(probe_ok_badge),
            )
            .children(probe_err_notice);

        if !running {
            return section.child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "settings.mcp.copy.reason".to_owned())
                    .child(SharedString::from(strings.copy_needs_running)),
            );
        }
        section
    }

    /// Revokes every session of one connected client (same name and version) at once.
    fn mcp_revoke_client_group(
        &mut self,
        session_ids: Vec<String>,
        client_label: String,
        cx: &mut Context<Self>,
    ) {
        let mut revoked = 0usize;
        for session_id in &session_ids {
            if self.mcp.revoke_session(session_id) {
                revoked += 1;
            }
        }
        if revoked == 0 {
            return;
        }
        self.mcp.clients_expanded.remove(&client_label);
        let strings = copy::mcp_redesign_ux::mcp_redesign_ux_for(self.workspace.locale());
        self.toast(
            Tone::Neutral,
            copy::fill(
                strings.toast_clients_revoked,
                &[("client", &client_label), ("count", &revoked.to_string())],
            ),
            None,
            cx,
        );
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
        cx.notify();
    }

    /// Unfolds or folds the sessions of one connected client.
    fn mcp_toggle_client_group(&mut self, client_label: String, cx: &mut Context<Self>) {
        if !self.mcp.clients_expanded.remove(&client_label) {
            self.mcp.clients_expanded.insert(client_label);
        }
        cx.notify();
    }

    /// The connected clients (R9, ADR-3), grouped by name and version: a client that
    /// opened five sessions is one row with "×5", its last activity and "Revoke all";
    /// unfolded, each session is a row of its own that can be revoked alone.
    #[allow(clippy::too_many_lines)]
    fn mcp_clients_section(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(locale);
        let metrics = self.metrics();
        let sessions: Vec<ActiveMcpSession> = self.mcp.active_sessions();
        let count = sessions.len();
        let subtle = theme::swatch(palette::BORDER_SUBTLE);

        // Groups in the order their most recent session is listed (most recent first);
        // each session keeps its index in that list.
        let mut groups: Vec<(String, Vec<(usize, ActiveMcpSession)>)> = Vec::new();
        for (idx, session) in sessions.into_iter().enumerate() {
            let label = session.display_label();
            match groups.iter_mut().find(|(name, _)| *name == label) {
                Some((_, members)) => members.push((idx, session)),
                None => groups.push((label, vec![(idx, session)])),
            }
        }

        let revoke_button = |selector: String, label: &'static str| {
            components::compact_button(label, Variant::Ghost, metrics)
                .text_color(Tone::Danger.text())
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .flex_none()
        };

        let body = if count == 0 {
            div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "settings.mcp.clients.empty".to_owned())
                .child(SharedString::from(strings.clients_empty))
                .into_any_element()
        } else {
            let now = crate::app::remote::now_unix();
            let mut list = div()
                .id("settings.mcp.clients.list")
                .debug_selector(|| "settings.mcp.clients.list".to_owned())
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .max_h(metrics.scale(MCP_CLIENTS_MAX_HEIGHT))
                .overflow_y_scroll()
                .rounded(px(radius::MEDIUM))
                .border_1()
                .border_color(subtle);
            for (group_idx, (label, members)) in groups.into_iter().enumerate() {
                let size = members.len();
                let expanded = size > 1 && self.mcp.clients_expanded.contains(&label);
                let proto = members[0].1.protocol_version.clone();
                let latest = members
                    .iter()
                    .map(|(_, session)| session.last_active_unix)
                    .max()
                    .unwrap_or(0);
                let active_label = copy::fill(
                    strings.clients_last_active,
                    &[("when", &copy::relative_time(latest, now, locale))],
                );
                let toggle_label = label.clone();
                let mut head = div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::TIGHT))
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HALF))
                    .when(group_idx > 0, |row| row.border_t_1().border_color(subtle))
                    .debug_selector(move || format!("settings.mcp.clients.group.{group_idx}"));
                head = if size > 1 {
                    head.child(
                        components::icon_only_button(
                            if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            metrics,
                        )
                        .id(SharedString::from(format!(
                            "settings.mcp.clients.group.{group_idx}.toggle"
                        )))
                        .debug_selector(move || {
                            format!("settings.mcp.clients.group.{group_idx}.toggle")
                        })
                        .flex_none()
                        .tooltip(components::tooltip(if expanded {
                            redesign.clients_collapse_tip
                        } else {
                            redesign.clients_expand_tip
                        }))
                        .on_click(cx.listener(
                            move |view, _event, _window, cx| {
                                view.mcp_toggle_client_group(toggle_label.clone(), cx);
                            },
                        )),
                    )
                } else {
                    head.child(
                        div()
                            .flex_none()
                            .w(metrics.hit_target())
                            .flex()
                            .justify_center()
                            .child(components::status_dot(Tone::Positive, metrics)),
                    )
                };
                head = head
                    .child(
                        div()
                            .flex_shrink()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .debug_selector(move || {
                                format!("settings.mcp.clients.group.{group_idx}.label")
                            })
                            .child(SharedString::from(label.clone())),
                    )
                    .when(size > 1, |row| {
                        row.child(
                            components::chip(format!("×{size}"), Tone::Neutral, metrics)
                                .flex_none()
                                .debug_selector(move || {
                                    format!("settings.mcp.clients.group.{group_idx}.count")
                                }),
                        )
                    })
                    .child(components::chip(proto, Tone::Neutral, metrics).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(active_label)),
                    );
                let ids: Vec<String> = members
                    .iter()
                    .map(|(_, session)| session.session_id.clone())
                    .collect();
                head = if size > 1 {
                    let group_label = label.clone();
                    head.child(
                        revoke_button(
                            format!("settings.mcp.clients.group.{group_idx}.revoke_all"),
                            redesign.clients_revoke_all,
                        )
                        .on_click(cx.listener(
                            move |view, _event, _window, cx| {
                                view.mcp_revoke_client_group(ids.clone(), group_label.clone(), cx);
                            },
                        )),
                    )
                } else {
                    let (idx, session) = &members[0];
                    let idx = *idx;
                    let revoke_sid = session.session_id.clone();
                    let revoke_label = label.clone();
                    head.child(
                        revoke_button(
                            format!("settings.mcp.clients.revoke.{idx}"),
                            strings.clients_revoke,
                        )
                        .on_click(cx.listener(
                            move |view, _event, _window, cx| {
                                view.mcp_revoke_client_session(
                                    revoke_sid.clone(),
                                    revoke_label.clone(),
                                    cx,
                                );
                            },
                        )),
                    )
                };
                list = list.child(head);
                if !expanded {
                    continue;
                }
                for (idx, session) in members {
                    let connected_label = copy::fill(
                        strings.clients_connected_at,
                        &[(
                            "when",
                            &copy::relative_time(session.created_unix, now, locale),
                        )],
                    );
                    let active_label = copy::fill(
                        strings.clients_last_active,
                        &[(
                            "when",
                            &copy::relative_time(session.last_active_unix, now, locale),
                        )],
                    );
                    let revoke_sid = session.session_id.clone();
                    let revoke_label = label.clone();
                    list = list.child(
                        div()
                            .flex()
                            .items_center()
                            .w_full()
                            .min_w_0()
                            .gap(metrics.scale(spacing::TIGHT))
                            .pl(metrics.hit_target() + metrics.scale(spacing::SNUG))
                            .pr(metrics.scale(spacing::TIGHT))
                            .py(metrics.scale(spacing::HALF))
                            .border_t_1()
                            .border_color(subtle)
                            .bg(theme::swatch(palette::SURFACE_SUNKEN))
                            .debug_selector(move || format!("settings.mcp.clients.row.{idx}"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(SharedString::from(format!(
                                        "{connected_label} · {active_label}"
                                    ))),
                            )
                            .child(
                                revoke_button(
                                    format!("settings.mcp.clients.revoke.{idx}"),
                                    strings.clients_revoke,
                                )
                                .on_click(cx.listener(
                                    move |view, _event, _window, cx| {
                                        view.mcp_revoke_client_session(
                                            revoke_sid.clone(),
                                            revoke_label.clone(),
                                            cx,
                                        );
                                    },
                                )),
                            ),
                    );
                }
            }
            list.into_any_element()
        };

        Self::mcp_page_part("settings.mcp.clients", metrics)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .px(metrics.scale(spacing::HAIRLINE))
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(strings.clients_label),
                    )
                    .when(count > 0, |row| {
                        row.child(components::settings_pill_badge(
                            count.to_string(),
                            Tone::Positive,
                            metrics,
                        ))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .id("settings.mcp.clients.hint")
                            .tooltip(components::tooltip(strings.clients_hint))
                            .child(SharedString::from(strings.clients_hint)),
                    ),
            )
            .child(body)
    }

    /// Laid out over the port field: on the frame after "Custom…" it scrolls the
    /// settings page so the field is in view, and then does nothing (ADR-3). Focus
    /// alone does not scroll a page, and the field sits below the fold.
    fn mcp_port_reveal_probe(&self, cx: &Context<Self>) -> impl IntoElement {
        let pending = self.mcp.reveal_port_pending.clone();
        let scroll = self.settings_scroll.clone();
        let pad = self.metrics().scale(spacing::BASE);
        let view = cx.entity().downgrade();
        gpui::canvas(
            move |bounds, _window, cx| {
                if !pending.get() {
                    return;
                }
                let area = scroll.bounds();
                if area.size.height <= px(0.0) {
                    return;
                }
                pending.set(false);
                let inside = bounds.origin.y >= area.origin.y + pad
                    && bounds.bottom() <= area.bottom() - pad;
                if inside {
                    return;
                }
                let offset = scroll.offset();
                let content_y = bounds.origin.y - area.origin.y - offset.y;
                let target = (content_y - area.size.height / 3.0)
                    .max(px(0.0))
                    .min(scroll.max_offset().height.max(px(0.0)));
                scroll.set_offset(gpui::point(offset.x, -target));
                if let Some(view) = view.upgrade() {
                    cx.defer(move |cx| view.update(cx, |_view, cx| cx.notify()));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// The third part of the page, the port and the token, folded under one
    /// disclosure. It opens by itself while the port field is invalid, a rotation waits
    /// for an answer or the token could not be saved, so a problem there is never
    /// hidden.
    fn mcp_advanced_section(&self, cx: &mut Context<Self>) -> Div {
        let strings = copy::mcp_for(self.workspace.locale());
        let metrics = self.metrics();
        let shown = self.mcp_advanced_shown(cx);
        // Held open, the heading is not a toggle: a press could not fold it, so it
        // says why it stays open instead of drawing a chevron that does nothing.
        let heading = if self.mcp_advanced_held(cx) {
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .debug_selector(|| "settings.mcp.advanced".to_owned())
                .child(components::section_label(strings.advanced_label, metrics))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "settings.mcp.advanced.held".to_owned())
                        .child(SharedString::from(strings.advanced_held_open)),
                )
        } else {
            div().w_full().min_w_0().child(
                self.mcp_control(
                    McpStop::Advanced,
                    components::disclosure(
                        shown,
                        strings.advanced_label,
                        strings.advanced_hint,
                        metrics,
                    )
                    .id("settings.mcp.advanced")
                    .debug_selector(|| "settings.mcp.advanced".to_owned()),
                    move |view, _by_key, _window, cx| {
                        view.mcp.advanced_open = !shown;
                        cx.notify();
                    },
                    cx,
                ),
            )
        };
        let mut section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(px(0.0))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(|| "settings.mcp.advanced.section".to_owned())
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .py(metrics.scale(spacing::SNUG))
                    .child(heading),
            );
        if !shown {
            return section;
        }

        // Loopback port input + Apply (only for a valid, changed port) + Auto (0).
        let port_valid = self.mcp_port_field_value(cx).is_some();
        let apply_enabled = self.mcp_port_apply_enabled(cx);
        let apply_button = if apply_enabled {
            self.mcp_control(
                McpStop::PortApply,
                components::compact_button(strings.port_apply, Variant::Secondary, metrics)
                    .id("settings.mcp.port.apply")
                    .debug_selector(|| "settings.mcp.port.apply".to_owned()),
                |view, _by_key, _window, cx| view.mcp_apply_port(cx),
                cx,
            )
        } else {
            components::compact_button_with_state(
                strings.port_apply,
                Variant::Secondary,
                ControlState::Disabled,
                metrics,
            )
            .id("settings.mcp.port.apply")
            .debug_selector(|| "settings.mcp.port.apply.disabled".to_owned())
        };
        let port_control = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .min_w_0()
                    .child(
                        div()
                            .relative()
                            .w(metrics.scale(MCP_PORT_FIELD_WIDTH))
                            .debug_selector(|| "settings.mcp.port".to_owned())
                            .child(self.mcp.port_field.clone())
                            .child(self.mcp_port_reveal_probe(cx)),
                    )
                    .child(apply_button)
                    .child(
                        self.mcp_control(
                            McpStop::PortAuto,
                            components::compact_button(
                                strings.port_auto,
                                Variant::Secondary,
                                metrics,
                            )
                            .id("settings.mcp.port.auto")
                            .debug_selector(|| "settings.mcp.port.auto".to_owned()),
                            |view, _by_key, _window, cx| view.mcp_use_auto_port(cx),
                            cx,
                        ),
                    ),
            )
            .when(!port_valid, |control| {
                control.child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Danger.text())
                        .debug_selector(|| "settings.mcp.port.invalid".to_owned())
                        .child(SharedString::from(strings.port_invalid)),
                )
            });
        section = section.child(
            div()
                .w_full()
                .min_w_0()
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER))
                .child(self.settings_row(
                    "mcp-port",
                    strings.port_label,
                    strings.port_hint,
                    port_control,
                )),
        );

        // Configurable approval wait timeout (15..=600s, default 120s, R8/R9).
        let timeout_valid = self.mcp_timeout_field_value(cx).is_some();
        let timeout_apply_enabled = self.mcp_timeout_apply_enabled(cx);
        let timeout_apply_button = if timeout_apply_enabled {
            self.mcp_control(
                McpStop::TimeoutApply,
                components::compact_button(strings.timeout_apply, Variant::Secondary, metrics)
                    .id("settings.mcp.timeout.apply")
                    .debug_selector(|| "settings.mcp.timeout.apply".to_owned()),
                |view, _by_key, _window, cx| view.mcp_apply_timeout(cx),
                cx,
            )
        } else {
            components::compact_button_with_state(
                strings.timeout_apply,
                Variant::Secondary,
                ControlState::Disabled,
                metrics,
            )
            .id("settings.mcp.timeout.apply")
            .debug_selector(|| "settings.mcp.timeout.apply.disabled".to_owned())
        };
        let timeout_control = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .min_w_0()
                    .child(
                        div()
                            .w(metrics.scale(MCP_PORT_FIELD_WIDTH))
                            .debug_selector(|| "settings.mcp.timeout".to_owned())
                            .child(self.mcp.timeout_field.clone()),
                    )
                    .child(timeout_apply_button)
                    .child(
                        self.mcp_control(
                            McpStop::TimeoutDefault,
                            components::compact_button(
                                strings.timeout_default,
                                Variant::Secondary,
                                metrics,
                            )
                            .id("settings.mcp.timeout.default")
                            .debug_selector(|| "settings.mcp.timeout.default".to_owned()),
                            |view, _by_key, _window, cx| view.mcp_reset_timeout(cx),
                            cx,
                        ),
                    ),
            )
            .when(!timeout_valid, |control| {
                control.child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Danger.text())
                        .debug_selector(|| "settings.mcp.timeout.invalid".to_owned())
                        .child(SharedString::from(strings.timeout_invalid)),
                )
            });
        section = section.child(
            div()
                .w_full()
                .min_w_0()
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER))
                .child(self.settings_row(
                    "mcp-timeout",
                    strings.timeout_label,
                    strings.timeout_hint,
                    timeout_control,
                )),
        );

        // Bearer Token (masked by default) + Show/Hide + Copy + Rotate (confirmed inline).
        let token_owned = self.mcp.token();
        let token_text = match token_owned.as_ref() {
            Some(token) if self.mcp.token_revealed => token.expose().to_owned(),
            Some(token) => masked_token_preview(token),
            None => strings.token_unissued.to_owned(),
        };
        let has_token = token_owned.is_some();
        let reveal_label = if self.mcp.token_revealed {
            strings.token_hide
        } else {
            strings.token_show
        };
        let mut token_buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT));
        if has_token {
            token_buttons = token_buttons
                .child(
                    self.mcp_control(
                        McpStop::TokenReveal,
                        components::compact_button(reveal_label, Variant::Secondary, metrics)
                            .id("settings.mcp.token.reveal")
                            .debug_selector(|| "settings.mcp.token.reveal".to_owned()),
                        |view, _by_key, _window, cx| view.mcp_toggle_token_reveal(cx),
                        cx,
                    ),
                )
                .child({
                    let copied = self.is_copied_feedback("settings.mcp.copy.token");
                    let button = if copied {
                        components::compact_button("", Variant::Secondary, metrics)
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .text_color(theme::swatch(palette::POSITIVE))
                            .child(icons::icon(
                                Icon::Check,
                                metrics.small_icon_size(),
                                theme::swatch(palette::POSITIVE),
                            ))
                            .child(copy::shared_for(self.workspace.locale()).copied_short)
                    } else {
                        components::compact_button(strings.token_copy, Variant::Secondary, metrics)
                    };
                    self.mcp_control(
                        McpStop::TokenCopy,
                        button
                            .id("settings.mcp.copy.token")
                            .debug_selector(|| "settings.mcp.copy.token".to_owned()),
                        |view, _by_key, _window, cx| view.mcp_copy_token(cx),
                        cx,
                    )
                });
        }
        token_buttons = token_buttons.child(
            self.mcp_control(
                McpStop::TokenRotate,
                components::compact_button(strings.token_rotate, Variant::Secondary, metrics)
                    .id("settings.mcp.token.rotate")
                    .debug_selector(|| "settings.mcp.token.rotate".to_owned()),
                |view, _by_key, _window, cx| view.mcp_request_token_rotation(cx),
                cx,
            ),
        );
        let token_control = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(if has_token {
                        theme::swatch(palette::TEXT_PRIMARY)
                    } else {
                        theme::swatch(palette::TEXT_MUTED)
                    })
                    .debug_selector(|| "settings.mcp.token".to_owned())
                    .child(SharedString::from(token_text)),
            )
            .child(token_buttons);
        section = section.child(
            div()
                .w_full()
                .min_w_0()
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER))
                .child(self.settings_row(
                    "mcp-token",
                    strings.token_label,
                    strings.token_hint,
                    token_control,
                )),
        );
        if let Some(warning) = self.mcp.token_warning() {
            section = section.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .pb(metrics.scale(spacing::SNUG))
                    .child(Self::mcp_notice(
                        Tone::Warning,
                        warning,
                        "settings.mcp.token_warning",
                        metrics,
                    )),
            );
        }
        if self.mcp.token_rotate_confirm {
            section = section.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .pb(metrics.scale(spacing::SNUG))
                    .child(
                        components::banner(Tone::Warning, metrics)
                            .debug_selector(|| "settings.mcp.token.rotate.prompt".to_owned())
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(SharedString::from(strings.token_rotate_prompt)),
                            )
                            .child(
                                self.mcp_control(
                                    McpStop::RotateConfirm,
                                    components::compact_button(
                                        strings.token_rotate_confirm,
                                        Variant::Danger,
                                        metrics,
                                    )
                                    .id("settings.mcp.token.rotate.confirm")
                                    .debug_selector(|| {
                                        "settings.mcp.token.rotate.confirm".to_owned()
                                    }),
                                    |view, _by_key, _window, cx| view.mcp_rotate_token(cx),
                                    cx,
                                ),
                            )
                            .child(
                                self.mcp_control(
                                    McpStop::RotateCancel,
                                    components::compact_button(
                                        strings.cancel,
                                        Variant::Ghost,
                                        metrics,
                                    )
                                    .id("settings.mcp.token.rotate.cancel")
                                    .debug_selector(|| {
                                        "settings.mcp.token.rotate.cancel".to_owned()
                                    }),
                                    |view, _by_key, _window, cx| view.mcp_cancel_token_rotation(cx),
                                    cx,
                                ),
                            ),
                    ),
            );
        }
        section
    }

    /// The tools a client gets, folded under a one-line heading (ADR-3): dynamically
    /// reflects Runbook Notes availability and live [`ToolPolicy`] grants, plus surfaces
    /// exposed Resources & Prompts and a direct link to AI action permissions.
    fn mcp_tools_section(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(locale);
        let metrics = self.metrics();
        let policy = self.tool_policy();
        let notes_enabled = self.notes_enabled;

        let is_note_tool = |name: &str| {
            matches!(
                name,
                "search_notes" | "get_note" | "create_note" | "update_note" | "append_note"
            )
        };
        let active_tools: Vec<&'static str> = EXPOSED_TOOL_NAMES
            .iter()
            .copied()
            .filter(|name| notes_enabled || !is_note_tool(name))
            .collect();

        let effective_grant = |name: &'static str| -> Option<shellune_core::tool_policy::Grant> {
            shellune_core::tool_policy::Capability::for_tool(name).map(|cap| policy.grant(cap))
        };

        let tool_row = |name: &'static str, first: bool| {
            let desc = mcp_tool_description(strings, name);
            let grant = effective_grant(name);
            let badge = match grant {
                Some(shellune_core::tool_policy::Grant::Never) => Some((
                    redesign.tools_policy_blocked,
                    Tone::Danger,
                    format!("settings.mcp.tool.{name}.blocked"),
                )),
                Some(shellune_core::tool_policy::Grant::Ask) => Some((
                    strings.tool_needs_approval,
                    Tone::Warning,
                    format!("settings.mcp.tool.{name}.approval"),
                )),
                Some(shellune_core::tool_policy::Grant::Always)
                    if APPROVAL_GATED_TOOL_NAMES.contains(&name) =>
                {
                    Some((
                        redesign.tools_policy_allowed,
                        Tone::Positive,
                        format!("settings.mcp.tool.{name}.allowed"),
                    ))
                }
                _ => None,
            };
            div()
                .flex()
                .items_start()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HALF))
                .when(!first, |row| {
                    row.border_t_1()
                        .border_color(theme::swatch(palette::BORDER))
                })
                .debug_selector(move || format!("settings.mcp.tool.{name}"))
                .child(
                    div()
                        .flex_none()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(name)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(SharedString::from(desc)),
                )
                .when_some(badge, |row, (label, tone, selector)| {
                    row.child(
                        components::settings_pill_badge(label, tone, metrics)
                            .flex_none()
                            .debug_selector(move || selector.clone()),
                    )
                })
        };
        let group_label = |label: &'static str, selector: &'static str, top_gap: bool| {
            div()
                .when(top_gap, |d| d.pt(metrics.scale(spacing::TIGHT)))
                .pb(metrics.scale(spacing::HAIRLINE))
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .debug_selector(move || selector.to_owned())
                .child(SharedString::from(label))
        };
        let mut list = div()
            .id("settings.mcp.tools.list")
            .debug_selector(|| "settings.mcp.tools.list".to_owned())
            .track_scroll(&self.mcp.tools_scroll)
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .max_h(metrics.scale(MCP_TOOLS_MAX_HEIGHT))
            .overflow_y_scroll()
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::SURFACE))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .child(group_label(
                strings.tools_direct_label,
                "settings.mcp.tools.direct",
                false,
            ));
        let mut first_direct = true;
        for &name in &active_tools {
            if !APPROVAL_GATED_TOOL_NAMES.contains(&name) {
                list = list.child(tool_row(name, first_direct));
                first_direct = false;
            }
        }
        list = list.child(group_label(
            strings.tools_gated_label,
            "settings.mcp.tools.gated",
            true,
        ));
        let mut first_gated = true;
        for &name in &active_tools {
            if APPROVAL_GATED_TOOL_NAMES.contains(&name) {
                list = list.child(tool_row(name, first_gated));
                first_gated = false;
            }
        }
        list = list
            .child(group_label(
                redesign.tools_resources_prompts,
                "settings.mcp.tools.resources_prompts",
                true,
            ))
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(if notes_enabled {
                        redesign.tools_resources_summary
                    } else {
                        redesign.tools_resources_summary_no_notes
                    }),
            )
            .child(
                div()
                    .pt(metrics.scale(spacing::HAIRLINE))
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(if notes_enabled {
                        redesign.tools_prompts_summary
                    } else {
                        redesign.tools_prompts_summary_no_notes
                    }),
            );

        let open = self.mcp.tools_open;
        let count_pill = copy::fill(
            redesign.tools_count_badge,
            &[("count", &active_tools.len().to_string())],
        );
        Self::mcp_page_part("settings.mcp.tools", metrics)
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div().flex_1().min_w_0().child(
                            self.mcp_control(
                                McpStop::Tools,
                                components::disclosure(
                                    open,
                                    strings.tools_label,
                                    strings.tools_hint,
                                    metrics,
                                )
                                .id("settings.mcp.tools.toggle")
                                .debug_selector(|| "settings.mcp.tools.toggle".to_owned())
                                .tooltip(components::tooltip(strings.tools_hint))
                                .child(
                                    components::settings_pill_badge(
                                        count_pill,
                                        Tone::Neutral,
                                        metrics,
                                    )
                                    .flex_none(),
                                ),
                                move |view, _by_key, _window, cx| {
                                    view.mcp.tools_open = !open;
                                    cx.notify();
                                },
                                cx,
                            ),
                        ),
                    )
                    .child(
                        components::compact_button(
                            redesign.manage_permissions,
                            Variant::Ghost,
                            metrics,
                        )
                        .flex_none()
                        .id("settings.mcp.tools.permissions")
                        .debug_selector(|| "settings.mcp.tools.permissions".to_owned())
                        .on_click(cx.listener(
                            |view, _event, window, cx| {
                                view.open_tool_permissions(window, cx);
                            },
                        )),
                    ),
            )
            .when(open, |part| part.child(list))
    }

    /// Bounded, secret-free, device-local Recent Activity audit log (persisted in
    /// `mcp_audit.json`, up to 500 entries) with tool/caller/outcome/high-risk filter
    /// controls, JSON/CSV export, and a Clear button (R7, R9).
    #[allow(clippy::too_many_lines)]
    fn mcp_audit_section(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let words = copy::tool_policy_ux::tool_policy_for(locale);
        let strings = copy::mcp_for(locale);
        let metrics = self.metrics();
        let total_events = self.mcp.audit_events_snapshot();
        let total_count = total_events.len();
        let filter = self.mcp_audit_filter(cx);
        let filtered_events: Vec<_> = total_events
            .iter()
            .filter(|ev| filter.matches(ev))
            .collect();
        let filtered_count = filtered_events.len();

        let mut header_actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        if filtered_count > 0 {
            header_actions = header_actions
                .child(
                    self.mcp_control(
                        McpStop::AuditExportJson,
                        components::compact_button(
                            strings.audit_export_json,
                            Variant::Ghost,
                            metrics,
                        )
                        .id("settings.mcp.audit.export_json")
                        .debug_selector(|| "settings.mcp.audit.export_json".to_owned()),
                        |view, _by_key, _window, cx| view.mcp_export_audit_events(false, cx),
                        cx,
                    ),
                )
                .child(
                    self.mcp_control(
                        McpStop::AuditExportCsv,
                        components::compact_button(
                            strings.audit_export_csv,
                            Variant::Ghost,
                            metrics,
                        )
                        .id("settings.mcp.audit.export_csv")
                        .debug_selector(|| "settings.mcp.audit.export_csv".to_owned()),
                        |view, _by_key, _window, cx| view.mcp_export_audit_events(true, cx),
                        cx,
                    ),
                );
        }
        if total_count > 0 {
            header_actions = header_actions.child(
                self.mcp_control(
                    McpStop::AuditClear,
                    components::compact_button(strings.audit_clear, Variant::Ghost, metrics)
                        .id("settings.mcp.audit.clear")
                        .debug_selector(|| "settings.mcp.audit.clear".to_owned()),
                    |view, _by_key, _window, cx| view.mcp_clear_audit_events(cx),
                    cx,
                ),
            );
        }

        let count_badge = if total_count > 0 && filtered_count != total_count {
            format!("{filtered_count}/{total_count}")
        } else {
            total_count.to_string()
        };
        let open = self.mcp.audit_open;
        let header = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div().flex_1().min_w_0().child(
                    self.mcp_control(
                        McpStop::Audit,
                        components::disclosure(
                            open,
                            strings.audit_label,
                            strings.audit_hint,
                            metrics,
                        )
                        .id("settings.mcp.audit.toggle")
                        .debug_selector(|| "settings.mcp.audit.toggle".to_owned())
                        .tooltip(components::tooltip(strings.audit_hint))
                        .when(total_count > 0, |toggle| {
                            toggle.child(
                                components::settings_pill_badge(
                                    count_badge,
                                    Tone::Neutral,
                                    metrics,
                                )
                                .flex_none(),
                            )
                        }),
                        move |view, _by_key, _window, cx| {
                            view.mcp.audit_open = !open;
                            cx.notify();
                        },
                        cx,
                    ),
                ),
            )
            .when(open, |row| row.child(header_actions.flex_none()));

        // Filter bar (search by tool/caller/target + outcome chips + high-risk toggle).
        let filter_bar = (total_count > 0).then(|| {
            let outcomes = [
                None,
                Some(McpAuditOutcome::ReadAllowed),
                Some(McpAuditOutcome::Approved),
                Some(McpAuditOutcome::PolicyApproved),
                Some(McpAuditOutcome::Submitted),
                Some(McpAuditOutcome::PolicySubmitted),
                Some(McpAuditOutcome::CommandSucceeded),
                Some(McpAuditOutcome::PolicyCommandSucceeded),
                Some(McpAuditOutcome::CommandTimedOut),
                Some(McpAuditOutcome::CommandWaitCancelled),
                Some(McpAuditOutcome::CommandUnknown),
                Some(McpAuditOutcome::Denied),
                Some(McpAuditOutcome::Cancelled),
                Some(McpAuditOutcome::TimedOut),
                Some(McpAuditOutcome::Failed),
            ];
            let mut pills = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE));
            for outcome in outcomes {
                let selected = self.mcp.audit_outcome_filter == outcome;
                // Only surface outcomes the user can actually find in this log.
                let (label, slug) = if let Some(value) = outcome {
                    if !selected && !total_events.iter().any(|event| event.outcome == value) {
                        continue;
                    }
                    (
                        mcp_audit_outcome_style(strings, words, value).0,
                        crate::app::mcp::outcome_wire_str(value),
                    )
                } else {
                    (strings.audit_filter_all, "all")
                };
                pills = pills.child(
                    components::segment(label, selected, metrics)
                        .id(SharedString::from(format!(
                            "settings.mcp.audit.filter.{slug}"
                        )))
                        .debug_selector(move || format!("settings.mcp.audit.filter.{slug}"))
                        .on_click(cx.listener(move |view, _event, _window, cx| {
                            view.mcp.audit_outcome_filter = outcome;
                            cx.notify();
                        })),
                );
            }
            pills = pills.child(
                components::segment(
                    strings.audit_high_risk_only,
                    self.mcp.audit_high_risk_only,
                    metrics,
                )
                .id("settings.mcp.audit.filter.high_risk")
                .debug_selector(|| "settings.mcp.audit.filter.high_risk".to_owned())
                .on_click(cx.listener(|view, _event, _window, cx| {
                    view.mcp.audit_high_risk_only = !view.mcp.audit_high_risk_only;
                    cx.notify();
                })),
            );
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .debug_selector(|| "settings.mcp.audit.filters".to_owned())
                .child(
                    div()
                        .w_full()
                        .min_w(metrics.scale(MCP_AUDIT_FILTER_MIN_WIDTH))
                        .debug_selector(|| "settings.mcp.audit.filter.query".to_owned())
                        .child(self.mcp.audit_filter_field.clone()),
                )
                .child(pills)
        });

        let body = if total_count == 0 {
            div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "settings.mcp.audit.empty".to_owned())
                .child(SharedString::from(strings.audit_empty))
                .into_any_element()
        } else if filtered_count == 0 {
            let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(locale);
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(|| "settings.mcp.audit.no_matches".to_owned())
                .child(
                    div()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(strings.audit_no_matches)),
                )
                .child(
                    components::compact_button(
                        redesign.audit_reset_filters,
                        Variant::Ghost,
                        metrics,
                    )
                    .id("settings.mcp.audit.reset_filters")
                    .debug_selector(|| "settings.mcp.audit.reset_filters".to_owned())
                    .on_click(cx.listener(|view, _event, _window, cx| {
                        view.mcp
                            .audit_filter_field
                            .update(cx, |field, cx| field.set_text("", cx));
                        view.mcp.audit_outcome_filter = None;
                        view.mcp.audit_high_risk_only = false;
                        cx.notify();
                    })),
                )
                .into_any_element()
        } else {
            let now = crate::app::remote::now_unix();
            let mut list = div()
                .id("settings.mcp.audit.list")
                .debug_selector(|| "settings.mcp.audit.list".to_owned())
                .track_scroll(&self.mcp.audit_scroll)
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .max_h(metrics.scale(MCP_AUDIT_MAX_HEIGHT))
                .overflow_y_scroll()
                .gap(metrics.scale(spacing::HAIRLINE))
                .rounded(px(radius::MEDIUM))
                .bg(theme::swatch(palette::SURFACE))
                .border_1()
                .border_color(theme::swatch(palette::BORDER))
                .p(metrics.scale(spacing::SNUG));

            for (idx, event) in filtered_events.iter().rev().enumerate() {
                let (outcome_label, outcome_tone) =
                    mcp_audit_outcome_style(strings, words, event.outcome);
                let duration_label = copy::fill(
                    strings.audit_duration_ms,
                    &[("ms", &event.duration_ms.to_string())],
                );
                let when_label = copy::relative_time(event.timestamp_unix, now, locale);
                let detail = match (
                    event.target_summary.as_deref(),
                    event.error_summary.as_deref(),
                ) {
                    (Some(target), Some(err)) => Some(format!("{target} · {err}")),
                    (Some(target), None) => Some(target.to_owned()),
                    (None, Some(err)) => Some(err.to_owned()),
                    (None, None) => None,
                };
                list = list.child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .py(metrics.scale(spacing::HAIRLINE))
                        .when(idx > 0, |row| {
                            row.border_t_1()
                                .border_color(theme::swatch(palette::BORDER))
                        })
                        .debug_selector(move || format!("settings.mcp.audit.row.{idx}"))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(metrics.scale(spacing::TIGHT))
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family(crate::app::terminal::monospace_family())
                                        .text_size(metrics.caption_size())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(SharedString::from(event.tool_name.clone())),
                                )
                                .child(components::chip(outcome_label, outcome_tone, metrics))
                                .when(event.high_risk, |row| {
                                    row.child(components::chip(
                                        strings.approval_high_risk,
                                        Tone::Danger,
                                        metrics,
                                    ))
                                })
                                .child(
                                    div()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                        .child(SharedString::from(
                                            if event.tool_name == "execute_terminal_command" {
                                                format!(
                                                    "{} · {}",
                                                    command_reference(event.id),
                                                    event.caller
                                                )
                                            } else {
                                                event.caller.clone()
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(SharedString::from(format!(
                                            "{duration_label} · {when_label}"
                                        ))),
                                ),
                        )
                        .when_some(detail, |row, summary| {
                            row.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(metrics.caption_size())
                                    .text_color(if event.error_summary.is_some() {
                                        Tone::Danger.text()
                                    } else {
                                        theme::swatch(palette::TEXT_SECONDARY)
                                    })
                                    .child(SharedString::from(summary)),
                            )
                        }),
                );
            }
            list.into_any_element()
        };

        let audit_warning_notice = self
            .mcp
            .audit_read_problem()
            .map(|reason| copy::fill(strings.audit_read_problem, &[("reason", &reason)]))
            .or_else(|| {
                self.mcp
                    .audit_write_warning()
                    .map(|reason| copy::fill(strings.audit_write_warning, &[("reason", &reason)]))
            })
            .map(|msg| Self::mcp_notice(Tone::Warning, msg, "settings.mcp.audit.warning", metrics));

        let open = self.mcp.audit_open;
        let part = Self::mcp_page_part("settings.mcp.audit", metrics)
            .child(header)
            .children(audit_warning_notice);
        if !open {
            return part;
        }
        part.children(filter_bar).child(body)
    }

    // -----------------------------------------------------------------------
    // Test Seams
    // -----------------------------------------------------------------------

    /// Shows the stopped MCP configuration with fixture-only token metadata and the
    /// advanced port and token section unfolded, so the shot shows those controls.
    #[cfg(feature = "ui-capture")]
    pub fn capture_mcp_settings(&mut self, error: bool, cx: &mut Context<Self>) {
        self.capture_settings_page(crate::app::view::settings::Item::McpServer, cx);
        self.settings_reveal_item(
            crate::app::view::settings::Category::Workspace,
            crate::app::view::settings::Item::McpServer,
        );
        self.mcp
            .set_token(Some(SecretString::new("capture-token-not-a-credential")));
        self.mcp.advanced_open = true;
        self.mcp.set_status_error(error.then(|| {
            "fixture: the requested loopback port is already in use; no listener was started"
                .to_owned()
        }));
        cx.notify();
    }

    /// Installs one already-constructed approval without an MCP client or listener.
    #[cfg(feature = "ui-capture")]
    pub fn capture_mcp_approval(
        &mut self,
        pending: shellune_mcp::PendingApproval,
        expanded: bool,
        cx: &mut Context<Self>,
    ) {
        let prune_after = self
            .mcp
            .approval_timeout
            .saturating_add(APPROVAL_PRUNE_GRACE);
        let request_id = pending.request_id();
        self.mcp_enqueue_approval(pending, prune_after, cx);
        if expanded {
            self.mcp.approval_expanded = Some(request_id);
        }
        self.mcp.shared.borrow_mut().approval_ticker = None;
        self.mcp.capture_approval_seconds_left = Some(90);
        cx.notify();
    }

    /// Whether a static MCP settings or approval fixture has arrived.
    #[cfg(feature = "ui-capture")]
    pub fn capture_mcp_ready(&self, approval: bool, error: bool) -> Result<(), String> {
        if self.mcp_running() {
            return Err("the static MCP fixture unexpectedly opened a listener".to_owned());
        }
        if approval {
            let shared = self.mcp.shared.borrow();
            if shared.pending_approvals.len() != 1 {
                return Err("the MCP approval fixture is not waiting exactly once".to_owned());
            }
            if self.mcp.capture_approval_seconds_left != Some(90) {
                return Err("the MCP approval countdown is not frozen".to_owned());
            }
            if let Some(front) = shared.pending_approvals.front()
                && approval_content_is_long(front.request().operation.full_content())
                && self.mcp.approval_expanded != Some(front.request_id())
            {
                return Err("the long MCP approval is not unfolded".to_owned());
            }
            return Ok(());
        }
        if self.settings_page_id() != ("workspace", "mcp-server") {
            return Err("the MCP settings page is not open".to_owned());
        }
        self.capture_settings_item_visible(crate::app::view::settings::Item::McpServer)?;
        if self.mcp.status_error().is_some() != error {
            return Err("the MCP settings error does not match the fixture".to_owned());
        }
        if !self.mcp.advanced_open {
            return Err("the MCP advanced section is not unfolded".to_owned());
        }
        Ok(())
    }

    /// Queues `pending` exactly as the approval task does when the server sends one.
    #[cfg(test)]
    pub(crate) fn mcp_push_approval_for_test(
        &mut self,
        pending: shellune_mcp::PendingApproval,
        cx: &mut Context<Self>,
    ) {
        let prune_after = self
            .mcp
            .approval_timeout
            .saturating_add(APPROVAL_PRUNE_GRACE);
        self.mcp_enqueue_approval(pending, prune_after, cx);
    }

    /// Gives the keyboard to one MCP stop the way a walk into it would; for the banner
    /// this is the explicit press on its surface.
    #[cfg(test)]
    pub(crate) fn mcp_focus_stop_for_test(
        &mut self,
        stop: McpStop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if stop.in_banner() {
            self.mcp.approval_key_front = self
                .mcp
                .shared
                .borrow()
                .pending_approvals
                .front()
                .map(shellune_mcp::PendingApproval::request_id);
        }
        let handle = self.mcp_focus_handle(stop, cx);
        window.focus(&handle);
        cx.notify();
    }

    /// The MCP stop that holds the keyboard, if any.
    #[cfg(test)]
    pub(crate) fn mcp_focused_stop_for_test(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<McpStop> {
        McpStop::ALL
            .iter()
            .copied()
            .find(|stop| self.mcp_focus_handle(*stop, cx).is_focused(window))
    }

    /// Makes the next copies read back `readback` instead of what the clipboard holds
    /// (`None` restores the real read-back).
    #[cfg(test)]
    pub(crate) fn mcp_force_clipboard_readback_for_test(
        &mut self,
        readback: Option<Option<String>>,
    ) {
        self.mcp.clipboard_readback = readback;
    }

    /// Whether the advanced port and token section is drawn unfolded.
    #[cfg(test)]
    pub(crate) fn mcp_advanced_shown_for_test(&self, cx: &gpui::App) -> bool {
        self.mcp_advanced_shown(cx)
    }

    /// Turns the MCP setting on or off in memory only: nothing is saved, started or
    /// stopped. Layout tests use it to draw the page of a switched-on server.
    #[cfg(test)]
    pub(crate) fn mcp_set_enabled_in_memory_for_test(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let current = self.mcp.settings();
        self.mcp.set_settings(
            McpSettings::new(enabled, current.port)
                .with_approval_timeout_secs(current.approval_timeout_secs),
        );
        cx.notify();
    }

    /// The settings page's stops in Tab order, as drawn now.
    #[cfg(test)]
    pub(crate) fn mcp_settings_stops_for_test(&self, cx: &gpui::App) -> Vec<McpStop> {
        self.mcp_settings_stops(cx)
    }

    /// How many toasts this window has shown since it opened, expired ones included.
    #[cfg(test)]
    pub(crate) fn mcp_toasts_shown_for_test(&self) -> u64 {
        self.next_toast
    }

    /// Whether the clipboard read-back `read_back` counts as holding `expected`.
    #[cfg(test)]
    pub(crate) fn mcp_clipboard_holds_for_test(expected: &str, read_back: Option<&str>) -> bool {
        clipboard_holds(expected, read_back)
    }

    /// Seconds the banner's countdown shows for the front approval, and whether it warns.
    #[cfg(test)]
    pub(crate) fn mcp_front_approval_countdown_for_test(
        &self,
        cx: &Context<Self>,
    ) -> Option<(u64, bool)> {
        self.mcp_front_approval_countdown(cx)
    }

    /// Whether the inline token-rotation question is open.
    #[cfg(test)]
    pub(crate) fn mcp_token_rotate_confirm_for_test(&self) -> bool {
        self.mcp.token_rotate_confirm
    }

    /// Whether the port field holds a port, and whether "Apply port" can be pressed.
    #[cfg(test)]
    pub(crate) fn mcp_port_input_for_test(&self, cx: &gpui::App) -> (bool, bool) {
        (
            self.mcp_port_field_value(cx).is_some(),
            self.mcp_port_apply_enabled(cx),
        )
    }

    /// Whether the front approval shows its whole content: short content always does,
    /// long content only once unfolded.
    #[cfg(test)]
    pub(crate) fn mcp_front_approval_expanded_for_test(&self) -> Option<bool> {
        let shared = self.mcp.shared.borrow();
        let request = shared.pending_approvals.front()?.request();
        Some(
            !approval_content_is_long(request.operation.full_content())
                || self.mcp.approval_expanded == Some(request.request_id),
        )
    }

    /// The masked config preview for an arbitrary [`McpClientPreset`].
    #[cfg(test)]
    pub(crate) fn mcp_preset_preview_for_test(&self, preset: McpClientPreset) -> Option<String> {
        self.mcp_preset_preview(preset)
    }

    /// Active loopback self-test state.
    #[cfg(test)]
    pub(crate) fn mcp_probe_state_for_test(&self) -> McpProbeState {
        self.mcp.probe_state.clone()
    }

    /// Overrides the loopback self-test state for deterministic narrow-layout & Tab tests.
    #[cfg(test)]
    pub(crate) fn mcp_set_probe_state_for_test(
        &mut self,
        state: McpProbeState,
        cx: &mut Context<Self>,
    ) {
        self.mcp.probe_state = state;
        cx.notify();
    }

    /// Whether the Bearer Token is currently revealed in MCP Settings.
    #[cfg(test)]
    pub(crate) fn mcp_token_revealed_for_test(&self) -> bool {
        self.mcp.token_revealed
    }

    /// Whether the ambient topbar MCP status popover is open.
    #[cfg(test)]
    pub(crate) fn mcp_status_popover_open_for_test(&self) -> bool {
        self.mcp.status_popover_open
    }

    /// Whether the displayed approval is minimized.
    #[cfg(test)]
    pub(crate) fn mcp_review_minimized_for_test(&self) -> bool {
        self.mcp.approval_minimized.is_some()
            && self.mcp.approval_minimized == self.mcp.displayed_approval_id()
    }

    #[cfg(test)]
    pub(crate) fn mcp_displayed_approval_id_for_test(&self) -> Option<Uuid> {
        self.mcp.displayed_approval_id()
    }

    /// Snapshot of in-memory Recent Activity audit events (oldest to newest).
    #[cfg(test)]
    pub(crate) fn mcp_audit_events_for_test(&self) -> Vec<McpAuditEvent> {
        self.mcp.audit_events_snapshot()
    }

    /// Appends a synthetic audit event directly for UI ring-buffer/narrow tests.
    #[cfg(test)]
    pub(crate) fn mcp_push_audit_event_for_test(
        &mut self,
        event: McpAuditEvent,
        cx: &mut Context<Self>,
    ) {
        self.mcp.push_audit_event(event);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn mcp_set_approval_timeout_for_test(&mut self, timeout: Duration) {
        self.mcp.approval_timeout = timeout;
    }

    #[cfg(test)]
    pub(crate) fn mcp_token_for_test(&self) -> Option<String> {
        self.mcp
            .token()
            .as_ref()
            .map(|token| token.expose().to_owned())
    }

    #[cfg(test)]
    pub(crate) fn mcp_pending_approval_count_for_test(&self) -> usize {
        self.mcp.pending_approval_count()
    }

    #[cfg(test)]
    pub(crate) fn mcp_call_queued_for_test(&self) -> bool {
        self.mcp
            .shared
            .borrow()
            .backend_queue
            .as_ref()
            .unwrap()
            .has_pending_for_test()
    }

    #[cfg(test)]
    pub(crate) fn mcp_running_commands_for_test(&self) -> Vec<Uuid> {
        self.mcp
            .shared
            .borrow()
            .running_commands
            .iter()
            .map(|(id, _)| *id)
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn mcp_review_target_for_test(&self, cx: &gpui::App) -> Option<String> {
        self.mcp.with_displayed_approval(|_, pending, _| {
            self.approval_display_target(&pending.request().operation, pending.session_tag(), cx)
        })
    }

    #[cfg(test)]
    pub(crate) fn mcp_front_approval_id_for_test(&self) -> Option<Uuid> {
        self.mcp
            .shared
            .borrow()
            .pending_approvals
            .front()
            .map(shellune_mcp::PendingApproval::request_id)
    }

    #[cfg(test)]
    pub(crate) fn mcp_front_approval_is_cancelled_for_test(&self) -> bool {
        self.mcp
            .shared
            .borrow()
            .pending_approvals
            .front()
            .is_some_and(shellune_mcp::PendingApproval::is_cancelled)
    }

    #[cfg(test)]
    pub(crate) fn mcp_status_error_for_test(&self) -> Option<String> {
        self.mcp.status_error()
    }

    #[cfg(test)]
    pub(crate) fn mcp_bound_port_for_test(&self) -> Option<u16> {
        self.mcp.bound_port()
    }

    /// Whether the menu under the approval card's Reject is open.
    #[cfg(test)]
    pub(crate) fn mcp_deny_menu_open_for_test(&self) -> bool {
        self.mcp.deny_menu.is_open()
    }

    /// Whether the approval card shows its rejection reason field.
    #[cfg(test)]
    pub(crate) fn mcp_deny_reason_shown_for_test(&self) -> bool {
        self.mcp.approval_deny_reason_open.is_some()
            && self.mcp.approval_deny_reason_open == self.mcp.displayed_approval_id()
    }

    /// The client whose configuration the settings page shows.
    #[cfg(test)]
    pub(crate) fn mcp_client_preset_for_test(&self) -> McpClientPreset {
        self.mcp.client_preset
    }

    /// The port saved in `mcp.json` (`0` is automatic).
    #[cfg(test)]
    pub(crate) fn mcp_saved_port_for_test(&self) -> u16 {
        self.mcp.settings().port
    }

    /// How many MCP client sessions are connected.
    #[cfg(test)]
    pub(crate) fn mcp_active_session_count_for_test(&self) -> usize {
        self.mcp.active_sessions().len()
    }

    /// The fill of the last approval card drawn and the variant of its Approve button.
    #[cfg(test)]
    pub(crate) fn mcp_approval_style_for_test(
        &self,
    ) -> Option<(crate::app::theme::Token, Variant)> {
        self.mcp.approval_style_drawn.get()
    }

    #[cfg(test)]
    pub(crate) fn mcp_last_toast_detail_for_test(&self) -> Option<String> {
        self.last_toast_detail()
    }

    #[cfg(test)]
    pub(crate) fn pane_for_test(
        &self,
        id: SessionId,
    ) -> Option<&gpui::Entity<crate::app::terminal::TerminalPane>> {
        self.pane_for(id)
    }
}

fn monitor_module_status_label<T>(
    status: &MonitorModuleStatus<T>,
) -> (&'static str, Option<String>) {
    match status {
        MonitorModuleStatus::Available(_) => ("available", None),
        MonitorModuleStatus::Unavailable { reason } => ("unavailable", Some(reason.clone())),
        MonitorModuleStatus::Error { detail } => ("error", Some(detail.clone())),
        MonitorModuleStatus::NotProbed => ("unavailable", Some("not yet probed".to_owned())),
    }
}

fn convert_monitor_metrics(
    session_id: String,
    snap: &ResourceSnapshot,
    cpu_cores: &MonitorModuleStatus<Vec<CpuCoreUsage>>,
    disk_io: &MonitorModuleStatus<Vec<DiskIoRate>>,
    include_per_core: bool,
    include_disk_io: bool,
) -> McpMonitorMetricsResult {
    let (per_core_cpu, per_core_status) = if include_per_core {
        match cpu_cores {
            MonitorModuleStatus::Available(cores) => (
                cores
                    .iter()
                    .map(|c| McpCpuCoreMetric {
                        core_index: c.core_index,
                        label: c.label.clone(),
                        usage_percent: c.usage_percent,
                    })
                    .collect(),
                None,
            ),
            MonitorModuleStatus::Unavailable { reason } => (Vec::new(), Some(reason.clone())),
            MonitorModuleStatus::Error { detail } => (Vec::new(), Some(detail.clone())),
            MonitorModuleStatus::NotProbed => (Vec::new(), None),
        }
    } else {
        (Vec::new(), None)
    };

    let (disk_io_rows, disk_io_status) = if include_disk_io {
        match disk_io {
            MonitorModuleStatus::Available(rates) => (
                rates
                    .iter()
                    .map(|r| McpDiskIoMetric {
                        device: r.device.clone(),
                        read_bytes_per_sec: r.read_bytes_per_sec,
                        write_bytes_per_sec: r.write_bytes_per_sec,
                        busy_percent: r.busy_percent,
                        active: r.active,
                    })
                    .collect(),
                None,
            ),
            MonitorModuleStatus::Unavailable { reason } => (Vec::new(), Some(reason.clone())),
            MonitorModuleStatus::Error { detail } => (Vec::new(), Some(detail.clone())),
            MonitorModuleStatus::NotProbed => (Vec::new(), None),
        }
    } else {
        (Vec::new(), None)
    };

    McpMonitorMetricsResult {
        session_id,
        captured_at_ms: snap.captured_at_ms,
        hostname: snap.host.hostname.clone(),
        os_name: snap.host.os_name.clone(),
        kernel: snap.host.kernel.clone(),
        arch: snap.host.arch.clone(),
        uptime_secs: snap.host.uptime_secs,
        load_avg: snap.host.load_avg,
        cpu_cores: snap.host.cpu_cores,
        cpu_percent: snap.cpu_percent,
        per_core_cpu,
        per_core_status,
        memory: snap.memory.as_ref().map(|m| McpMemoryMetric {
            total_bytes: m.total_bytes,
            used_bytes: m.used_bytes,
            available_bytes: m.available_bytes,
            cached_bytes: m.cached_bytes,
            usage_percent: m.usage_percent,
        }),
        swap: snap.swap.as_ref().map(|s| McpSwapMetric {
            total_bytes: s.total_bytes,
            used_bytes: s.used_bytes,
            usage_percent: s.usage_percent,
        }),
        disks: snap
            .disks
            .iter()
            .map(|d| McpDiskMountMetric {
                filesystem: d.filesystem.clone(),
                mount_point: d.mount_point.clone(),
                total_bytes: d.total_bytes,
                used_bytes: d.used_bytes,
                available_bytes: d.available_bytes,
                usage_percent: d.usage_percent,
            })
            .collect(),
        disk_io: disk_io_rows,
        disk_io_status,
        network: snap
            .net
            .iter()
            .map(|n| McpNetInterfaceMetric {
                name: n.name.clone(),
                rx_bytes_total: n.rx_bytes_total,
                tx_bytes_total: n.tx_bytes_total,
                rx_bytes_per_sec: n.rx_bytes_per_sec,
                tx_bytes_per_sec: n.tx_bytes_per_sec,
            })
            .collect(),
    }
}

fn convert_monitor_processes(
    session_id: String,
    captured_at_ms: u64,
    processes: &[ProcessEntry],
    query: Option<&str>,
    sort_by: McpMonitorProcessSort,
    limit: usize,
    active_token: Option<&SecretString>,
) -> McpMonitorProcessesResult {
    let needle = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let mut matched: Vec<&ProcessEntry> = processes
        .iter()
        .filter(|p| {
            needle.as_ref().is_none_or(|q| {
                p.command.to_lowercase().contains(q)
                    || p.command_line.to_lowercase().contains(q)
                    || p.user.to_lowercase().contains(q)
                    || p.pid.to_string().contains(q)
            })
        })
        .collect();

    matched.sort_by(|a, b| match sort_by {
        McpMonitorProcessSort::Cpu => b
            .cpu_percent
            .unwrap_or(-1.0)
            .total_cmp(&a.cpu_percent.unwrap_or(-1.0))
            .then_with(|| a.pid.cmp(&b.pid)),
        McpMonitorProcessSort::Memory => b
            .mem_percent
            .unwrap_or(-1.0)
            .total_cmp(&a.mem_percent.unwrap_or(-1.0))
            .then_with(|| b.rss_kib.unwrap_or(0).cmp(&a.rss_kib.unwrap_or(0)))
            .then_with(|| a.pid.cmp(&b.pid)),
        McpMonitorProcessSort::Pid => a.pid.cmp(&b.pid),
        McpMonitorProcessSort::Name => a
            .command
            .to_lowercase()
            .cmp(&b.command.to_lowercase())
            .then_with(|| a.pid.cmp(&b.pid)),
    });

    let total_matched = matched.len();
    let bounded = limit.clamp(1, MAX_MONITOR_PROCESSES_LIMIT);
    let truncated = total_matched > bounded;
    let mut redacted = false;

    let rows = matched
        .into_iter()
        .take(bounded)
        .map(|p| {
            let cmd = redact_sensitive_text_with_secret(&p.command, active_token);
            let cmdline = redact_sensitive_text_with_secret(&p.command_line, active_token);
            redacted |= cmd.redacted || cmdline.redacted;
            McpMonitorProcessEntry {
                pid: p.pid,
                ppid: p.ppid,
                user: p.user.clone(),
                state: p.state.clone(),
                cpu_percent: p.cpu_percent,
                mem_percent: p.mem_percent,
                rss_kib: p.rss_kib,
                elapsed: p.elapsed.clone(),
                command: cmd.text,
                command_line: cmdline.text,
            }
        })
        .collect();

    McpMonitorProcessesResult {
        session_id,
        captured_at_ms,
        processes: rows,
        total_matched,
        truncated,
        redacted,
    }
}

#[allow(clippy::too_many_arguments)]
fn convert_monitor_runtime(
    session_id: String,
    captured_at_ms: u64,
    query: &McpMonitorRuntimeQuery,
    container_overview: Option<&ContainerOverview>,
    container_runtime: Option<&ContainerRuntimeDetails>,
    ports_status: &MonitorModuleStatus<Vec<NetworkPortEntry>>,
    services_status: &MonitorModuleStatus<SystemServiceOverview>,
    active_token: Option<&SecretString>,
) -> McpMonitorRuntimeResult {
    let needle = query
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let bounded = query.limit.clamp(1, MAX_MONITOR_RUNTIME_LIMIT);
    let mut truncated = false;
    let mut redacted = false;

    let (containers_status, containers_reason, containers_engine, containers) = if !query
        .include_containers
    {
        ("skipped".to_owned(), None, None, Vec::new())
    } else if let Some(overview) = container_overview {
        let matched: Vec<_> = overview
            .containers
            .iter()
            .filter(|c| {
                needle.as_ref().is_none_or(|q| {
                    c.name.to_lowercase().contains(q)
                        || c.image.to_lowercase().contains(q)
                        || c.state.to_lowercase().contains(q)
                        || c.ports.to_lowercase().contains(q)
                        || c.id.to_lowercase().contains(q)
                })
            })
            .collect();
        if matched.len() > bounded {
            truncated = true;
        }
        let items = matched
            .into_iter()
            .take(bounded)
            .map(|c| {
                let name = redact_sensitive_text_with_secret(&c.name, active_token);
                let image = redact_sensitive_text_with_secret(&c.image, active_token);
                let status = redact_sensitive_text_with_secret(&c.status, active_token);
                let ports = redact_sensitive_text_with_secret(&c.ports, active_token);
                redacted |= name.redacted || image.redacted || status.redacted || ports.redacted;
                let live = container_runtime.and_then(|rt| rt.stats_for(&c.id));
                let port_mappings = parse_container_ports(&c.ports)
                    .into_iter()
                    .map(|m| McpMonitorContainerPort {
                        host_ip: m.host_ip,
                        host_port: m.host_port,
                        container_port: m.container_port,
                        protocol: m.protocol,
                    })
                    .collect();
                McpMonitorContainerEntry {
                    id: c.id.clone(),
                    name: name.text,
                    image: image.text,
                    state: c.state.clone(),
                    status: status.text,
                    ports: ports.text,
                    port_mappings,
                    cpu_percent: live.and_then(|s| s.cpu_percent),
                    mem_percent: live.and_then(|s| s.mem_percent),
                    mem_usage_text: live.map(|s| s.mem_usage_text.clone()),
                    net_io_text: live.map(|s| s.net_io_text.clone()),
                    block_io_text: live.map(|s| s.block_io_text.clone()),
                }
            })
            .collect();
        (
            "available".to_owned(),
            None,
            Some(overview.engine.cli_name().to_owned()),
            items,
        )
    } else {
        (
            "unavailable".to_owned(),
            Some("no container runtime detected or containers not probed".to_owned()),
            None,
            Vec::new(),
        )
    };

    let (ports_st, ports_reason, ports) = if !query.include_ports {
        ("skipped".to_owned(), None, Vec::new())
    } else {
        let (st, reason) = monitor_module_status_label(ports_status);
        let items = if let Some(list) = ports_status.data() {
            let matched: Vec<_> = list
                .iter()
                .filter(|p| {
                    needle.as_ref().is_none_or(|q| {
                        p.local_port.to_string().contains(q)
                            || p.local_address.to_lowercase().contains(q)
                            || p.protocol.label().to_lowercase().contains(q)
                            || p.state.to_lowercase().contains(q)
                            || p.process_name
                                .as_deref()
                                .is_some_and(|n| n.to_lowercase().contains(q))
                    })
                })
                .collect();
            if matched.len() > bounded {
                truncated = true;
            }
            matched
                .into_iter()
                .take(bounded)
                .map(|p| {
                    let proc_name = p.process_name.as_deref().map(|n| {
                        let s = redact_sensitive_text_with_secret(n, active_token);
                        redacted |= s.redacted;
                        s.text
                    });
                    McpMonitorPortEntry {
                        protocol: p.protocol.label().to_owned(),
                        local_address: p.local_address.clone(),
                        local_port: p.local_port,
                        peer_address: p.peer_address.clone(),
                        peer_port: p.peer_port,
                        state: p.state.clone(),
                        pid: p.pid,
                        process_name: proc_name,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        (st.to_owned(), reason, items)
    };

    let (services_st, services_reason, services_manager, services) = if !query.include_services {
        ("skipped".to_owned(), None, None, Vec::new())
    } else {
        let (st, reason) = monitor_module_status_label(services_status);
        if let Some(overview) = services_status.data() {
            let matched: Vec<_> = overview
                .services
                .iter()
                .filter(|svc| {
                    needle.as_ref().is_none_or(|q| {
                        svc.name.to_lowercase().contains(q)
                            || svc.description.to_lowercase().contains(q)
                            || svc.state.label().to_lowercase().contains(q)
                            || svc.sub_state.to_lowercase().contains(q)
                    })
                })
                .collect();
            if matched.len() > bounded {
                truncated = true;
            }
            let items = matched
                .into_iter()
                .take(bounded)
                .map(|svc| {
                    let name = redact_sensitive_text_with_secret(&svc.name, active_token);
                    let desc = redact_sensitive_text_with_secret(&svc.description, active_token);
                    redacted |= name.redacted || desc.redacted;
                    McpMonitorServiceEntry {
                        name: name.text,
                        state: svc.state.label().to_owned(),
                        sub_state: svc.sub_state.clone(),
                        load_state: svc.load_state.clone(),
                        description: desc.text,
                        pid: svc.pid,
                    }
                })
                .collect();
            (
                st.to_owned(),
                reason,
                Some(overview.manager.label().to_owned()),
                items,
            )
        } else {
            (st.to_owned(), reason, None, Vec::new())
        }
    };

    McpMonitorRuntimeResult {
        session_id,
        captured_at_ms,
        containers_status,
        containers_reason,
        containers_engine,
        containers,
        ports_status: ports_st,
        ports_reason,
        ports,
        services_status: services_st,
        services_reason,
        services_manager,
        services,
        truncated,
        redacted,
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn review_details_distinguish_recursive_deletion_and_the_new_note_metadata() {
        let locale = copy::Locale::English;
        let words = copy::tool_policy_ux::tool_policy_for(locale);
        let strings = copy::mcp_for(locale);
        let path = "/very-long-path".repeat(50);
        let delete = |id: &str, recursive| ApprovalOperation::SftpDeletePath {
            session_id: id.to_owned(),
            session_label: "production".to_owned(),
            remote_path: path.clone(),
            recursive,
        };
        let recursive = delete("first-session", true);
        assert!(recursive.target_label().contains("first-session"));
        assert!(recursive.target_label().contains(&path));
        assert_ne!(
            recursive.target_label(),
            delete("other-session", true).target_label()
        );
        assert_ne!(
            approval_scope_detail(&recursive, words, strings),
            approval_scope_detail(&delete("first-session", false), words, strings)
        );

        let update = ApprovalOperation::UpdateNote {
            note_id: "n".to_owned(),
            note_title: "before".to_owned(),
            title: "after".to_owned(),
            tags: vec!["new-tag".to_owned()],
            body: "body".to_owned(),
        };
        let detail = approval_scope_detail(&update, words, strings).unwrap();
        assert!(detail.contains("after"));
        assert!(detail.contains("new-tag"));
    }

    #[test]
    fn build_edited_payload_tracks_changes_and_rejects_non_editable_ops() {
        let exec_op = ApprovalOperation::ExecuteTerminalCommand {
            session_id: "s1".to_owned(),
            session_label: "web".to_owned(),
            command: "ls -la".to_owned(),
        };
        assert!(approval_operation_is_editable(&exec_op));
        assert_eq!(build_edited_payload(&exec_op, "ls -la"), None);
        assert_eq!(
            build_edited_payload(&exec_op, "ls -lh /var/log"),
            Some(EditedApprovalPayload::TerminalCommand {
                command: "ls -lh /var/log".to_owned(),
            })
        );

        let sftp_write = ApprovalOperation::SftpWriteFile {
            session_id: "s1".to_owned(),
            session_label: "web".to_owned(),
            remote_path: "/etc/demo.conf".to_owned(),
            content: "a=1".to_owned(),
        };
        assert!(approval_operation_is_editable(&sftp_write));
        assert_eq!(
            build_edited_payload(&sftp_write, "a=2"),
            Some(EditedApprovalPayload::SftpWriteFile {
                content: "a=2".to_owned(),
            })
        );

        let connect = ApprovalOperation::ConnectHost {
            host_id: "h1".to_owned(),
            host_name: "prod".to_owned(),
            protocol: "ssh".to_owned(),
            address: Some("10.0.0.1".to_owned()),
            port: Some(22),
            group: None,
            review_fingerprint: None,
        };
        assert!(!approval_operation_is_editable(&connect));
        assert_eq!(build_edited_payload(&connect, "10.0.0.2"), None);
    }

    #[gpui::test]
    async fn r13_t11_all_settings_subpages_render_unified_cards_within_narrow_bounds(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::app::copy::Locale;
        use crate::app::nav::Destination;
        use crate::app::theme::{ThemeChoice, Zoom};
        use crate::app::view::settings::Category;

        let assert_fits_width = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let viewport = cx.update(|window, _| window.viewport_size());
            let bounds = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} was never rendered"));
            assert!(
                bounds.origin.x >= px(-0.5)
                    && bounds.origin.x + bounds.size.width <= viewport.width + px(0.5),
                "{selector} overflows narrow viewport {viewport:?}: {bounds:?}"
            );
            bounds
        };

        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        cx.simulate_resize(gpui::size(px(720.0), px(480.0)));
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::Chinese);
                v.set_theme(ThemeChoice::Light, cx);
                v.workspace.set_zoom(Zoom::Comfortable);
                v.select(Destination::Settings, window, cx);
            });
        });
        cx.run_until_parked();

        // Security: Keys/Passwords, Host Trust, Lock Policy.
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.settings_select_category(Category::Security, cx);
            });
        });
        cx.run_until_parked();
        assert_fits_width(cx, "security.page");
        assert_fits_width(cx, "security.trust.page");
        let lock_card = assert_fits_width(cx, "settings.card.lock");
        let lock_status = assert_fits_width(cx, "security.lock.status");
        assert!(
            lock_status.origin.x >= lock_card.origin.x - px(0.5)
                && lock_status.origin.x + lock_status.size.width
                    <= lock_card.origin.x + lock_card.size.width + px(0.5),
            "lock status leaves lock card: {lock_status:?} in {lock_card:?}"
        );

        // Connection: Global Triggers card & inline trigger editor form.
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.settings_select_category(Category::Connection, cx);
                v.settings_reveal_item(
                    Category::Connection,
                    crate::app::view::settings::Item::Triggers,
                );
                v.open_trigger_editor(
                    crate::app::view::automation::Scope::Global,
                    None,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert_fits_width(cx, "settings.triggers");
        assert_fits_width(cx, "settings.triggers.list");
        assert_fits_width(cx, "settings.triggers.form");

        // Sync: WebDAV configuration card & unified status footer.
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.settings_select_category(Category::Sync, cx);
            });
        });
        cx.run_until_parked();
        let sync_card = assert_fits_width(cx, "settings.card.sync");
        for selector in [
            "settings.sync.url",
            "settings.sync.actions",
            "settings.sync.status",
        ] {
            let b = assert_fits_width(cx, selector);
            assert!(
                b.origin.x >= sync_card.origin.x - px(0.5)
                    && b.origin.x + b.size.width
                        <= sync_card.origin.x + sync_card.size.width + px(0.5),
                "{selector} leaves sync card: {b:?} in {sync_card:?}"
            );
        }

        // About: Updates card with unified status/check header.
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.settings_select_category(Category::About, cx);
            });
        });
        cx.run_until_parked();
        let update_card = assert_fits_width(cx, "settings.card.update");
        for selector in [
            "settings.row.update-auto",
            "settings.update.auto",
            "settings.update.check",
            "settings.update.status",
        ] {
            let b = assert_fits_width(cx, selector);
            assert!(
                b.origin.x >= update_card.origin.x - px(0.5)
                    && b.origin.x + b.size.width
                        <= update_card.origin.x + update_card.size.width + px(0.5),
                "{selector} leaves update card: {b:?} in {update_card:?}"
            );
        }

        // Workspace (Dark + EN): AI Providers/Rules/Templates & Local MCP Server.
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::English);
                v.set_theme(ThemeChoice::Dark, cx);
                v.settings_select_category(Category::Workspace, cx);
            });
        });
        cx.run_until_parked();
        let ai_card = assert_fits_width(cx, "settings.card.ai-providers");
        let add = assert_fits_width(cx, "settings.ai.add");
        assert!(add.left() >= ai_card.left() && add.right() <= ai_card.right() + px(0.5));
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.settings_nav
                    .select_item(super::super::settings::Item::AiRules);
                cx.notify();
            });
        });
        cx.run_until_parked();
        let rules = assert_fits_width(cx, "settings.card.ai-rules");
        for selector in ["settings.ai.rules", "settings.ai.slash"] {
            let b = assert_fits_width(cx, selector);
            assert!(b.left() >= rules.left() && b.right() <= rules.right() + px(0.5));
        }
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.settings_nav
                    .select_item(super::super::settings::Item::AiProviders);
                v.open_new_ai_provider(cx);
            });
        });
        cx.run_until_parked();
        assert_fits_width(cx, "settings.ai.editor");

        // The tools and the recent activity are folded under their headings (ADR-3).
        // The connect-a-client part and the tools are drawn only while MCP is on
        // (R3), so the setting is turned on in memory: nothing is saved or started.
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.settings_nav
                    .select_item(super::super::settings::Item::McpServer);
                v.mcp_set_enabled_in_memory_for_test(true, cx);
                v.mcp.tools_open = true;
                v.mcp.audit_open = true;
                cx.notify();
            });
        });
        cx.run_until_parked();
        let mcp_card = assert_fits_width(cx, "settings.card.mcp-server");
        for selector in [
            "settings.mcp.header",
            "settings.mcp.enabled",
            "settings.mcp.status",
            "settings.mcp.client",
            "settings.mcp.client_picker.row",
            "settings.mcp.preset.copy",
            "settings.mcp.test_endpoint",
            "settings.mcp.advanced",
            "settings.mcp.tools.list",
            "settings.mcp.audit.empty",
        ] {
            let b = assert_fits_width(cx, selector);
            assert!(
                b.origin.x >= mcp_card.origin.x - px(0.5)
                    && b.origin.x + b.size.width
                        <= mcp_card.origin.x + mcp_card.size.width + px(0.5),
                "{selector} leaves mcp-server card: {b:?} in {mcp_card:?}"
            );
        }
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.mcp.advanced_open = true;
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert_fits_width(cx, "settings.mcp.port");
        assert_fits_width(cx, "settings.mcp.timeout");
        assert_fits_width(cx, "settings.mcp.token.rotate");

        // Data: Backup export modal options card.
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.settings_select_category(Category::Data, cx);
                v.open_backup_export(cx);
            });
        });
        cx.run_until_parked();
        assert_fits_width(cx, "backup.export.vault");
        assert_fits_width(cx, "backup.export.secrets");
        assert_fits_width(cx, "backup.export.save");
    }
}
