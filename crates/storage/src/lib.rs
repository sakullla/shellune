//! Versioned, atomic storage for saved hosts, their groups, forwarding rules and
//! workspace snapshots (R3, R4, R10, R11, R18).
//!
//! The crate owns the user-data files:
//!
//! * `HostBook` / `HostStore` — hosts, their group labels, the recent-connection
//!   log and the favourite marks. One book, so search, grouping and the recent view can never disagree
//!   about what a host is called or which address it uses. A host may also name a
//!   jump chain and a ProxyCommand; those are references and command text. The
//!   same book holds the connections whose protocol is not SSH, each carrying its
//!   protocol explicitly: a record of a protocol this build does not know is
//!   reported instead of loaded, and a book without such records is written exactly
//!   as an older build wrote it.
//! * `GroupStore` / `GroupService` — the group tree: which paths exist, empty ones
//!   included, and the changes that keep it and the hosts agreeing when a group is
//!   moved, renamed or deleted.
//! * `ForwardStore` — saved local, remote and dynamic forwarding rules.
//! * `session_logs::SessionLogs` — local-only terminal log metadata and output preferences.
//! * `WorkspaceStore` — the workspace snapshot: tabs, pane tree and panel.
//! * `SnippetStore` — the saved commands: a name and a command body each, in their
//!   own file, with no field that could hold a credential.
//! * `PreferencesStore` — the interface choices and the custom key bindings, per
//!   platform, with a reporting reader so a damaged file is never mistaken for a
//!   default the user chose.
//! * `StoreEvent` — the closed set of log lines the host store emits, so the
//!   logging path can be tested for the absence of secrets instead of being trusted.
//! * `ImportPreview` — what one SSH configuration file would contribute, read
//!   without ever writing it, with every limitation named before anything is saved.
//! * `import` — the sessions of PuTTY, Xshell, MobaXterm, SecureCRT and CSV read
//!   into one `SourcePreview`, reviewed row by row against the saved hosts, and
//!   written with `ImportTransaction` so hosts, groups and forwarding rules change
//!   together or not at all (R4).
//! * `ShelluneData` — the portable data file a backup writes and sync uploads: the
//!   shared records, one section per platform for what differs between machines,
//!   and optionally the saved passwords sealed under a passphrase. Applying one is
//!   previewed as an `ApplyPlan`, snapshots the data files first and puts them back
//!   when a write fails. A version 2 document may instead carry the encrypted
//!   vault (see `VaultStore`), which replaces the version 1 password block and
//!   moves the accepted server identities into the ciphertext.
//! * `VaultStore` — the encrypted vault (`vault.json`): managed key bodies,
//!   shared passwords, their public metadata, the host references that use them
//!   and the accepted server identities, sealed as one AES-256-GCM ciphertext
//!   under a random data key that every unseal secret — this machine's own, the
//!   WebDAV password, the sync passphrase — can unwrap (R2, R9).
//! * `BiometricAuthenticator` / `SystemAuthenticator` — the system's user
//!   verification (Touch ID, Windows Hello, the desktop's keyring prompt)
//!   behind one interface with a silent capability query and an error model
//!   that keeps cancellation, failure, unavailability and an enrollment
//!   change apart; no fingerprint template is ever seen, stored or synced
//!   (R3, R4). `ScriptedAuthenticator` is the programmable double the tests
//!   run against, so no test raises a real system prompt.
//! * `SecurityStore` — the device-local lock policy (`security.json`): off,
//!   unlock-vault or every-sensitive-operation, the idle lock and whether
//!   this machine unlocks with biometrics. Choices about this computer, so a
//!   backup, a sync and a portable export all leave them where they are.
//!
//! Loading is strict (a damaged or newer file is reported, never guessed at) and
//! saving is atomic (a temporary file in the same directory is flushed and then
//! renamed over the target). Every failure keeps the previous file intact.
//! Reading a snapshot or a rule file does not start a process, a connection or a
//! listener.
//!
//! Secrets are deliberately absent from the host model. A password field is
//! rejected rather than loaded, and its value is not copied into the error. The
//! one place secrets live at rest is the encrypted vault and the sealed block
//! of a portable document, both of which hold them only as ciphertext.
//!
//! [`HostConfig`]: shellune_core::HostConfig

mod ai_history;
mod ai_providers;
mod audit;
mod batch;
pub mod batch_templates;
mod biometric;
mod book;
mod command_history;
mod credentials;
mod error;
mod forwarding;
mod group;
pub mod import;
mod mcp;
mod mcp_clients;
mod notes;
mod platforms;
mod portable;
mod preferences;
mod security;
pub mod session_logs;
mod snippet_io;
mod snippets;
mod ssh_config;
mod store;
pub mod templates;
mod trust;
mod vault;
mod workspace;

pub use ai_history::{
    AI_HISTORY_FORMAT_VERSION, AiConversation, AiExecutionPlan, AiHistoryBook, AiHistoryMessage,
    AiHistoryStore, AiMessageRole, AiPlanStep, AiPlanStepStatus, AiStoredToolRecord, AiStoredUsage,
    FILE_NAME as AI_HISTORY_FILE_NAME, MAX_AI_CONTEXT_LABEL_CHARS, MAX_AI_CONTEXT_LABELS,
    MAX_AI_CONVERSATIONS, MAX_AI_FINISH_REASON_CHARS, MAX_AI_MESSAGE_CHARS,
    MAX_AI_MESSAGES_PER_CONVERSATION, MAX_AI_PLAN_STEPS, MAX_AI_PLAN_SUMMARY_CHARS,
    MAX_AI_PLAN_TITLE_CHARS, MAX_AI_THREAD_TITLE_CHARS, MAX_AI_TOOL_LABEL_CHARS,
    MAX_AI_TOOL_RECORDS, MAX_AI_TOOL_STATUS_CHARS, MAX_AI_TOOL_SUMMARY_CHARS,
};
pub use ai_providers::{AiProviderStore, FILE_NAME as AI_PROVIDERS_FILE_NAME};
pub use audit::{CONFIG_KEYS, LOG_FIELDS, StoreEvent};
pub use batch::{
    BatchStore, DIRECTORY as BATCH_DIRECTORY, RUNS_DIRECTORY as BATCH_RUNS_DIRECTORY, RunLog,
    TASKS_FILE_NAME as BATCH_TASKS_FILE_NAME,
};
#[cfg(target_os = "macos")]
pub use biometric::BiometryProtectedEntry;
pub use biometric::{
    BiometricAuthenticator, BiometricCapability, BiometricError, LocalOnlyFallback,
    ScriptedAuthenticator, SystemAuthenticator, VerificationPrompt,
};
pub use book::{
    FORMAT_V2_VERSION, FORMAT_VERSION, Group, HostBook, HostEdit, LegacyGroupLabel,
    MAX_FORMAT_VERSION, RecentConnection, RecentHost, UnreadableConnection, host_matches,
    host_matches_exact, host_matches_with,
};
pub use command_history::{
    COMMAND_HISTORY_FORMAT_VERSION, CommandHistoryBook, CommandHistoryEntry, CommandHistorySource,
    CommandHistoryStore, FILE_NAME as COMMAND_HISTORY_FILE_NAME, MAX_COMMAND_HISTORY_CHARS,
    MAX_COMMAND_HISTORY_CWD_CHARS, MAX_COMMAND_HISTORY_ENTRIES,
    MAX_COMMAND_HISTORY_HOST_LABEL_CHARS,
};
pub use credentials::{
    AppSecret, CachedSecrets, MemorySecrets, SERVICE, SecretAccess, SecretError, SecretOp,
    SecretStore, SystemSecrets, host_entry_user,
};
pub use error::{BookError, PersistError, StorageError};
pub use forwarding::{FILE_NAME as FORWARD_FILE_NAME, ForwardStore};
pub use group::{
    FILE_NAME as GROUP_FILE_NAME, GroupDeletion, GroupError, GroupService, GroupStore, GroupUpdate,
};
pub use import::{
    ClientImportPlan, Duplicate, ImportCandidate, ImportClient, ImportReview, ImportTransaction,
    ReviewRow, SkippedSession, SourceError, SourceLocation, SourcePreview, SshImportApplied,
    TransactionError, TransactionOutcome,
};
pub use mcp::{
    AUDIT_FILE_NAME as MCP_AUDIT_FILE_NAME, DEFAULT_MCP_APPROVAL_TIMEOUT_SECS,
    FILE_NAME as MCP_SETTINGS_FILE_NAME, MAX_MCP_APPROVAL_TIMEOUT_SECS, MAX_MCP_AUDIT_CALLER_CHARS,
    MAX_MCP_AUDIT_EVENTS, MAX_MCP_AUDIT_SUMMARY_CHARS, MAX_MCP_AUDIT_TOOL_NAME_CHARS,
    MCP_AUDIT_FORMAT_VERSION, MCP_SETTINGS_FORMAT_VERSION, MIN_MCP_APPROVAL_TIMEOUT_SECS,
    McpAuditLog, McpAuditRecord, McpAuditRecordOutcome, McpAuditStore, McpSettings,
    McpSettingsStore,
};
pub use mcp_clients::{
    DEFAULT_EXTERNAL_MCP_TIMEOUT_SECS, ExternalMcpClientBook, ExternalMcpClientStore,
    ExternalMcpServerConfig, ExternalMcpToolOverride, ExternalMcpTransport,
    FILE_NAME as MCP_CLIENTS_FILE_NAME, MAX_EXTERNAL_MCP_ARG_CHARS, MAX_EXTERNAL_MCP_ARGS,
    MAX_EXTERNAL_MCP_COMMAND_CHARS, MAX_EXTERNAL_MCP_CWD_CHARS, MAX_EXTERNAL_MCP_KEY_NAME_CHARS,
    MAX_EXTERNAL_MCP_KEYS_PER_SERVER, MAX_EXTERNAL_MCP_NAME_CHARS, MAX_EXTERNAL_MCP_SERVERS,
    MAX_EXTERNAL_MCP_TIMEOUT_SECS, MAX_EXTERNAL_MCP_TOOL_NAME_CHARS,
    MAX_EXTERNAL_MCP_TOOL_OVERRIDES, MCP_CLIENTS_FORMAT_VERSION, MIN_EXTERNAL_MCP_TIMEOUT_SECS,
};
pub use notes::{FILE_NAME as NOTES_FILE_NAME, NoteStore};
pub use platforms::{FILE_NAME as PLATFORMS_FILE_NAME, PlatformStore};
pub use portable::{
    ApplyMode, ApplyOutcome, ApplyPlan, Change, ConflictSection, DocumentConflict, DocumentMerge,
    ExportOptions, ExportOutcome, HostOverlay, KdfParams, LocalData, LocalState, MergeSide,
    PORTABLE_FORMAT, PORTABLE_VAULT_VERSION, PORTABLE_VERSION, Platform, PlatformData,
    PlatformFallback, PlatformField, PortableError, Rebased, SNAPSHOT_DIRECTORY, SNAPSHOT_LIMIT,
    SecretBundle, SharedData, SharedPreferences, ShelluneData, Snapshot, SnapshotStore, Touched,
    TrustConflict, merge_documents, merge_recent_connections, rebase_state,
};
pub use preferences::{
    DEFAULT_BOTTOM_DRAWER_HEIGHT, DEFAULT_HISTORY_SUGGEST_MAX_LEN, DEFAULT_HISTORY_SUGGEST_MIN_LEN,
    DEFAULT_MONITOR_INTERVAL_SECS, DEFAULT_TERMINAL_LINE_HEIGHT, DEFAULT_TERMINAL_SCROLLBACK,
    FILE_NAME as PREFERENCES_FILE_NAME, KeymapEntry, KeymapPreferences, MAX_BOTTOM_DRAWER_HEIGHT,
    MAX_HISTORY_SUGGEST_MAX_LEN, MAX_HISTORY_SUGGEST_MIN_LEN, MAX_MONITOR_INTERVAL_SECS,
    MAX_TERMINAL_LINE_HEIGHT, MAX_TERMINAL_SCROLLBACK, MIN_BOTTOM_DRAWER_HEIGHT,
    MIN_HISTORY_SUGGEST_MAX_LEN, MIN_HISTORY_SUGGEST_MIN_LEN, MIN_MONITOR_INTERVAL_SECS,
    MIN_TERMINAL_LINE_HEIGHT, MIN_TERMINAL_SCROLLBACK, Preferences, PreferencesProblem,
    PreferencesStore,
};
pub use security::{
    DEFAULT_IDLE_LOCK_MINUTES, FILE_NAME as SECURITY_FILE_NAME, LockPolicy, SecurityProblem,
    SecuritySettings, SecurityStore,
};
pub use snippet_io::{
    SnippetExportFormat, SnippetImportReport, export_snippets_json, export_snippets_text,
    export_snippets_to_path, import_snippets, import_snippets_from_path,
    import_snippets_from_path_with, import_snippets_with,
};
pub use snippets::{FILE_NAME as SNIPPETS_FILE_NAME, SnippetStore};
pub use ssh_config::{
    DEFAULT_CONFIG_TEXT, ImportError, ImportLimits, ImportNote, ImportOutcome, ImportPlan,
    ImportPreview, ImportedForward, ImportedHost, JumpSpec, NoteKind, PlannedForward, SkippedHost,
    default_config_path, home_directory, resolve_path,
};
pub use store::{FILE_NAME, HostStore, StorageLock, write_atomic_file};
pub use trust::{
    HostKey, HostTrust, KnownHostImportConflict, KnownHostSkip, KnownHostSkipKind,
    KnownHostsImportReport, KnownHostsParseReport, KnownHostsPreview, ParsedKnownHost,
    TRUST_BASE_FORMAT_VERSION, TRUST_FILE_NAME, TRUST_FORMAT_VERSION, TrustEntry, TrustError,
    TrustStore, TrustVerdict, format_openssh_known_hosts, is_sha256_fingerprint,
    parse_openssh_known_hosts,
};
pub use vault::{
    AiSecretState, HostReference, HostSecretState, KeySource, LOCAL_MASTER_FILE_NAME,
    LOCAL_MASTER_FORMAT, LOCAL_MASTER_FORMAT_VERSION, LocalMasterStore, MigrationReport,
    PassphrasePurpose, UnsealSource, VAULT_AI_SECRET_FORMAT_VERSION, VAULT_BASE_FORMAT_VERSION,
    VAULT_FILE_NAME, VAULT_FORMAT, VAULT_FORMAT_VERSION, VAULT_HOST_SECRET_FORMAT_VERSION,
    VAULT_MCP_CLIENT_SECRET_FORMAT_VERSION, VaultAiSecretRecord, VaultCipher, VaultContent,
    VaultCredentialRecord, VaultHostSecretRecord, VaultKeyRecord, VaultMcpClientSecretRecord,
    VaultStore, VaultStoreError, WrapRecord, default_local_master_kdf,
};
pub use workspace::{FILE_NAME as WORKSPACE_FILE_NAME, WorkspaceStore};
