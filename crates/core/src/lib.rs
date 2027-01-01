//! Render-independent domain model for Shellune.
//!
//! The crate deliberately has no GPUI, SSH or storage dependency: the application
//! shell, the SSH layer and the storage layer all translate into these types, which
//! is what makes session state, host validation, transfer state and secret handling
//! testable without a window or a network.
//!
//! Two rules hold for every type here:
//!
//! * state is only reported after the transition that justifies it, so a failed
//!   connection can never be rendered as a live session;
//! * user-facing text never contains a secret, which is why secrets use
//!   [`SecretString`] and errors use fixed, structured variants.

mod ai;
mod auth;
mod automation;
mod batch;
pub mod batch_templates;
mod connection;
pub mod diff;
mod error;
mod files;
pub mod fingerprint;
mod forward;
mod group;
pub mod highlight;
mod host;
mod ids;
pub mod io_budget;
mod markdown;
pub mod monitor;
mod note;
mod proxy;
pub mod redact;
mod session;
mod shell;
mod snippet;
mod syntax;
mod task;
pub mod tool_policy;
mod vault;
mod workspace;

pub use ai::{
    AI_PROVIDERS_FORMAT_VERSION, AiBookProblem, AiContextWindowProblem, AiHostRule, AiProtocol,
    AiProviderBook, AiProviderConfig, AiProviderProblem, AiReasoningEffort, AiSlashTemplate,
    DEFAULT_AI_CONTEXT_WINDOW_TOKENS, MAX_AI_BASE_URL_CHARS, MAX_AI_CONTEXT_WINDOW_TOKENS,
    MAX_AI_HOST_RULES, MAX_AI_MODEL_CHARS, MAX_AI_MODELS_PER_PROVIDER, MAX_AI_OUTPUT_LIMIT,
    MAX_AI_PROVIDER_NAME_CHARS, MAX_AI_SLASH_COMMAND_CHARS, MAX_AI_SLASH_PROMPT_CHARS,
    MAX_AI_SLASH_TEMPLATES, MAX_AI_SLASH_TITLE_CHARS, MAX_AI_SYSTEM_PROMPT_CHARS,
    MAX_AI_TEMPERATURE, MIN_AI_TEMPERATURE, ai_requires_insecure_http_confirmation,
    check_base_url as check_ai_base_url,
    check_context_window_tokens as check_ai_context_window_tokens, check_model as check_ai_model,
    check_output_limit as check_ai_output_limit, check_provider_name as check_ai_provider_name,
    check_system_prompt as check_ai_system_prompt, check_temperature as check_ai_temperature,
    estimated_context_window_tokens as estimated_ai_context_window_tokens,
    is_loopback_host as is_ai_loopback_host, normalize_slash_command as normalize_ai_slash_command,
};
pub use auth::{AuthMethod, AuthMethodKind};
pub use automation::{
    AutomationProblem, DEFAULT_LOGIN_STEP_TIMEOUT_SECS, DEFAULT_TRIGGER_MIN_INTERVAL_MS, LoginStep,
    MAX_AUTOMATION_SEND_CHARS, MAX_LOGIN_EXPECT_CHARS, MAX_LOGIN_STEP_TIMEOUT_SECS,
    MAX_LOGIN_STEPS, MAX_TRIGGER_MIN_INTERVAL_MS, MAX_TRIGGER_NAME_CHARS,
    MAX_TRIGGER_PATTERN_CHARS, MAX_TRIGGERS, MIN_TRIGGER_MIN_INTERVAL_MS, SendText, Trigger,
    TriggerAction, TriggerColor, TriggerId, check_login_script, check_triggers,
};
pub use batch::{
    BATCH_FORMAT_VERSION, BatchBook, BatchEvent, BatchEventKind, BatchProblem, BatchRun,
    BatchRunId, BatchStep, BatchTarget, BatchTask, BatchTaskId, ConfirmedBatch,
    DEFAULT_BATCH_CONCURRENCY, FailurePolicy, HostRun, HostState, MAX_BATCH_CONCURRENCY,
    MAX_BATCH_DETAIL_CHARS, MAX_BATCH_STEPS, MAX_BATCH_TARGETS, MAX_STEP_COMMAND_CHARS,
    MAX_TARGET_LABEL_CHARS, MaintenanceStep, OutputStream, RunState, StepRun, StepState,
};
pub use connection::{
    ConnectionDefaults, ConnectionPolicy, ConnectionValueError, DEFAULT_CONNECT_TIMEOUT_SECS,
    DEFAULT_KEEPALIVE_INTERVAL_SECS, DEFAULT_KEEPALIVE_MAX_MISSES, HostConnection, Keepalive,
    MAX_CONNECT_TIMEOUT_SECS, MAX_KEEPALIVE_INTERVAL_SECS, MAX_KEEPALIVE_MAX_MISSES,
};
pub use diff::{
    DEFAULT_DIFF_CONTEXT_LINES, DEFAULT_DIFF_MAX_LINES, DiffHunk, DiffLine, DiffLineKind,
    DiffOptions, TextDiff, TextDiffKind, compute_line_diff, compute_line_diff_with_options,
    compute_new_file_diff, looks_binary,
};
pub use error::{AgentKind, SecretString, SecurityError};
pub use files::{
    BrowseFailure, BrowseRequest, BrowseResponse, BrowseState, DirEntry, DirectoryListing,
    FileBrowser, FileKind, MutationAction, MutationOutcome, MutationStep, NameProblem, check_name,
    is_single_name, join_path, normalize_path, parent_path,
};
pub use fingerprint::sha256_fingerprint;
pub use forward::{
    BindExposure, Endpoint, FORWARD_FORMAT_VERSION, FORWARD_MAX_FORMAT_VERSION, ForwardBook,
    ForwardBookError, ForwardBuildError, ForwardFault, ForwardKind, ForwardRule,
};
pub use group::{
    GROUP_SEPARATOR, GROUPS_FORMAT_VERSION, GROUPS_MAX_FORMAT_VERSION, GROUPS_V2_FORMAT_VERSION,
    GroupBook, GroupBookError, GroupDefaults, GroupDefaultsError, GroupPath, GroupPathError,
    MAX_GROUP_DEPTH, MAX_GROUP_SEGMENT_CHARS,
};
pub use highlight::{
    CUSTOM_HIGHLIGHT_RULES_FORMAT_VERSION, CustomHighlightRule, CustomHighlightRuleSet,
    HighlightColorSlot, HighlightRuleId, HighlightRuleProblem, HighlightScope,
    MAX_CUSTOM_HIGHLIGHT_NAME_CHARS, MAX_CUSTOM_HIGHLIGHT_PATTERN_CHARS,
    MAX_CUSTOM_HIGHLIGHT_RULES, check_custom_highlight_rules, check_rule_name, check_rule_pattern,
    export_custom_highlight_rules_json, import_custom_highlight_rules_json,
};
pub use host::{
    AutoReconnectConfig, ConnectionRecord, ConnectionValidationError,
    DEFAULT_AUTO_RECONNECT_INITIAL_DELAY_SECS, DEFAULT_AUTO_RECONNECT_MAX_ATTEMPTS,
    DEFAULT_AUTO_RECONNECT_MAX_DELAY_SECS, DEFAULT_RDP_PORT, DEFAULT_SERIAL_BAUD, DEFAULT_SSH_PORT,
    DEFAULT_TELNET_PORT, DEFAULT_VNC_PORT, EffectiveHost, FieldSource, GlobalHostDefaults,
    HostConfig, HostValidationError, JumpFault, MAX_AUTO_RECONNECT_INITIAL_DELAY_SECS,
    MAX_AUTO_RECONNECT_MAX_ATTEMPTS, MAX_AUTO_RECONNECT_MAX_DELAY_SECS, MAX_HOST_NOTES_CHARS,
    MAX_HOST_TAG_CHARS, MAX_HOST_TAGS, MAX_SERIAL_BAUD, MAX_SERIAL_DATA_BITS, MIN_SERIAL_BAUD,
    MIN_SERIAL_DATA_BITS, Port, ProtocolKind, RdpCertificatePolicy, RdpConfig, SerialConfig,
    SerialFlow, SerialNewline, SerialParity, SerialStopBits, SshSecurityProfile, TelnetConfig,
    VncConfig, VncSecurity, X11Forwarding, connection_jump_fault,
    connection_jump_fault_with_groups, effective_jumps, jump_faults, jump_faults_with_groups,
    normalize_host_tags, resolve_effective_host, resolve_group_defaults, validate_group_jumps,
};
pub use ids::{
    AiProviderId, CredentialId, ExternalMcpServerId, ForwardId, HostId, KeyId, NoteId, PaneId,
    SessionId, TabId, TransferId,
};
pub use markdown::{
    CalloutKind, MdBlock, MdInline, TableAlign, inline_plain_text, is_safe_image_url,
    parse_inlines, parse_markdown,
};
pub use note::{
    ImportedMarkdownNote, MAX_NOTE_BODY_CHARS, MAX_NOTE_TAG_CHARS, MAX_NOTE_TAGS,
    MAX_NOTE_TEMPLATE_NAME_CHARS, MAX_NOTE_TEMPLATES, MAX_NOTE_TITLE_CHARS, NOTES_FORMAT_VERSION,
    Note, NoteBook, NoteCodeBlock, NoteProblem, NoteScope, NoteTemplate, NoteTemplateProblem,
    TemplateVarSpec, check_body as check_note_body, check_tag as check_note_tag,
    check_template_name as check_note_template_name, check_title as check_note_title,
    count_markdown_tasks, extract_code_blocks, extract_template_var_specs, extract_template_vars,
    format_note_markdown, format_note_markdown_parts, is_risky_shell_command,
    parse_imported_markdown, parse_imported_markdown_full, reset_markdown_tasks,
    substitute_template_vars, toggle_markdown_task_line,
};
pub use proxy::{ProxyConfig, ProxyKind, ProxyProblem};
pub use session::{
    Capability, EventTag, Session, SessionCapabilities, SessionFailure, SessionKind, SessionState,
    SessionTransitionError,
};
pub use shell::{LocalShell, LocalShellKind, ShellEnvVar};
pub use snippet::{
    MAX_SNIPPET_BODY_CHARS, MAX_SNIPPET_LINE_DELAY_MS, MAX_SNIPPET_NAME_CHARS,
    MAX_SNIPPET_SHORTCUT_CHARS, MAX_SNIPPET_TAG_CHARS, MAX_SNIPPET_TAGS, SNIPPETS_FORMAT_VERSION,
    SNIPPETS_MAX_FORMAT_VERSION, SNIPPETS_V2_FORMAT_VERSION, SNIPPETS_V3_FORMAT_VERSION, Snippet,
    SnippetBook, SnippetId, SnippetProblem, SnippetSendMode, Template, TemplateError,
    TemplateErrorKind, TemplatePart, TemplateVariable, check_body as check_snippet_body,
    check_line_delay_ms as check_snippet_line_delay_ms, check_name as check_snippet_name,
    check_shortcut as check_snippet_shortcut, normalize_tags as normalize_snippet_tags,
    parse_template,
};
pub use syntax::{SyntaxKind, SyntaxSpan, highlight_code};
pub use task::{
    OverwriteChoice, PARTIAL_PREFIX, PartialRecord, ResumeHint, ResumeRefusal, Transfer,
    TransferDirection, TransferEvent, TransferFailure, TransferProtocol, TransferQueue,
    TransferState, TransferUpdate, TransferUpdateError, numbered_target_name, partial_path,
    renamed_target,
};
pub use vault::{
    AiSecretMeta, CredentialMeta, HostSecretMeta, KeyRotation, ManagedKeyMeta, VaultCatalog,
    VaultError, VaultRecordVersion, VaultTombstone,
};
pub use workspace::{
    MAX_PROGRAM_TITLE_CHARS, MAX_TAB_NAME_CHARS, PaneNode, PaneTarget, PanelConfig, PanelSection,
    PendingConnection, PendingPane, RestoredNode, RestoredTab, RestoredWindow, RestoredWorkspace,
    SavedWindowBounds, SplitAxis, SplitRatio, TabAccent, TerminalMode, WORKSPACE_FORMAT_VERSION,
    WORKSPACE_V1_FORMAT_VERSION, WORKSPACE_V2_FORMAT_VERSION, WindowWorkspace, WorkspaceBuildError,
    WorkspaceIssue, WorkspaceSnapshot, WorkspaceTab, program_title_in_limits, tab_name_in_limits,
};
