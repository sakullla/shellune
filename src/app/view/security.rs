//! The settings' "keys and passwords" page: the whole life of the managed SSH
//! keys and shared connection passwords the vault keeps (R1, ADR-7).
//!
//! Everything the page lists is public metadata - name, algorithm, fingerprint,
//! the connections that reference a record - because that is all a list, a log
//! line or a sync merge may ever see. The secrets live in the encrypted vault
//! and are read for one operation at a time: showing a password reveals it
//! until the page moves on, a private key export asks for its own one-time
//! passphrase and a second confirmation before it may be plain, and a
//! connection receives a one-time key body handed straight to the attempt.
//!
//! Every write is one background job: the vault is opened with this machine's
//! local unseal secret, the change is applied to the opened content as a whole,
//! and the vault is saved atomically - so an import, a rotation or a deletion
//! either lands complete or leaves the last good file exactly as it was. The
//! UI thread only ever sees the state without secrets and a notice that names
//! what happened; the window keeps drawing while the job runs.

mod catalog;
mod commands;
mod credentials;
mod deletion;
mod inspector;
mod library;
mod rotation;
mod trust;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::prelude::*;
use gpui::{
    App, Context, Div, Entity, FontWeight, KeyDownEvent, ScrollHandle, SharedString, Stateful,
    Window, div, px,
};
use shellune_core::{
    AiProviderId, ConnectionRecord, CredentialId, CredentialMeta, ExternalMcpServerId, HostConfig,
    HostId, KeyId, ManagedKeyMeta, SecretString, VaultRecordVersion,
};
use shellune_ssh::{keys as keys_api, ssh_randomart_from_fingerprint};
#[cfg(target_os = "macos")]
use shellune_storage::BiometryProtectedEntry;
use shellune_storage::{
    AiSecretState, AppSecret, BiometricAuthenticator, BiometricCapability, BiometricError,
    HostReference, HostSecretState, KdfParams, LocalMasterStore, LocalOnlyFallback, LockPolicy,
    PassphrasePurpose, SecretStore, SecuritySettings, SecurityStore, SystemAuthenticator,
    TrustEntry, UnsealSource, VaultContent, VaultCredentialRecord, VaultKeyRecord,
    VaultMcpClientSecretRecord, VaultStore, VaultStoreError, VerificationPrompt,
    default_local_master_kdf, format_openssh_known_hosts,
};

use super::ShelluneView;
use super::shell::{ModalBehaviour, ModalContent};
use crate::app::components::{self, ControlState, Variant, checkbox};
use crate::app::copy::{self, Locale, SecurityStrings};
use crate::app::icons::Icon;
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Metrics, Tone, palette, spacing};
use crate::app::workspace::SectionStatus;

/// Minimum available width (before zoom) at which the home vault workbench uses a
/// side-by-side master-detail layout instead of a single column.
const VAULT_SPLIT_MIN_WIDTH: f32 = 760.0;

/// Width of the master-detail right column, before zoom.
const VAULT_DETAIL_WIDTH: f32 = 360.0;

/// Maximum height of the multi-line PEM key editor before scrolling, before zoom.
const PEM_AREA_MAX_HEIGHT: f32 = 128.0;

/// Minimum width of the trusted-hosts search input before wrapping, before zoom.
const TRUST_SEARCH_MIN_WIDTH: f32 = 180.0;

/// Filter applied to the vault workbench lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SecurityFilter {
    /// Both SSH keys and shared passwords.
    #[default]
    All,
    /// SSH keys only.
    Keys,
    /// Shared passwords only.
    Credentials,
    /// Records not referenced by any saved connection.
    Unused,
    /// Records worth a look: an RSA key below the recommended size, a weak
    /// password.
    Attention,
}

impl SecurityFilter {
    pub(crate) const ALL: [Self; 5] = [
        Self::All,
        Self::Keys,
        Self::Credentials,
        Self::Unused,
        Self::Attention,
    ];

    fn selector(self) -> &'static str {
        match self {
            Self::All => "security.filter.all",
            Self::Keys => "security.filter.keys",
            Self::Credentials => "security.filter.credentials",
            Self::Unused => "security.filter.unused",
            Self::Attention => "security.filter.attention",
        }
    }

    fn label(self, strings: &'static SecurityStrings) -> &'static str {
        match self {
            Self::All => strings.filter_all,
            Self::Keys => strings.filter_keys,
            Self::Credentials => strings.filter_credentials,
            Self::Unused => strings.filter_unused,
            Self::Attention => strings.filter_attention,
        }
    }
}

/// Which open connection draft should automatically bind a newly created vault record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingVaultBind {
    /// Bind the created/imported `KeyId` to the open SSH host draft.
    SshManagedKey,
    /// Bind the created `CredentialId` to the open SSH host draft.
    SshSharedCredential,
    /// Bind the created `CredentialId` to the open RDP/VNC desktop connection draft (R11).
    DesktopSharedCredential,
}

/// Persistent two-stage key rotation state surviving dialog closes until the user
/// explicitly confirms deployment and retires (or chooses to keep) the old key (R1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingKeyRotation {
    pub(crate) previous_key: KeyId,
    pub(crate) previous_name: String,
    pub(crate) new_key: KeyId,
    pub(crate) public_key: String,
    pub(crate) moved_count: usize,
}

/// The least and the most characters a generated password may have.
const PASSWORD_LENGTH_MIN: usize = 8;
const PASSWORD_LENGTH_MAX: usize = 128;

/// The default length of a generated password, between the two bounds.
const PASSWORD_LENGTH_DEFAULT: usize = 20;

/// The floor below which an imported RSA key is refused outright (R1: a key
/// whose parameters are not supported must not be imported).
const RSA_IMPORT_FLOOR_BITS: usize = 2048;

/// The size this build itself generates. An imported RSA key between the floor
/// and this size is accepted with a warning: refusing it would block a key a
/// server still requires while saying nothing about why, and the warning is
/// what tells the reader a replacement is worth planning.
const RSA_GENERATED_BITS: usize = 3072;

/// How long a copied password stays on the clipboard before this app clears it
/// again - only when the clipboard still holds exactly what was copied, so a
/// later copy of something else is never overwritten.
const CLIPBOARD_CLEAR_AFTER: Duration = Duration::from_secs(30);

/// How long a shown password stays drawn before it hides by itself.
const REVEAL_HIDE_AFTER: Duration = Duration::from_secs(30);

/// Width of the security page's dialog, in logical pixels before the text scale.
const DIALOG_WIDTH: f32 = 560.0;

/// Width of the lock page's idle-minutes field, in logical pixels before the
/// text scale: a three-digit number and nothing more.
const IDLE_FIELD_WIDTH: f32 = 84.0;

// ---------------------------------------------------------------------------
// The page's state
// ---------------------------------------------------------------------------

/// The settings page of the vault: its lists, its one dialog, and the state of
/// the one background job that may be running.
pub(crate) struct SecurityPage {
    /// The search that narrows both lists.
    search: Entity<TextField>,
    /// The search that narrows the host-trust list of the security category's
    /// trust page (R7).
    trust_search: Entity<TextField>,
    /// The idle-lock minutes of the lock page, as they stand on this device.
    idle_field: Entity<TextField>,
    /// The vault as this window last read or wrote it, unlocked.
    ///
    /// `None` while no vault of this machine has been opened (or created) yet.
    /// Reads for one operation clone out of it; writes replace it with what the
    /// job saved. The lock of this device clears it (ADR-4): a locked vault
    /// holds no secret in memory, so every reader - the connection path, the
    /// page, a background sync - sees nothing until it is unlocked again.
    content: Option<VaultContent>,
    /// The device-local lock: its policy, its biometric setting and whether the
    /// vault is locked right now (R3, R4, ADR-4).
    lock: VaultLock,
    /// A verification already paid for lets one passage of the connection
    /// gate through: the resumed dial must not ask again for the pass it just
    /// got, and the next connection must (R3).
    pub(crate) operation_granted: bool,
    /// A vault job is running on the background executor.
    busy: bool,
    /// The vault is being opened at start-up; nothing may start meanwhile.
    warming: bool,
    /// Why the vault could not be opened at start-up, when it could not.
    open_problem: Option<String>,
    /// The notice of the last operation: its tone and its sentence, never a
    /// secret.
    notice: Option<(Tone, String)>,
    /// Filter applied to the vault lists.
    filter: SecurityFilter,
    /// Keyboard cursor across the visible vault rows.
    cursor: Option<SecurityRecord>,
    /// Focus handle for keyboard navigation on the vault lists.
    list_focus: gpui::FocusHandle,
    /// The buttons of the cursor's row, as places Tab stops at.
    row_focus: [gpui::FocusHandle; commands::ROW_COMMANDS],
    /// The controls beside the search, as places Tab stops at.
    tool_focus: [gpui::FocusHandle; commands::TOOLS],
    /// The unlock button of the locked vault on the hosts page.
    unlock_focus: gpui::FocusHandle,
    /// The control of the vault that has the keyboard, as of the last frame.
    held_stop: Option<(gpui::FocusHandle, commands::Stop)>,
    /// Whether a dialog covered the vault in the last frame.
    held_covered: bool,
    /// The record whose context menu was opened last, and where.
    row_menu: Option<commands::RowMenu>,
    /// Scroll handle of the left master list in the split workbench.
    list_scroll: gpui::UniformListScrollHandle,
    catalog: std::cell::OnceCell<Vec<catalog::Entry>>,
    query: String,
    /// Scroll handle of the right detail pane in the split workbench.
    detail_scroll: ScrollHandle,
    public_expanded: bool,
    pending_unbind: Option<(SecurityRecord, HostId)>,
    /// Pending connection-dialog target to bind when an inline creation finishes.
    pending_bind: Option<PendingVaultBind>,
    /// The record whose detail card is drawn.
    detail: Option<SecurityRecord>,
    /// Whether the detail card shows the password. Reset by every move, so a
    /// reveal never survives into the next record or the next visit.
    revealed: bool,
    /// Bumped by every reveal: the auto-hide timer only hides its own reveal.
    reveal_generation: u64,
    /// Bumped by every password copy: the clipboard timer only clears its own.
    clipboard_generation: u64,
    /// The one dialog the page has open.
    dialog: Option<SecurityDialog>,
    /// The new public key a finished rotation asks the user to deploy, drawn
    /// until it is dismissed.
    rotation_public_key: Option<String>,
    /// Two-stage key rotation state holding the old key for explicit Stage 2 retirement (R1).
    pending_rotation: Option<PendingKeyRotation>,
    /// In-memory local unseal secret unlocked via local master passphrase or macOS
    /// `BiometryProtectedEntry`; dropped and zeroized immediately on lock (R4).
    local_unseal_secret: Option<SecretString>,
    trust: trust::State,
    /// Whether local `known_hosts.json` has entries pending reconciliation into Vault (R3).
    trust_sync_dirty: bool,
    /// The connection book as it was when the running job started - SSH hosts
    /// and desktop connections alike - kept so the job's reference changes can
    /// be replayed onto the book as it stands when the job ends, instead of
    /// overwriting edits made meanwhile.
    job_book: Option<Vec<ConnectionRecord>>,
    /// The scroll handle of the open dialog's body.
    dialog_scroll: ScrollHandle,
    /// This window's name as a writer of vault records, drawn once per run.
    ///
    /// It is the same identity the sync state keeps (`sync-state.json`), so a
    /// record this window writes and a vault a sync merges agree on who wrote
    /// what, and two app runs never invent two identities for one machine.
    device: String,
    /// Monotonic generation bumped on every vault open or lock, preventing stale
    /// background unseals from populating `content` after the user locked.
    vault_epoch: u64,
    /// Monotonic generation bumped on every system verification or lock, preventing
    /// stale verification callbacks from mutating a newer lock state.
    verify_epoch: u64,
    /// In-place verification cancellation/failure reason per desktop session, shown
    /// directly on the session's failure card without expanding raw diagnostics.
    session_verify_failures: std::collections::HashMap<shellune_core::SessionId, String>,
    /// Whether a test holds the finish of one job, to draw the busy state the
    /// window shows while work is in flight (the same shape as the sync
    /// panel's held finish).
    #[cfg(test)]
    hold_finish: bool,
    /// The held job result, until the test releases it.
    #[cfg(test)]
    held: Option<SecurityResult>,
    /// Holds the finish of a system verification so tests can assert the waiting UI.
    #[cfg(test)]
    hold_verify: bool,
    /// The held verification answer and its epoch, until the test releases it.
    #[cfg(test)]
    held_verify: Option<(u64, Result<(), BiometricError>)>,
    /// Holds the finish of `vault_open_quietly` so tests can assert warming/lock races.
    #[cfg(test)]
    hold_open: bool,
    /// The held background vault open result and its epoch, until the test releases it.
    #[cfg(test)]
    held_open: Option<(u64, Result<Option<VaultContent>, String>)>,
    /// Optional save path injected by tests so `security_prompt_export_path` can run
    /// end-to-end without a native OS file picker dialog.
    #[cfg(test)]
    export_prompt_path: Option<PathBuf>,
    /// Remembered host passwords waiting for the next vault job (ADR-4): a form
    /// save, a migration and a deletion each add theirs, and one job writes
    /// them all, so a few hundred changes are one save of the vault.
    pending_host_secrets: BTreeMap<HostId, PendingHostSecret>,
    /// AI provider API keys waiting to be sealed into or tombstoned in the vault (R5).
    pending_ai_secrets: BTreeMap<AiProviderId, PendingAiSecret>,
    /// The AI provider form whose save waits for its API key change to reach the vault (R5).
    ai_form_save: Option<AiProviderFormSave>,
    /// The AI API key vault job running now, when the running job is one.
    ai_job: Option<AiSecretsJob>,
    /// External MCP client env/header secrets waiting to be sealed into the vault (R7, v5).
    pending_mcp_client_secrets: BTreeMap<ExternalMcpServerId, PendingMcpClientSecret>,
    /// The External MCP client form whose save waits for its secrets to reach the vault (R7).
    mcp_client_form_save: Option<McpClientFormSave>,
    /// The External MCP client secret vault job running now, when the running job is one.
    mcp_client_job: Option<McpClientSecretsJob>,
    /// The host form whose save waits for its password to be in the vault
    /// (R1): its record is written only once the vault holds the password.
    host_form_save: Option<HostFormSave>,
    /// The host password job running now, when the running job is one.
    host_job: Option<HostSecretsJob>,
    /// Hosts whose old `host-<uuid>` entry is deleted once the vault holds
    /// their password (R3). An entry whose deletion failed stays here and is
    /// tried again after the next vault job.
    legacy_forget: BTreeSet<HostId>,
    /// The passwords the running batch read from old entries, moved into the
    /// vault as one job when the run ends (ADR-5).
    batch_migrations: Option<crate::app::batch::BatchMigrations>,
    /// A backup import is writing the vault file: no vault job starts until
    /// it ends, so neither save drops what the other wrote.
    import_writing: bool,
    /// A backup import that waits for the running vault job to end.
    import_waiting: Option<VaultWriterTask>,
    /// A sync job runs and may write the vault file: no vault job starts
    /// until it ended and its vault was re-read, so a host password save
    /// cannot drop the passwords the sync pulled (R4).
    sync_writing: bool,
}

/// Work that writes the vault outside a vault job, started once none runs.
pub(crate) type VaultWriterTask = Box<dyn FnOnce(&mut ShelluneView, &mut Context<ShelluneView>)>;

/// One remembered host password change waiting for the vault.
#[derive(Clone, Debug)]
pub(crate) enum PendingHostSecret {
    /// The vault keeps this password for the host.
    Set(SecretString),
    /// The password read from the host's old entry (R3): the vault keeps it
    /// only while it still has no record for the host, so a password or a
    /// deletion a sync brought in meanwhile is not overwritten by it.
    Migrate(SecretString),
    /// The vault deletes the host's password (a tombstone).
    Remove,
}

/// One pending AI provider API key change waiting for the next vault job (R5).
#[derive(Clone)]
enum PendingAiSecret {
    /// Save or replace the provider's encrypted API key in `vault.json` v4.
    Set(SecretString),
    /// Remove (tombstone) the provider's API key from the vault.
    Remove,
}

/// An AI provider form save waiting for its API key change to seal into the Vault (R5).
pub(crate) struct AiProviderFormSave {
    /// Provider identifier whose API key is being set or removed.
    pub(crate) id: AiProviderId,
    /// Editor target id (`None` for a newly created provider, `Some(id)` when editing).
    pub(crate) editing: Option<AiProviderId>,
    /// Snapshot of `AiProviderBook` at submit time so concurrent sync/import/edits
    /// can be 3-way rebased onto the live book before committing.
    pub(crate) base_book: shellune_core::AiProviderBook,
    /// Pre-validated next `AiProviderBook` produced from `base_book`.
    pub(crate) next_book: shellune_core::AiProviderBook,
}

/// What one in-flight AI API key vault job carries.
struct AiSecretsJob {
    /// API key changes currently being sealed/tombstoned in `vault.json`.
    changes: BTreeMap<AiProviderId, PendingAiSecret>,
    /// Pending `ai_providers.json` commit waiting on this Vault write, if any.
    form: Option<AiProviderFormSave>,
}

/// One pending external MCP client secret change waiting for the next vault job (R7).
#[derive(Clone)]
enum PendingMcpClientSecret {
    /// Save or replace the server's encrypted env/header secrets in `vault.json` v5.
    Set(VaultMcpClientSecretRecord),
    /// Remove the server's stored secrets from the vault.
    Remove,
}

/// An External MCP server form save waiting for its encrypted secrets to seal into Vault v5 (R7).
pub(crate) struct McpClientFormSave {
    /// Server identifier whose env/header secrets are being set or removed.
    pub(crate) id: ExternalMcpServerId,
    /// Pre-validated next `ExternalMcpClientBook` to commit once the Vault write succeeds.
    pub(crate) next_book: shellune_storage::ExternalMcpClientBook,
    /// Whether the server should connect automatically after saving.
    pub(crate) should_connect: bool,
}

/// What one in-flight external MCP client secret vault job carries.
struct McpClientSecretsJob {
    changes: BTreeMap<ExternalMcpServerId, PendingMcpClientSecret>,
    form: Option<McpClientFormSave>,
}

/// The change a host or connection form saves.
pub(crate) enum HostFormEdit {
    /// An SSH host.
    Ssh(shellune_storage::HostEdit),
    /// A connection of another protocol.
    Connection(crate::app::hosts::ConnectionEdit),
}

impl HostFormEdit {
    /// The record the form saves, as the connection book holds it.
    fn record(&self) -> ConnectionRecord {
        match self {
            Self::Ssh(edit) => ConnectionRecord::Ssh(edit.host().clone()),
            Self::Connection(edit) => edit.record().clone(),
        }
    }
}

/// A form save that waits for the vault to hold the password it remembers.
pub(crate) struct HostFormSave {
    /// What the form saves.
    pub(crate) edit: HostFormEdit,
    /// The record the form was opened on, `None` for a new one: the finish
    /// only closes the form that asked.
    pub(crate) editing: Option<HostId>,
    /// Whether the record is connected to once it is written.
    pub(crate) connect: bool,
}

/// What one host password job carries.
struct HostSecretsJob {
    /// The changes it writes.
    changes: BTreeMap<HostId, PendingHostSecret>,
    /// The form save it completes, when one asked.
    form: Option<HostFormSave>,
}

/// The lock of this one device: what it asks before the vault may be read, and
/// whether it is asking right now (R3, R4, ADR-4).
///
/// The policy and the biometric switch are device-local `security.json`
/// choices that never travel. `locked` is this window's memory of the vault:
/// locking clears the opened content, unlocking verifies once with the system
/// and opens the file again. A system that cannot verify leaves the vault
/// locked; nothing here is ever treated as a pass on silence.
pub(crate) struct VaultLock {
    /// The saved choices of this machine, as they stand on disk.
    settings: SecuritySettings,
    /// Why the saved choices could not be used, when they could not.
    problem: Option<shellune_storage::SecurityProblem>,
    /// The system's user verification. The production implementation of the
    /// platform in production; the tests hand in a `ScriptedAuthenticator` so
    /// no test ever raises a real prompt.
    authenticator: Arc<dyn BiometricAuthenticator>,
    /// Whether a device-local master passphrase file (`vault-local-master.json`)
    /// is configured on this machine (R4).
    local_master_configured: bool,
    /// Whether the vault is locked on this device. Locking cleared the opened
    /// content; a new secret read needs one verification first.
    locked: bool,
    /// A system verification is running; the answer decides what continues.
    verifying: bool,
    /// What runs when the running verification succeeds, in order: the unlock
    /// first, then the one operation that asked for it. A denial or a
    /// cancellation drops the whole queue - a cancelled prompt is never a pass.
    pending: Vec<SecurityPending>,
    /// The wall-clock moment the idle lock fires. Wall clock, not a monotonic
    /// one, so a system sleep that outlasts the idle time counts as idle the
    /// moment the machine is back.
    idle_deadline: Option<SystemTime>,
    /// Bumped by every schedule and every fire; a timer only acts on its own.
    idle_generation: u64,
}

/// One step that waits for a system verification before it runs.
#[derive(Clone, Debug)]
pub(crate) enum SecurityPending {
    /// Open the vault of this machine; what follows needs it open.
    Unlock,
    /// Show the password of one record on the keys page.
    Reveal(CredentialId),
    /// Copy the password of one record, without drawing it.
    Copy(CredentialId),
    /// Continue the connection the chain form was about to dial, bound to the
    /// originating session (once parked/registered) and target host so tab
    /// switches or opening another host never lose or cross-route the verification.
    ResumeChain {
        session: Option<shellune_core::SessionId>,
        host: HostId,
        take_panel: bool,
    },
    /// Start one desktop session whose shared password the vault holds.
    Desktop(shellune_core::SessionId),
    /// Start one Telnet session whose proxy or jump hosts read the vault (R6).
    Telnet(shellune_core::SessionId),
    /// Run the login script of one live session, which sends a vault password (R3).
    /// A cancel skips the script; the session itself stays as it is.
    LoginScript(shellune_core::SessionId),
    /// Hand one waiting login step its vault password after the vault locked while
    /// the script ran (R3). A cancel fails that step; the session stays as it is.
    LoginSecret {
        session: shellune_core::SessionId,
        step: usize,
        credential: shellune_core::CredentialId,
    },
    /// Write the private-key export with pre-validated parameters after verification (R1, R4).
    ExportKey {
        key: Arc<ManagedKeyMeta>,
        passphrase: Option<SecretString>,
        options: keys_api::KeyExportOptions,
    },
    /// Open the local master passphrase setup dialog after fresh unlock/verification (R4).
    SetupLocalMaster,
    /// Start the backup export whose vault checkbox is on, after its fresh
    /// verification (the whole vault would otherwise leave the machine).
    BackupVaultExport,
    /// Start the backup export that seals host passwords from the vault,
    /// once the vault's records can be read (R4).
    BackupSecretsExport,
    /// Turn the biometric switch on, after one fresh verification.
    EnableBiometric,
    /// Turn the biometric switch off, after one fresh verification.
    DisableBiometric,
    /// Open a security action dialog once the vault unlocks.
    OpenAction(SecurityAction),
    /// Write the remembered host passwords waiting for the vault, the form
    /// save among them (R1).
    HostSecrets,
    /// Write pending AI provider API key changes once the vault unlocks (R5).
    AiSecrets,
    /// Write or read external MCP client env/header secrets once the vault unlocks (R7).
    McpClientSecrets,
    /// Start the confirmed batch run whose hosts remember their passwords (R2).
    Batch,
    BatchQuick(Box<shellune_core::BatchTask>),
    /// Remove one or more trusted server identities after verification (R3).
    DeleteTrustEntries(trust::Review),
    /// The SSH failure card has confirmed removal of this one known identity.
    ReviewIdentity(Box<super::connection::IdentityReview>),
}

impl PartialEq for SecurityPending {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Unlock, Self::Unlock)
            | (Self::SetupLocalMaster, Self::SetupLocalMaster)
            | (Self::BackupVaultExport, Self::BackupVaultExport)
            | (Self::BackupSecretsExport, Self::BackupSecretsExport)
            | (Self::EnableBiometric, Self::EnableBiometric)
            | (Self::DisableBiometric, Self::DisableBiometric)
            | (Self::HostSecrets, Self::HostSecrets)
            | (Self::AiSecrets, Self::AiSecrets)
            | (Self::McpClientSecrets, Self::McpClientSecrets)
            | (Self::Batch, Self::Batch) => true,
            (Self::BatchQuick(a), Self::BatchQuick(b)) => a == b,
            (Self::Reveal(a), Self::Reveal(b)) | (Self::Copy(a), Self::Copy(b)) => a == b,
            (
                Self::ResumeChain {
                    session: sa,
                    host: ha,
                    take_panel: ta,
                },
                Self::ResumeChain {
                    session: sb,
                    host: hb,
                    take_panel: tb,
                },
            ) => sa == sb && ha == hb && ta == tb,
            (Self::Desktop(a), Self::Desktop(b))
            | (Self::Telnet(a), Self::Telnet(b))
            | (Self::LoginScript(a), Self::LoginScript(b)) => a == b,
            (
                Self::LoginSecret {
                    session: sa,
                    step: ta,
                    ..
                },
                Self::LoginSecret {
                    session: sb,
                    step: tb,
                    ..
                },
            ) => sa == sb && ta == tb,
            (
                Self::ExportKey {
                    key: ka,
                    passphrase: pa,
                    options: oa,
                },
                Self::ExportKey {
                    key: kb,
                    passphrase: pb,
                    options: ob,
                },
            ) => ka == kb && pa.is_some() == pb.is_some() && oa == ob,
            (Self::OpenAction(a), Self::OpenAction(b)) => a == b,
            (Self::DeleteTrustEntries(a), Self::DeleteTrustEntries(b)) => a == b,
            (Self::ReviewIdentity(a), Self::ReviewIdentity(b)) => a == b,
            _ => false,
        }
    }
}

impl VaultLock {
    /// The lock as a fresh window holds it: the saved choices read from disk
    /// (the defaults when there are none), the platform's verifier, and a
    /// vault still to be opened.
    fn new(root: &std::path::Path) -> Self {
        SystemAuthenticator::warm_capability();
        let store = SecurityStore::at(root);
        let (settings, problem) = store.load_reported();
        let local_master_configured = LocalMasterStore::at(root).is_configured();
        Self {
            settings,
            problem,
            authenticator: Arc::new(SystemAuthenticator),
            local_master_configured,
            locked: false,
            verifying: false,
            pending: Vec::new(),
            idle_deadline: None,
            idle_generation: 0,
        }
    }

    /// Whether the user turned biometric unlocking on for this machine,
    /// chose a policy that re-locks, and the system still offers a
    /// verification to ask for. Everything the lock does - the start-up lock,
    /// the idle timer, the per-operation gate - hangs off this one answer.
    ///
    /// The capability is part of it on purpose (P1-2): a machine whose system
    /// has nothing this app can call - the sensor vanished, the service is
    /// gone - must never start locked behind a prompt that cannot be raised;
    /// the unlocked session is the whole protection it has (R3, R4, and
    /// `LocalOnlyFallback` in the storage layer). The query is silent, so
    /// asking it here never surprises anyone.
    fn engaged(&self) -> bool {
        self.engaged_with(self.authenticator.capability())
    }

    /// Same check as [`Self::engaged`] using a capability already queried in this frame.
    fn engaged_with(&self, capability: BiometricCapability) -> bool {
        if self.settings.policy.is_disabled() {
            return false;
        }
        self.local_master_configured
            || (self.settings.biometric_unlock == Some(true) && capability.can_verify_user())
    }

    /// Whether the biometric switch is on in the shape that has no system
    /// verification behind it: enabled on the unlocked session after an
    /// explicit risk confirmation, and never auto-locked by start-up or idle
    /// (`LocalOnlyFallback::UnlockedSessionWithConfirmation`, R4).
    fn session_only(&self) -> bool {
        !self.local_master_configured
            && self.settings.biometric_unlock == Some(true)
            && !self.authenticator.capability().can_verify_user()
    }

    /// Whether every sensitive operation verifies afresh, however long the
    /// vault has been unlocked. One success is never the next operation's
    /// pass, so the gate asks the system again each time (R3).
    fn verifies_every_operation(&self) -> bool {
        (self.local_master_configured || self.settings.biometric_unlock == Some(true))
            && self.settings.policy == LockPolicy::EverySensitiveOperation
    }

    /// Whether either biometric unlock or a local master passphrase is enabled on this device.
    fn has_protection(&self) -> bool {
        self.local_master_configured || self.settings.biometric_unlock == Some(true)
    }

    /// The wall-clock idle time the settings ask for.
    fn idle_lock(&self) -> Duration {
        self.settings.idle_lock()
    }
}

/// Which record of the vault the detail card is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SecurityRecord {
    /// A managed key.
    Key(KeyId),
    /// A shared password.
    Credential(CredentialId),
}

/// The page's one dialog at a time. The fields are created when the dialog
/// opens, so a keystroke redraws the frame without losing the caret.
pub(crate) enum SecurityDialog {
    /// Paste an OpenSSH private key and give it a name.
    ImportKey {
        /// The pasted key text (multi-line PEM editor).
        pem: Entity<TextArea>,
        loading: bool,
        /// The key's own passphrase, when the file was encrypted.
        passphrase: Entity<TextField>,
        /// The name the record goes by.
        name: Entity<TextField>,
        /// The last refusal, drawn above the actions.
        refusal: Option<String>,
    },
    /// Generate a key of a chosen kind.
    GenerateKey {
        /// The kind to generate.
        kind: keys_api::ManagedKeyKind,
        /// The name the record goes by.
        name: Entity<TextField>,
        /// The comment of the `authorized_keys` line, optional.
        comment: Entity<TextField>,
        /// The last refusal.
        refusal: Option<String>,
    },
    /// Edit the name and the comment of a key; neither touches the material.
    EditKey {
        /// The exact key revision shown in the form.
        key: Arc<ManagedKeyMeta>,
        /// The name field.
        name: Entity<TextField>,
        /// The comment field.
        comment: Entity<TextField>,
        /// The last refusal.
        refusal: Option<String>,
    },
    /// Export one private key, encrypted with a one-time passphrase by default.
    ExportKey {
        /// The exact key revision approved for export.
        key: Arc<ManagedKeyMeta>,
        /// The export passphrase, used for this export only.
        passphrase: Entity<TextField>,
        /// Its confirmation.
        confirm: Entity<TextField>,
        /// bcrypt-pbkdf rounds preset (default 100, R1).
        bcrypt_rounds: u32,
        /// Whether to also write a companion `.pub` file (default true, R1).
        include_public_key: bool,
        /// Whether a plain, unencrypted export was chosen.
        plain: bool,
        /// The second, explicit acceptance of a plain export's risk.
        plain_confirmed: bool,
        /// Whether the system's save dialog is open.
        choosing: bool,
        /// The last refusal.
        refusal: Option<String>,
    },
    /// Move chosen connections onto a newly generated key.
    RotateKey {
        /// The key those connections use today.
        previous: KeyId,
        /// The kind of the new key.
        kind: keys_api::ManagedKeyKind,
        /// The new key's name.
        name: Entity<TextField>,
        /// The connections that can move, and which of them are chosen.
        hosts: rotation::Selection,
        /// Whether the previous key is deleted once nothing uses it.
        retire: bool,
        /// The last refusal.
        refusal: Option<String>,
    },
    /// The exact revision and bindings displayed when deletion was requested.
    DeleteRecord {
        impact: deletion::DeleteImpact,
        scroll: gpui::UniformListScrollHandle,
        refusal: Option<String>,
    },
    /// A new or existing shared password.
    Credential(credentials::Form),
    /// The exact identities and sources the user is reviewing.
    DeleteTrust {
        review: trust::Review,
        scroll: gpui::UniformListScrollHandle,
        refusal: Option<String>,
    },
    TrustDetails {
        row: Arc<trust::Row>,
    },
    KnownHosts(trust::Import),
    /// Set up a device-local Argon2id master passphrase (R4).
    SetupLocalMaster {
        passphrase: Entity<TextField>,
        confirm: Entity<TextField>,
        refusal: Option<String>,
    },
    /// Unlock the vault (or verify a sensitive operation) with the local master passphrase (R4).
    UnlockLocalMaster {
        passphrase: Entity<TextField>,
        refusal: Option<String>,
    },
    /// Change the device-local master passphrase (R4).
    ChangeLocalMaster {
        current: Entity<TextField>,
        next: Entity<TextField>,
        confirm: Entity<TextField>,
        refusal: Option<String>,
    },
    /// Disable the device-local master passphrase after verifying the current one (R4).
    DisableLocalMaster {
        current: Entity<TextField>,
        refusal: Option<String>,
    },
    /// Explicit two-step reset when the local master passphrase was forgotten (R4).
    ResetLocalMaster {
        confirmed: bool,
        refusal: Option<String>,
    },
    /// The explicit risk confirmation behind enabling the biometric switch on
    /// a machine whose system offers no verification this app can call: the
    /// unlocked session is then the whole protection, and the page says so in
    /// exactly those words (R4, `LocalOnlyFallback`).
    BiometricRisk,
}

impl SecurityDialog {
    /// Whether `handle` belongs to one of the text inputs owned by this open dialog.
    pub(crate) fn owns_focus(&self, handle: &gpui::FocusHandle, cx: &App) -> bool {
        match self {
            Self::ImportKey {
                pem,
                passphrase,
                name,
                ..
            } => {
                pem.read(cx).focus_handle() == handle
                    || [passphrase, name]
                        .into_iter()
                        .any(|field| field.read(cx).focus_handle() == handle)
            }
            Self::GenerateKey { name, comment, .. } | Self::EditKey { name, comment, .. } => {
                [name, comment]
                    .into_iter()
                    .any(|field| field.read(cx).focus_handle() == handle)
            }
            Self::ExportKey {
                passphrase,
                confirm,
                ..
            }
            | Self::SetupLocalMaster {
                passphrase,
                confirm,
                ..
            } => [passphrase, confirm]
                .into_iter()
                .any(|field| field.read(cx).focus_handle() == handle),
            Self::UnlockLocalMaster { passphrase, .. } => {
                passphrase.read(cx).focus_handle() == handle
            }
            Self::ChangeLocalMaster {
                current,
                next,
                confirm,
                ..
            } => [current, next, confirm]
                .into_iter()
                .any(|field| field.read(cx).focus_handle() == handle),
            Self::DisableLocalMaster { current, .. } => current.read(cx).focus_handle() == handle,
            Self::RotateKey { name, .. } => name.read(cx).focus_handle() == handle,
            Self::Credential(form) => [&form.name, &form.user, &form.secret, &form.length]
                .into_iter()
                .any(|field| field.read(cx).focus_handle() == handle),
            Self::DeleteRecord { .. }
            | Self::DeleteTrust { .. }
            | Self::TrustDetails { .. }
            | Self::KnownHosts(_)
            | Self::ResetLocalMaster { .. }
            | Self::BiometricRisk => false,
        }
    }

    /// Clears and zeroizes all sensitive inputs owned by this dialog before closing (R4).
    pub(crate) fn zeroize_sensitive_inputs(&self, cx: &mut App) {
        match self {
            Self::ImportKey {
                pem, passphrase, ..
            } => {
                pem.update(cx, |area, cx| area.zeroize_and_clear(cx));
                passphrase.update(cx, |field, cx| field.zeroize_and_clear(cx));
            }
            Self::ExportKey {
                passphrase,
                confirm,
                ..
            }
            | Self::SetupLocalMaster {
                passphrase,
                confirm,
                ..
            } => {
                passphrase.update(cx, |field, cx| field.zeroize_and_clear(cx));
                confirm.update(cx, |field, cx| field.zeroize_and_clear(cx));
            }
            Self::UnlockLocalMaster { passphrase, .. } => {
                passphrase.update(cx, |field, cx| field.zeroize_and_clear(cx));
            }
            Self::ChangeLocalMaster {
                current,
                next,
                confirm,
                ..
            } => {
                current.update(cx, |field, cx| field.zeroize_and_clear(cx));
                next.update(cx, |field, cx| field.zeroize_and_clear(cx));
                confirm.update(cx, |field, cx| field.zeroize_and_clear(cx));
            }
            Self::DisableLocalMaster { current, .. } => {
                current.update(cx, |field, cx| field.zeroize_and_clear(cx));
            }
            Self::Credential(form) => {
                form.secret
                    .update(cx, |field, cx| field.zeroize_and_clear(cx));
            }
            Self::GenerateKey { .. }
            | Self::EditKey { .. }
            | Self::RotateKey { .. }
            | Self::DeleteRecord { .. }
            | Self::DeleteTrust { .. }
            | Self::TrustDetails { .. }
            | Self::KnownHosts(_)
            | Self::ResetLocalMaster { .. }
            | Self::BiometricRisk => {}
        }
    }
}

impl SecurityPage {
    /// Whether any inline security settings text field currently owns keyboard focus.
    pub(super) fn any_field_focused(&self, window: &Window, cx: &App) -> bool {
        [&self.search, &self.trust_search, &self.idle_field]
            .iter()
            .any(|field| field.read(cx).focus_handle().is_focused(window))
    }
    /// The page's fields, with its searches created and nothing read yet.
    ///
    /// The lock choices come from `security.json` beside the data, and the
    /// device name is the one the sync state keeps: the two are created once
    /// here so the whole run answers with one identity (ADR-5).
    pub(crate) fn new(root: &std::path::Path, cx: &mut Context<ShelluneView>) -> Self {
        let strings = copy::security_for(Locale::current());
        let placeholder = strings.search_placeholder;
        let search = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_clearable(true, cx);
            field
        });
        let list_focus = cx.focus_handle().tab_stop(true);
        let search_tab_view = cx.entity().downgrade();
        search.update(cx, |field, _cx| {
            field.on_tab(move |shift, window, app| {
                if shift {
                    return false;
                }
                let can_focus = search_tab_view
                    .read_with(app, |view, _app| {
                        !view.vault_locked() && view.security_record_count() > 0
                    })
                    .unwrap_or(false);
                if !can_focus {
                    return false;
                }
                let target_view = search_tab_view.clone();
                window.defer(app, move |window, app| {
                    let _ = target_view.update(app, |view, cx| {
                        // A search or a filter that keeps nothing leaves the filter
                        // itself as the next stop.
                        if !view.security_focus_list(window, cx) {
                            view.focus_vault_stops(window, cx);
                        }
                    });
                });
                true
            });
        });
        cx.observe(&search, |this, field, cx| {
            let input = field.read(cx);
            if input.is_composing() {
                return;
            }
            let query = input.text().trim().to_lowercase();
            if this.security.query != query {
                this.security.query = query;
                this.security_reset_reveal();
                this.security.cursor = None;
                this.security
                    .list_scroll
                    .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
                if let Some(detail) = this.security.detail
                    && !this.security_visible_records(cx).contains(&detail)
                {
                    this.security.detail = None;
                }
                cx.notify();
            }
        })
        .detach();
        let trust_search = cx.new(|cx| {
            let mut field = TextField::new(strings.trust_search_placeholder, cx);
            field.set_clear_on_escape(true, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_clearable(true, cx);
            field
        });
        trust::observe_search(&trust_search, cx);
        let lock = VaultLock::new(root);
        let idle = lock
            .settings
            .idle_lock_minutes
            .unwrap_or(shellune_storage::DEFAULT_IDLE_LOCK_MINUTES)
            .to_string();
        let idle_field = cx.new(|cx| TextField::with_text("", idle, cx));
        // The idle minutes save on submit; a keystroke alone changes nothing,
        // the way the sync form works.
        let view = cx.entity().downgrade();
        idle_field.update(cx, |field, _cx| {
            field.on_submit(move |text, _window, app| {
                view.update(app, |view, cx| view.security_set_idle_minutes(&text, cx))
                    .unwrap_or(false)
            });
        });
        Self {
            search,
            trust_search,
            idle_field,
            content: None,
            lock,
            operation_granted: false,
            busy: false,
            warming: false,
            open_problem: None,
            notice: None,
            filter: SecurityFilter::All,
            cursor: None,
            list_focus,
            row_focus: std::array::from_fn(|_| cx.focus_handle()),
            tool_focus: std::array::from_fn(|_| cx.focus_handle()),
            unlock_focus: cx.focus_handle(),
            held_stop: None,
            held_covered: false,
            row_menu: None,
            list_scroll: gpui::UniformListScrollHandle::default(),
            catalog: std::cell::OnceCell::new(),
            query: String::new(),
            detail_scroll: ScrollHandle::new(),
            public_expanded: false,
            pending_unbind: None,
            pending_bind: None,
            detail: None,
            revealed: false,
            reveal_generation: 0,
            clipboard_generation: 0,
            dialog: None,
            rotation_public_key: None,
            pending_rotation: None,
            local_unseal_secret: None,
            trust: trust::State::new(cx),
            trust_sync_dirty: false,
            job_book: None,
            dialog_scroll: ScrollHandle::new(),
            device: device_name(root),
            vault_epoch: 0,
            verify_epoch: 0,
            session_verify_failures: std::collections::HashMap::new(),
            #[cfg(test)]
            hold_finish: false,
            #[cfg(test)]
            held: None,
            #[cfg(test)]
            hold_verify: false,
            #[cfg(test)]
            held_verify: None,
            #[cfg(test)]
            hold_open: false,
            #[cfg(test)]
            held_open: None,
            #[cfg(test)]
            export_prompt_path: None,
            pending_host_secrets: BTreeMap::new(),
            pending_ai_secrets: BTreeMap::new(),
            ai_form_save: None,
            ai_job: None,
            pending_mcp_client_secrets: BTreeMap::new(),
            mcp_client_form_save: None,
            mcp_client_job: None,
            host_form_save: None,
            host_job: None,
            legacy_forget: BTreeSet::new(),
            batch_migrations: None,
            import_writing: false,
            import_waiting: None,
            sync_writing: false,
        }
    }

    /// The vault as this window last read or wrote it, when it is unlocked.
    pub(crate) fn content(&self) -> Option<&VaultContent> {
        self.content.as_ref()
    }

    /// The name this window writes vault records under.
    pub(crate) fn device(&self) -> &str {
        &self.device
    }

    /// In-memory local unseal secret unlocked via local master passphrase or macOS biometry (R4).
    pub(crate) fn local_unseal_secret(&self) -> Option<&SecretString> {
        self.local_unseal_secret.as_ref()
    }

    /// Whether a vault job, the start-up open, or a backup import or a sync
    /// writing the vault is in flight.
    pub(crate) fn busy(&self) -> bool {
        self.busy || self.warming || self.import_writing || self.sync_writing
    }

    /// The remembered password of a host as the window sees it: a change not
    /// written yet, else the vault's record.
    #[cfg(test)]
    pub(crate) fn host_secret_for_test(&self, id: HostId) -> Option<SecretString> {
        let waiting = self
            .pending_host_secrets
            .get(&id)
            .or_else(|| self.host_job.as_ref().and_then(|job| job.changes.get(&id)));
        match waiting {
            Some(PendingHostSecret::Set(secret) | PendingHostSecret::Migrate(secret)) => {
                Some(secret.clone())
            }
            Some(PendingHostSecret::Remove) => None,
            None => self
                .content
                .as_ref()
                .and_then(|content| content.host_secret(id))
                .cloned(),
        }
    }
}

/// The device name this window writes vault records under: the one
/// `sync-state.json` keeps, created and persisted on the first run that finds
/// none, so the window and the sync engine name one writer (ADR-5).
fn device_name(root: &std::path::Path) -> String {
    let store = shellune_sync::SyncStateStore::at(root);
    let mut state = store.load();
    if let Some(device) = state.device_id {
        return device;
    }
    // The same shape the sync engine gives its own fresh identities, drawn
    // from the same random identifier source the core types use, so the two
    // spellings of one device cannot be told apart.
    let device = shellune_core::TransferId::new()
        .as_uuid()
        .simple()
        .to_string();
    state.device_id = Some(device.clone());
    // A state file that cannot be written still leaves this run one identity;
    // the next run makes its own, and the versions only ever needed to tell
    // writers apart.
    let _ = store.save(&state);
    device
}

// ---------------------------------------------------------------------------
// What one background job did
// ---------------------------------------------------------------------------

/// What one vault job changed, in words the page can show without a secret.
pub(crate) enum SecurityReport {
    /// A key record was created (import or generation) or its metadata edited.
    KeySaved(KeyId),
    /// A shared password record was created.
    CredentialSaved(CredentialId),
    /// A shared password was edited; every reference now uses the new value.
    CredentialEdited,
    /// An independent copy of a shared password was created.
    CredentialDuplicated,
    /// A key record was deleted.
    KeyDeleted,
    /// A password record was deleted.
    CredentialDeleted,
    /// One host stopped referencing a record.
    Unbound {
        /// The host that was unbound, by name.
        host: String,
    },
    /// Connections moved onto a newly generated key.
    Rotated {
        /// Previous key kept until Stage 2 retirement (when `!retired`).
        previous_key: KeyId,
        /// Previous key display name.
        previous_name: String,
        /// Newly generated key id.
        new_key: KeyId,
        /// How many connections moved.
        count: usize,
        /// The new public key, for the user to deploy.
        public_key: String,
        /// Whether the previous key was already retired.
        retired: bool,
    },
    /// Old key retired in Stage 2 of rotation (R1).
    RotationRetired,
    /// A private key was exported to a file.
    Exported {
        /// Where the export went.
        path: PathBuf,
    },
    /// Key files of this device were moved into the vault and their
    /// connections now sign in with the vault's keys.
    KeyFilesAdopted {
        /// How many distinct keys the moved connections now use.
        keys: u32,
        /// How many connections moved.
        hosts: u32,
        /// The files that could not be moved, each with why, as the page says it.
        skipped: Vec<String>,
    },
    /// An import was accepted with a warning worth reading.
    ImportedWithWarning {
        /// The imported key's identity.
        id: KeyId,
        /// The warning shown after import.
        warning: String,
    },
    /// An accepted server identity was removed (R7).
    TrustForgotten {
        /// The server it was for, as the page names it.
        server: String,
    },
    /// The vault job checked the selection against the reopened vault.
    TrustRemoved(trust::Review),
    /// The reviewed key changed before the job reopened the vault.
    TrustChanged,
    /// An identity accepted at a connection prompt was mirrored into the
    /// vault, so it travels with it (ADR-6). Quiet by design: the connection
    /// already said what it did.
    TrustMirrored,
    /// Remembered host passwords were written (ADR-4). Quiet: the form or
    /// the connection that asked says what happened.
    HostSecretsSaved,
    /// AI provider API key changes were sealed into the vault (R5).
    AiSecretsSaved,
    /// External MCP client env/header secrets were sealed into the vault (R7, v5).
    McpClientSecretsSaved,
}

/// How one edit wants the vault written.
enum SecurityChange {
    /// Save the vault. `records` holds only the records the edit itself
    /// changed, in their after state - an SSH host wrapped as its connection
    /// record, a desktop record as itself: they are merged onto the connection
    /// book the job saw for the save, and replayed onto the book as it stands
    /// when the job ends, so an edit made meanwhile is kept rather than
    /// quietly reverted.
    Save {
        /// What the job did.
        report: SecurityReport,
        /// The changed records, after the edit.
        records: Vec<ConnectionRecord>,
    },
    /// Nothing is written; the report is all the page needs.
    ReadOnly(SecurityReport),
}

/// One edit to apply to the opened vault, run off the UI thread.
///
/// The host book and the connections of the other protocols arrive as the two
/// lists the book keeps them in: an edit that unbinds or deletes has to see
/// every record that can name a vault record, whatever its protocol.
type SecurityEdit = Box<
    dyn FnOnce(
            &mut VaultContent,
            &[HostConfig],
            &[ConnectionRecord],
        ) -> Result<SecurityChange, String>
        + Send,
>;

/// The whole outcome of one background vault job.
#[allow(clippy::large_enum_variant)]
enum SecurityResult {
    /// The vault was saved; the records are the book the job saved against.
    Applied {
        /// The content that was saved, as the new in-memory mirror.
        content: VaultContent,
        /// The content as it was before, for the rollback when the host file
        /// cannot be written.
        previous: Box<VaultContent>,
        /// The whole connection book as the job saved it against.
        records: Vec<ConnectionRecord>,
        /// Which records the edit changed, by identity.
        changed: Vec<HostId>,
        /// What the job did.
        report: SecurityReport,
    },
    /// The vault refused the change; nothing was written.
    Refused(String),
    /// The vault could not be opened or saved; nothing was written.
    Failed(String),
}

/// The immediate actions of the page and its detail cards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SecurityAction {
    /// Open the import dialog.
    Import,
    /// Open the generate dialog.
    Generate,
    /// Open the new-password dialog.
    NewCredential,
    /// Open the edit dialog of one key.
    EditKey(KeyId),
    /// Open the export dialog of one key.
    ExportKey(KeyId),
    /// Open the rotate dialog of one key.
    RotateKey(KeyId),
    /// Open the delete question of one key.
    DeleteKey(KeyId),
    /// Open the edit dialog of one credential.
    EditCredential(CredentialId),
    /// Copy one credential into an independent record at once.
    DuplicateCredential(CredentialId),
    /// Open the delete question of one credential.
    DeleteCredential(CredentialId),
}

// ---------------------------------------------------------------------------
// The page
// ---------------------------------------------------------------------------

impl ShelluneView {
    pub(super) fn security_strings(&self) -> &'static SecurityStrings {
        copy::security_for(self.workspace.locale())
    }

    pub(super) fn relabel_security_fields(&self, cx: &mut Context<Self>) {
        let strings = self.security_strings();
        self.security.search.update(cx, |field, cx| {
            field.set_placeholder(strings.search_placeholder, cx)
        });
        self.security.trust_search.update(cx, |field, cx| {
            field.set_placeholder(strings.trust_search_placeholder, cx)
        });
        match &self.security.dialog {
            Some(SecurityDialog::ImportKey {
                pem, passphrase, ..
            }) => {
                pem.update(cx, |input, cx| {
                    input.set_placeholder(strings.import_paste, cx)
                });
                passphrase.update(cx, |input, cx| {
                    input.set_placeholder(strings.import_optional, cx)
                });
            }
            Some(SecurityDialog::Credential(form)) => form.secret.update(cx, |input, cx| {
                input.set_placeholder(
                    if form.existing.is_some() {
                        strings.password_keep
                    } else {
                        strings.password_enter
                    },
                    cx,
                )
            }),
            _ => {}
        }
    }

    /// The vault workbench in Settings uses the same list and detail pane as Home.
    pub(super) fn security_page(&self, cx: &mut Context<Self>) -> Div {
        self.security_workbench(false, cx)
    }

    /// The first-class vault workbench mounted inside the home page's main card.
    pub(super) fn home_vault_main(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.security_strings();

        let count_or_state = if self.security.lock.locked {
            components::chip(strings.vault_locked_badge, Tone::Warning, metrics)
                .debug_selector(|| "header.count".to_owned())
                .into_any_element()
        } else {
            let total = self.security_record_count();
            div()
                .flex_none()
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HALF))
                .rounded_full()
                .bg(theme::swatch(palette::SURFACE_SELECTED))
                .text_size(metrics.caption_size())
                .font_weight(metrics.medium_weight())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .debug_selector(|| "header.count".to_owned())
                .child(components::line_text(total.to_string()))
                .into_any_element()
        };

        let mut toolbar_right = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF));
        if self.security_topbar_lock_shown() {
            let locked = self.security.lock.locked;
            let verifying = self.security.lock.verifying;
            let label = if verifying {
                strings.lock_state_verifying
            } else if locked {
                strings.lock_unlock
            } else {
                strings.lock_now
            };
            toolbar_right = toolbar_right.child(
                components::icon_label_button(
                    if locked { Icon::Lock } else { Icon::Unlock },
                    label,
                    // The page's own answer to a locked vault is the solid button.
                    Variant::Ghost,
                    metrics,
                )
                .h(metrics.compact_control_height())
                .id("security.toolbar.lock")
                .debug_selector(|| "security.toolbar.lock".to_owned())
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if locked {
                        this.security_begin(Vec::new(), cx);
                    } else {
                        this.security_lock_now(cx);
                    }
                })),
            );
        }

        if !self.security.lock.locked {
            toolbar_right = toolbar_right.child(self.vault_actions(cx));
        }
        let toolbar = components::toolbar_row(metrics)
            .debug_selector(|| "security.toolbar".to_owned())
            .flex_wrap()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap(metrics.scale(spacing::SNUG))
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.heading_size())
                            .font_weight(metrics.title_weight())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .debug_selector(|| "header.title".to_owned())
                            .child(components::line_text(strings.vault_nav_title)),
                    )
                    .child(count_or_state),
            )
            .child(toolbar_right);

        let independent_split = self.home_vault_independent_split();

        div()
            .id("home.vault")
            .debug_selector(|| "home.vault".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .border_b_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .child(toolbar),
            )
            .child(
                div()
                    .id("home.vault.scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .when(independent_split, |col| col.overflow_hidden())
                    .when(!independent_split, |col| {
                        col.overflow_y_scroll().overflow_x_hidden()
                    })
                    .px(metrics.scale(spacing::WIDE))
                    .py(metrics.scale(spacing::BASE))
                    .child(self.security_workbench(true, cx)),
            )
    }

    /// Whether the Home vault area is wide enough for the two-column master-detail split.
    fn home_vault_wide_split(&self) -> bool {
        let metrics = self.metrics();
        let sidebar_room = if self.home_sidebar_folded() {
            super::home::SIDEBAR_FOLDED_WIDTH
        } else {
            super::home::SIDEBAR_WIDTH
        };
        (self.viewport_width - metrics.scale(sidebar_room + spacing::TIGHT))
            >= metrics.scale(VAULT_SPLIT_MIN_WIDTH)
    }

    /// Whether the Home vault area should lock outer vertical scrolling so the left list
    /// and right detail pane scroll independently within the viewport.
    fn home_vault_independent_split(&self) -> bool {
        !self.security.lock.locked
            && self.viewport_height >= self.metrics().scale(super::home::SHORT_HEIGHT)
            && self.home_vault_wide_split()
    }

    /// Shared vault workbench body mounted in both Home (`in_home == true`) and Settings.
    fn security_workbench(&self, in_home: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let independent_split = in_home && self.home_vault_independent_split();
        let mut page = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .flex_1()
            .min_h_0()
            .when(independent_split, |el| el.overflow_hidden())
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "security.page".to_owned())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.security_workbench_capture_key(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if event.keystroke.key == "escape"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && this.security_close_detail(cx)
                {
                    cx.stop_propagation();
                }
            }));

        if let Some(reason) = &self.security.open_problem {
            page = page.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "security.open.problem".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(format!(
                        "{}: {reason}",
                        strings.vault_failed
                    ))),
            );
        }
        if let Some((tone, text)) = &self.security.notice {
            page = page.child(
                components::banner(*tone, metrics)
                    .debug_selector(|| "security.notice".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(text.clone())),
            );
        }
        if self.security.busy() {
            page = page.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "security.busy".to_owned())
                    .child(strings.busy),
            );
        }
        if self.security.lock.locked {
            // A locked vault shows only banners and the unlock card — never active
            // creation controls or misleading "no keys / no passwords" empty lists (R2).
            let locked = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(|| "security.locked".to_owned())
                .child(
                    div()
                        .text_size(metrics.body_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(strings.lock_state_locked),
                )
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .whitespace_normal()
                        .child(strings.lock_blocked),
                )
                .child(
                    div().flex().pt(metrics.scale(spacing::HAIRLINE)).child(
                        components::compact_button(
                            if self.security.lock.verifying {
                                strings.lock_state_verifying
                            } else {
                                strings.lock_unlock
                            },
                            Variant::Primary,
                            metrics,
                        )
                        .id("security.locked.unlock")
                        .when_some(self.vault_unlock_focus(), |button, focus| {
                            button.track_focus(&focus).focus(super::files_focus_ring)
                        })
                        .debug_selector(|| "security.locked.unlock".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.security_begin(Vec::new(), cx);
                            },
                        )),
                    ),
                );
            return page.child(locked);
        }
        if let Some(public_key) = &self.security.rotation_public_key {
            page = page.child(self.security_rotation_result(public_key, cx));
        }
        // Connections that sign in with a file only this device has do not
        // work anywhere else: the vault is where a key travels (R1).
        let key_files = self.security_key_file_count();
        if key_files > 0 {
            let busy = self.security.busy() || self.security.dialog.is_some();
            page = page.child(
                components::banner(Tone::Info, metrics)
                    .debug_selector(|| "security.key-files".to_owned())
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w(metrics.scale(spacing::SPACIOUS * 6.0))
                            .whitespace_normal()
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(copy::fill(
                                strings.key_files_banner,
                                &[("count", &key_files.to_string())],
                            ))),
                    )
                    .child(
                        components::compact_button(
                            strings.key_files_move,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("security.key-files.move")
                        .debug_selector(|| "security.key-files.move".to_owned())
                        .when(!busy, |button| {
                            button.on_click(cx.listener(|this, _event, _window, cx| {
                                this.security_adopt_key_files_now(cx);
                            }))
                        }),
                    ),
            );
        }

        self.vault_library(page, in_home, cx)
    }

    /// The security category's lock page: the state of this device's vault
    /// lock, the biometric switch, the two protection modes and the idle lock
    /// (R3, R4, ADR-4). Everything it shows is a choice about this machine.
    pub(super) fn biometrics_page(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let lock = &self.security.lock;
        let biometric = lock.settings.biometric_unlock == Some(true);
        let (status, status_tone) = if lock.verifying {
            (strings.lock_state_verifying, Tone::Info)
        } else if lock.locked {
            (strings.lock_state_locked, Tone::Warning)
        } else {
            (strings.lock_state_open, Tone::Positive)
        };
        // Query capability once per frame instead of twice (once inside `engaged()`
        // and once for the subtitle line below).
        let capability = self.security.lock.authenticator.capability();
        // "Lock now" is only offered where something can unlock it again: a
        // machine whose system has no verification to ask would turn the
        // button into a one-way door (R4, P1-2).
        let action = if lock.locked && !lock.verifying {
            Some((
                "security.lock.unlock",
                strings.lock_unlock,
                Variant::Primary,
            ))
        } else if lock.verifying || !lock.engaged_with(capability) {
            None
        } else {
            Some(("security.lock.now", strings.lock_now, Variant::Secondary))
        };
        let status_control = div()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "security.lock.status".to_owned())
            .child(components::status_dot(status_tone, metrics))
            .when_some(action, |row, (selector, label, variant)| {
                row.child(
                    div()
                        .debug_selector(move || format!("{selector}.row"))
                        .child(
                            components::compact_button(label, variant, metrics)
                                .id(SharedString::from(selector))
                                .debug_selector(move || selector.to_owned())
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    if this.security.lock.locked {
                                        this.security_begin(Vec::new(), cx);
                                    } else {
                                        this.security_lock_now(cx);
                                    }
                                })),
                        ),
                )
            });
        let status_row = self.settings_row("lock-status", status, "", status_control);
        let capability_line = match capability {
            BiometricCapability::Biometrics => strings.lock_capability_biometrics,
            BiometricCapability::SystemUserVerification => strings.lock_capability_system,
            BiometricCapability::Unavailable => strings.lock_capability_none,
        };
        let switch = |view: &Self,
                      id: &'static str,
                      on: bool,
                      cx: &mut Context<Self>,
                      pick: fn(&mut Self, bool, &mut Context<Self>)| {
            view.switch_control(id, on, cx, pick)
        };
        let master_configured = lock.local_master_configured;
        let master_busy = self.security.busy() || self.security.dialog.is_some();
        let master_controls = if master_configured {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    components::compact_button(
                        strings.master_change_action,
                        Variant::Secondary,
                        metrics,
                    )
                    .id("security.master.change")
                    .debug_selector(|| "security.master.change".to_owned())
                    .when(!master_busy, |btn| {
                        btn.on_click(cx.listener(|this, _event, _window, cx| {
                            this.security_open_change_local_master(cx);
                        }))
                    }),
                )
                .child(
                    components::compact_button(
                        strings.master_disable_action,
                        Variant::Secondary,
                        metrics,
                    )
                    .id("security.master.disable")
                    .debug_selector(|| "security.master.disable".to_owned())
                    .when(!master_busy, |btn| {
                        btn.on_click(cx.listener(|this, _event, _window, cx| {
                            this.security_open_disable_local_master(cx);
                        }))
                    }),
                )
                .child(
                    components::compact_button(
                        strings.master_reset_action,
                        Variant::Danger,
                        metrics,
                    )
                    .id("security.master.reset")
                    .debug_selector(|| "security.master.reset".to_owned())
                    .when(!master_busy, |btn| {
                        btn.on_click(cx.listener(|this, _event, _window, cx| {
                            this.security_open_reset_local_master(cx);
                        }))
                    }),
                )
        } else {
            div().flex().items_center().child(
                components::compact_button(strings.master_setup_action, Variant::Primary, metrics)
                    .id("security.master.setup")
                    .debug_selector(|| "security.master.setup".to_owned())
                    .when(!master_busy, |btn| {
                        btn.on_click(cx.listener(|this, _event, _window, cx| {
                            this.security_open_setup_local_master(cx);
                        }))
                    }),
            )
        };
        let mut rows = vec![
            status_row,
            self.settings_row(
                "lock-master",
                strings.master_title,
                if master_configured {
                    strings.master_status_active
                } else {
                    strings.master_hint
                },
                master_controls,
            ),
            self.settings_row(
                "lock-biometric",
                strings.lock_biometric,
                capability_line,
                switch(
                    self,
                    "security.lock.biometric",
                    biometric,
                    cx,
                    Self::security_toggle_biometric,
                ),
            ),
        ];
        if lock.has_protection() {
            let every = lock.settings.policy == LockPolicy::EverySensitiveOperation;
            rows.push(self.settings_row(
                "lock-policy",
                strings.lock_policy_label,
                if every {
                    strings.lock_policy_every_hint
                } else {
                    strings.lock_policy_unlock_hint
                },
                self.segments(
                    "security.lock.policy",
                    vec![
                        (strings.lock_policy_unlock.to_owned(), !every),
                        (strings.lock_policy_every.to_owned(), every),
                    ],
                    cx,
                    |view, index, cx| view.security_set_lock_policy(index == 1, cx),
                ),
            ));
            if !every {
                rows.push(
                    self.settings_row(
                        "lock-idle",
                        strings.lock_idle_label,
                        strings.lock_idle_hint,
                        div()
                            .w(metrics.scale(IDLE_FIELD_WIDTH))
                            .max_w(components::settings_row_content_cap(metrics))
                            .debug_selector(|| "security.lock.idle".to_owned())
                            .child(self.security.idle_field.clone()),
                    ),
                );
            }
        }
        if let Some(_problem) = &lock.problem {
            rows.push(
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "settings.row.lock-problem".to_owned())
                    .child(self.settings_tone_row(
                        Tone::Danger,
                        "security.lock.problem",
                        strings.lock_settings_problem,
                        None,
                    )),
            );
        }
        self.settings_card("lock", rows)
    }

    /// The connections that reference one record of the vault, whatever their
    /// protocol: an SSH host and a desktop record name a record the same way,
    /// so the page counts and lists them together (R1).
    fn referencing_records(
        &self,
        key: Option<KeyId>,
        credential: Option<CredentialId>,
    ) -> Vec<ConnectionRecord> {
        self.book
            .hosts()
            .iter()
            .filter(|host| match (key, credential) {
                (Some(key), _) => host.managed_key_id() == Some(key),
                (_, Some(credential)) => host.vault_credentials().contains(&credential),
                _ => false,
            })
            .cloned()
            .map(ConnectionRecord::Ssh)
            .chain(
                self.book
                    .connections()
                    .iter()
                    .filter(|host| {
                        key.is_none()
                            && credential.is_some_and(|id| host.vault_credentials().contains(&id))
                    })
                    .cloned(),
            )
            .collect()
    }

    // -----------------------------------------------------------------------
    // Actions
    // -----------------------------------------------------------------------

    /// Opens the dialog, or runs the immediate action, one control asked for.
    pub(crate) fn security_start(&mut self, action: SecurityAction, cx: &mut Context<Self>) {
        if self.security.busy() || self.security.dialog.is_some() {
            return;
        }
        let strings = self.security_strings();
        self.security_reset_reveal();
        match action {
            SecurityAction::Import => {
                let max_h = self.metrics().scale(PEM_AREA_MAX_HEIGHT);
                let pem = cx.new(|cx| {
                    let mut area = TextArea::new("", max_h, cx);
                    area.set_placeholder(strings.import_paste, cx);
                    area.set_monospace(true, cx);
                    area.set_fills_height(true, cx);
                    area
                });
                let passphrase = self.security_secret_field(cx);
                passphrase.update(cx, |field, cx| {
                    field.set_placeholder(strings.import_optional, cx)
                });
                let name = self.security_dialog_text_field("", "", false, true, cx);
                let pem_focus = pem.read(cx).focus_handle().clone();
                let pass_focus = passphrase.read(cx).focus_handle().clone();
                let name_focus = name.read(cx).focus_handle().clone();
                pem.update(cx, |area, _cx| {
                    let next = pass_focus.clone();
                    let prev = name_focus.clone();
                    area.on_tab(move |back, window, _app| {
                        window.focus(if back { &prev } else { &next });
                        true
                    });
                });
                passphrase.update(cx, |field, _cx| {
                    let next = name_focus.clone();
                    let prev = pem_focus.clone();
                    field.on_tab(move |back, window, _app| {
                        window.focus(if back { &prev } else { &next });
                        true
                    });
                });
                name.update(cx, |field, _cx| {
                    let next = pem_focus.clone();
                    let prev = pass_focus.clone();
                    field.on_tab(move |back, window, _app| {
                        window.focus(if back { &prev } else { &next });
                        true
                    });
                });
                let mut previous_pem = SecretString::new("");
                cx.observe(&pem, move |this, area, cx| {
                    let now = area.read(cx).text();
                    if now != previous_pem.expose() {
                        previous_pem = SecretString::new(now);
                        if let Some(slot) = this.security_refusal_slot() {
                            *slot = None;
                        }
                    }
                    cx.notify();
                })
                .detach();
                self.field_focus_pending = Some(pem_focus);
                self.security.dialog = Some(SecurityDialog::ImportKey {
                    pem,
                    loading: false,
                    passphrase,
                    name,
                    refusal: None,
                });
            }
            SecurityAction::Generate => {
                let name = self.security_dialog_text_field("", "", false, true, cx);
                let comment = self.security_dialog_text_field("", "", false, true, cx);
                TextField::wire_tab_ring(&[name.clone(), comment.clone()], cx);
                self.field_focus_pending = Some(name.read(cx).focus_handle().clone());
                self.security.dialog = Some(SecurityDialog::GenerateKey {
                    kind: keys_api::ManagedKeyKind::MlDsa44Ed25519,
                    name,
                    comment,
                    refusal: None,
                });
            }
            SecurityAction::NewCredential => self.start_password_form(None, cx),
            SecurityAction::EditKey(id) => {
                let Some(key) = self.security_key_meta(id) else {
                    return;
                };
                let name = self.security_dialog_text_field("", key.name(), false, true, cx);
                let comment = self.security_dialog_text_field(
                    "",
                    key.comment().unwrap_or_default(),
                    false,
                    true,
                    cx,
                );
                TextField::wire_tab_ring(&[name.clone(), comment.clone()], cx);
                self.field_focus_pending = Some(name.read(cx).focus_handle().clone());
                self.security.dialog = Some(SecurityDialog::EditKey {
                    key,
                    name,
                    comment,
                    refusal: None,
                });
            }
            SecurityAction::ExportKey(id) => {
                let Some(key) = self.security_key_meta(id) else {
                    return;
                };
                let passphrase = self.security_secret_field(cx);
                let confirm = self.security_secret_field(cx);
                passphrase.update(cx, |field, cx| field.set_placeholder("", cx));
                confirm.update(cx, |field, cx| field.set_placeholder("", cx));
                TextField::wire_tab_ring(&[passphrase.clone(), confirm.clone()], cx);
                self.field_focus_pending = Some(passphrase.read(cx).focus_handle().clone());
                self.security.dialog = Some(SecurityDialog::ExportKey {
                    key,
                    passphrase,
                    confirm,
                    bcrypt_rounds: keys_api::DEFAULT_BCRYPT_ROUNDS,
                    include_public_key: true,
                    plain: false,
                    plain_confirmed: false,
                    choosing: false,
                    refusal: None,
                });
            }
            SecurityAction::RotateKey(id) => {
                let Some(meta) = self
                    .security
                    .content
                    .as_ref()
                    .and_then(|v| v.key(id))
                    .map(|r| r.meta())
                else {
                    return;
                };
                let Some(hosts) = rotation::Selection::new(self.book.hosts(), meta) else {
                    return;
                };
                let previous_name = meta.name();
                let name = self.security_dialog_text_field(
                    "",
                    &format!("{previous_name} 2"),
                    false,
                    true,
                    cx,
                );
                self.field_focus_pending = Some(name.read(cx).focus_handle().clone());
                self.security.dialog = Some(SecurityDialog::RotateKey {
                    previous: id,
                    kind: keys_api::ManagedKeyKind::MlDsa44Ed25519,
                    name,
                    hosts,
                    retire: false,
                    refusal: None,
                });
            }
            SecurityAction::DeleteKey(id) => self.ask_delete_record(SecurityRecord::Key(id), cx),
            SecurityAction::EditCredential(id) => self.start_password_form(Some(id), cx),
            SecurityAction::DuplicateCredential(id) => self.security_duplicate(id, cx),
            SecurityAction::DeleteCredential(id) => {
                self.ask_delete_record(SecurityRecord::Credential(id), cx)
            }
        }
        cx.notify();
    }

    /// Creates a dialog text field that clears stale refusal banners on edit and
    /// optionally submits the dialog on Enter.
    fn security_dialog_text_field(
        &self,
        placeholder: &'static str,
        initial: &str,
        keeps_breaks: bool,
        submit_on_enter: bool,
        cx: &mut Context<Self>,
    ) -> Entity<TextField> {
        let initial_owned = initial.to_owned();
        let field = cx.new(|cx| {
            let mut field = if initial_owned.is_empty() {
                TextField::new(placeholder, cx)
            } else {
                TextField::with_text(placeholder, initial_owned, cx)
            };
            if keeps_breaks {
                field.set_keeps_line_breaks(true, cx);
            }
            field
        });
        if submit_on_enter {
            self.security_submit_on_enter(&field, cx);
        }
        self.security_observe_dialog_field(&field, cx);
        field
    }

    /// A masked, revealable field for a secret a dialog asks for.
    fn security_secret_field(&self, cx: &mut Context<Self>) -> Entity<TextField> {
        let strings = self.security_strings();
        let field = cx.new(|cx| {
            let mut field = TextField::new(strings.credential_password, cx);
            field.set_masked(true, cx);
            field.set_revealable(true, cx);
            field
        });
        self.security_submit_on_enter(&field, cx);
        self.security_observe_dialog_field(&field, cx);
        field
    }

    fn security_submit_on_enter(&self, field: &Entity<TextField>, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let origin = field.read(cx).focus_handle().clone();
        field.update(cx, |field, _| {
            field.on_submit(move |_, window, app| {
                let owner = owner.clone();
                let origin = origin.clone();
                window.defer(app, move |_, app| {
                    let _ = owner.update(app, |view, cx| {
                        if view.security_dialog_owns_focus(&origin, cx) {
                            view.security_submit(cx);
                        }
                    });
                });
                false
            });
        });
    }

    fn security_observe_dialog_field(&self, field: &Entity<TextField>, cx: &mut Context<Self>) {
        let mut previous = SecretString::new(field.read(cx).text());
        cx.observe(field, move |this, field, cx| {
            if !this.security_dialog_owns_focus(field.read(cx).focus_handle(), cx) {
                return;
            }
            let now = field.read(cx).text();
            if now != previous.expose() {
                previous = SecretString::new(now);
                if let Some(slot) = this.security_refusal_slot() {
                    *slot = None;
                }
            }
            cx.notify();
        })
        .detach();
    }

    /// Opens the system file picker to load a local private key file into the Import dialog.
    fn security_browse_import_file(&mut self, cx: &mut Context<Self>) {
        let Some(pem) = self.security.dialog.as_ref().and_then(dialog_pem) else {
            return;
        };
        let field = pem.entity_id();
        let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                if view
                    .security
                    .dialog
                    .as_ref()
                    .and_then(dialog_pem)
                    .is_some_and(|pem| pem.entity_id() == field)
                {
                    view.security_load_import_file(&path, cx);
                }
            });
        })
        .detach();
    }

    /// Never block the window on a network drive, or let a late result overwrite
    /// another dialog or a paste made while the file was being read.
    pub(crate) fn security_load_import_file(
        &mut self,
        path: &std::path::Path,
        cx: &mut Context<Self>,
    ) {
        if self.security.busy() {
            return;
        }
        let Some(SecurityDialog::ImportKey {
            pem,
            loading,
            refusal,
            ..
        }) = self.security.dialog.as_mut()
        else {
            return;
        };
        if *loading {
            return;
        }
        *loading = true;
        *refusal = None;
        let field = pem.entity_id();
        let before = SecretString::new(pem.read(cx).text());
        let path = path.to_owned();
        let suggested = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let strings = self.security_strings();
        let work = cx.background_executor().spawn(async move {
            match std::fs::metadata(&path) {
                Ok(meta) if !meta.is_file() => Err(strings.import_regular_file.to_owned()),
                Err(error) => Err(format!("{}: {error}", strings.import_file_failed)),
                Ok(_) => std::fs::read_to_string(&path)
                    .map(SecretString::new)
                    .map_err(|error| format!("{}: {error}", strings.import_file_failed)),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |view, cx| {
                let Some(SecurityDialog::ImportKey {
                    pem,
                    name,
                    loading,
                    refusal,
                    ..
                }) = view.security.dialog.as_mut()
                else {
                    return;
                };
                if pem.entity_id() != field || !*loading {
                    return;
                }
                *loading = false;
                if pem.read(cx).text() != before.expose() {
                    *refusal = Some(strings.import_changed.to_owned());
                } else {
                    match result {
                        Ok(contents) if contents.expose().trim().is_empty() => {
                            *refusal = Some(strings.import_empty_file.to_owned())
                        }
                        Ok(contents) => {
                            pem.update(cx, |area, cx| area.replace_all(contents.expose(), cx));
                            if name.read(cx).text().trim().is_empty()
                                && let Some(suggested) = suggested
                            {
                                name.update(cx, |input, cx| input.set_text(suggested, cx));
                            }
                        }
                        Err(message) => *refusal = Some(message),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn security_key_meta(&self, id: KeyId) -> Option<Arc<ManagedKeyMeta>> {
        let meta = self.security.content.as_ref()?.key(id)?.meta();
        meta.is_live().then(|| Arc::new(meta.clone()))
    }

    /// The strength meter under a password field: four segments and one line
    /// naming the level and the estimate. Nothing is drawn for an empty field,
    /// and the password itself is only measured, never drawn.
    fn security_strength_meter(
        &self,
        field: Option<&Entity<TextField>>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let estimate = password_strength(field?.read(cx).text())?;
        let (level, tone, filled) = match estimate.level {
            Strength::Weak => (strings.strength_weak, Tone::Danger, 1),
            Strength::Fair => (strings.strength_fair, Tone::Warning, 2),
            Strength::Strong => (strings.strength_strong, Tone::Positive, 3),
            Strength::VeryStrong => (strings.strength_very_strong, Tone::Positive, 4),
        };
        let mut bar = div()
            .flex()
            .w_full()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "security.dialog.strength.bar".to_owned());
        for index in 0..4 {
            bar = bar.child(
                div()
                    .flex_1()
                    .h(metrics.scale(spacing::HAIRLINE))
                    .rounded_full()
                    .bg(if index < filled {
                        tone.text()
                    } else {
                        theme::swatch(palette::BORDER)
                    }),
            );
        }
        let mut line = copy::fill(strings.strength_label, &[("level", level)]);
        line.push_str(" \u{b7} ");
        line.push_str(&copy::fill(
            strings.strength_bits,
            &[("bits", &estimate.bits.to_string())],
        ));
        if estimate.pattern {
            line.push_str(" \u{b7} ");
            line.push_str(strings.strength_pattern);
        }
        Some(
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HALF))
                .debug_selector(|| "security.dialog.strength".to_owned())
                .child(bar)
                .child(
                    div()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(tone.text())
                        .debug_selector(|| "security.dialog.strength.label".to_owned())
                        .child(SharedString::from(line)),
                ),
        )
    }

    /// Switches the active [`SecurityFilter`], clearing revealed secrets and any
    /// detail selection that the new filter hides.
    fn security_set_filter(&mut self, filter: SecurityFilter, cx: &mut Context<Self>) {
        if self.security.filter == filter {
            return;
        }
        self.security.filter = filter;
        self.security_reset_reveal();
        self.security
            .list_scroll
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        let visible = self.security_visible_records(cx);
        if let Some(detail) = self.security.detail
            && !visible.contains(&detail)
        {
            self.security.detail = None;
        }
        if let Some(cursor) = self.security.cursor
            && !visible.contains(&cursor)
        {
            self.security.cursor = visible.first().copied();
        }
        self.reveal_vault_row(self.security.cursor, &visible);
        cx.notify();
    }

    /// Moves keyboard focus from the search box into the vault record list.
    pub(crate) fn security_focus_list(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let visible = self.security_visible_records(cx);
        if visible.is_empty() {
            return false;
        }
        if self.security.cursor.is_none_or(|c| !visible.contains(&c)) {
            self.security.cursor = self
                .security
                .detail
                .filter(|d| visible.contains(d))
                .or_else(|| visible.first().copied());
        }
        self.reveal_vault_row(self.security.cursor, &visible);
        window.focus(&self.security.list_focus);
        cx.notify();
        true
    }

    /// Steps the keyboard cursor up or down across visible vault records.
    pub(crate) fn security_step_cursor(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let visible = self.security_visible_records(cx);
        if visible.is_empty() {
            return false;
        }
        let current = self
            .security
            .cursor
            .or(self.security.detail)
            .and_then(|record| visible.iter().position(|candidate| *candidate == record));
        let last = visible.len() - 1;
        let next = match current {
            Some(index) => index.saturating_add_signed(delta).min(last),
            None if delta == isize::MAX || delta < 0 && delta != isize::MIN => last,
            None => 0,
        };
        self.security.cursor = Some(visible[next]);
        self.security
            .list_scroll
            .scroll_to_item(next, gpui::ScrollStrategy::Center);
        cx.notify();
        true
    }

    /// Opens the detail card for the keyboard-focused vault record.
    pub(crate) fn security_activate_cursor(&mut self, cx: &mut Context<Self>) -> bool {
        let visible = self.security_visible_records(cx);
        if visible.is_empty() {
            return false;
        }
        let target = self
            .security
            .cursor
            .filter(|record| visible.contains(record))
            .or_else(|| visible.first().copied());
        let Some(record) = target else {
            return false;
        };
        self.reveal_vault_row(Some(record), &visible);
        self.security_pick(record, cx);
        true
    }

    fn security_workbench_capture_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.security.lock.locked || self.security.dialog.is_some() {
            return false;
        }
        // An open menu has its own keys.
        if self.open_picker_kind().is_some() {
            return false;
        }
        if let Some(spent) = self.vault_stop_key(event, window, cx) {
            return spent;
        }
        if self.vault_menu_key(event, window, cx) {
            return true;
        }
        if event.keystroke.modifiers.number_of_modifiers() != 0 {
            return false;
        }
        let search_focused = self
            .security
            .search
            .read(cx)
            .focus_handle()
            .is_focused(window);
        let list_focused = self.security.list_focus.is_focused(window);
        if search_focused && self.security.search.read(cx).is_composing() {
            return false;
        }
        match event.keystroke.key.as_str() {
            key @ ("home" | "end" | "pageup" | "pagedown") if list_focused => {
                let height = self
                    .security
                    .list_scroll
                    .0
                    .borrow()
                    .base_handle
                    .bounds()
                    .size
                    .height;
                let page = (height / self.vault_row_height()).floor().max(1.0) as isize;
                let step = match key {
                    "home" => isize::MIN,
                    "end" => isize::MAX,
                    "pageup" => -page,
                    _ => page,
                };
                self.security_step_cursor(step, cx)
            }
            "tab" if list_focused => self.focus_vault_stops(window, cx),
            "down" => {
                if search_focused {
                    self.settings_nav.clear_nav_focus();
                    window.focus(&self.security.list_focus);
                }
                self.security_step_cursor(1, cx) || list_focused
            }
            "up" if !search_focused => self.security_step_cursor(-1, cx) || list_focused,
            "enter" => {
                let activated = self.security_activate_cursor(cx);
                if activated && search_focused {
                    self.settings_nav.clear_nav_focus();
                    window.focus(&self.security.list_focus);
                }
                activated
            }
            _ => false,
        }
    }

    /// Chooses the record whose detail card is drawn.
    fn security_pick(&mut self, record: SecurityRecord, cx: &mut Context<Self>) {
        if self.workspace.destination() == super::Destination::Settings {
            self.settings_note_keys_item();
        }
        self.security_reset_reveal();
        if self.security.detail != Some(record) {
            self.security.public_expanded = false;
            self.security
                .detail_scroll
                .set_offset(gpui::point(px(0.0), px(0.0)));
        }
        self.security.detail = Some(record);
        self.security.cursor = Some(record);
        cx.notify();
    }

    /// Collapses the detail card and clears any revealed secret.
    pub(crate) fn security_close_detail(&mut self, cx: &mut Context<Self>) -> bool {
        if self.security.pending_unbind.take().is_some() {
            cx.notify();
            return true;
        }
        if self.security.detail.is_some() || self.security.revealed {
            self.security.public_expanded = false;
            self.security.detail = None;
            self.security_reset_reveal();
            cx.notify();
            return true;
        }
        false
    }

    /// Whether a shared credential secret is currently revealed in the detail card.
    pub(crate) fn security_is_revealed(&self) -> bool {
        self.security.revealed
    }

    /// Resets any revealed secret when leaving the vault view.
    pub(crate) fn security_reset_reveal(&mut self) {
        self.security.pending_unbind = None;
        self.security.revealed = false;
        // Keep connection and unlock work queued. Only the abandoned display
        // and clipboard requests belong to the previous record or surface.
        self.security
            .lock
            .pending
            .retain(|step| !matches!(step, SecurityPending::Reveal(_) | SecurityPending::Copy(_)));
    }

    /// Closes the page's dialog; a job in flight keeps it until it ends.
    pub(crate) fn security_close_dialog(&mut self, cx: &mut Context<Self>) {
        if !self.security.busy {
            self.dismiss_security_dialog(cx);
        }
    }

    fn dismiss_security_dialog(&mut self, cx: &mut Context<Self>) {
        let closing_unlock = matches!(
            self.security.dialog,
            Some(SecurityDialog::UnlockLocalMaster { .. })
        );
        let closing_export = matches!(self.security.dialog, Some(SecurityDialog::ExportKey { .. }));
        if let Some(dialog) = self.security.dialog.take() {
            dialog.zeroize_sensitive_inputs(cx);
        }
        self.security
            .dialog_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
        if closing_export {
            self.security
                .lock
                .pending
                .retain(|step| !matches!(step, SecurityPending::ExportKey { .. }));
        }
        if closing_unlock && self.security.lock.verifying {
            let epoch = self.security.verify_epoch;
            self.security_verify_finished(epoch, Err(BiometricError::Cancelled), cx);
        }
        let had_bind = self.security.pending_bind.take();
        // NOTE: Do NOT clear `rotation_public_key` / `pending_rotation` here —
        // Stage 1 rotation keeps its deployment reminder until the user explicitly
        // retires or dismisses the old key (R1).
        let return_to_connection_dialog = match had_bind {
            Some(PendingVaultBind::SshManagedKey | PendingVaultBind::SshSharedCredential) => {
                self.host_fields.is_some()
            }
            Some(PendingVaultBind::DesktopSharedCredential) => self.protocol_fields.is_some(),
            None => false,
        };
        if return_to_connection_dialog {
            self.focus_host_dialog = true;
            self.focus_host_dialog_keep_return = true;
        } else {
            if self.host_fields.is_none() && self.protocol_fields.is_none() && self.backup.is_none()
            {
                self.modal_focus_captured = false;
            }
            self.restore_focus_pending = true;
        }
        cx.notify();
    }

    /// Changes the open dialog, when there is one to change.
    fn security_dialog_with<R>(
        &mut self,
        change: impl FnOnce(&mut SecurityDialog) -> R,
        cx: &mut Context<Self>,
    ) -> Option<R> {
        let result = self.security.dialog.as_mut().map(change);
        if result.is_some() {
            cx.notify();
        }
        result
    }

    /// Chooses the kind a generation or a rotation generates.
    fn security_set_generate_kind(
        &mut self,
        kind: keys_api::ManagedKeyKind,
        cx: &mut Context<Self>,
    ) {
        self.security_dialog_with(
            |dialog| match dialog {
                SecurityDialog::GenerateKey { kind: slot, .. }
                | SecurityDialog::RotateKey { kind: slot, .. } => *slot = kind,
                _ => {}
            },
            cx,
        );
    }

    /// Turns the plain export of a private key on or off.
    fn security_toggle_plain_export(&mut self, cx: &mut Context<Self>) {
        self.security_dialog_with(
            |dialog| {
                if let SecurityDialog::ExportKey {
                    plain,
                    plain_confirmed,
                    refusal,
                    ..
                } = dialog
                {
                    *plain = !*plain;
                    *plain_confirmed = false;
                    *refusal = None;
                }
            },
            cx,
        );
    }

    /// Accepts, or takes back, the risk of a plain export.
    fn security_toggle_plain_confirm(&mut self, cx: &mut Context<Self>) {
        self.security_dialog_with(
            |dialog| {
                if let SecurityDialog::ExportKey {
                    plain_confirmed,
                    refusal,
                    ..
                } = dialog
                {
                    *plain_confirmed = !*plain_confirmed;
                    *refusal = None;
                }
            },
            cx,
        );
    }

    /// Chooses bcrypt-pbkdf rounds preset for encrypted key export (R1).
    fn security_set_export_rounds(&mut self, rounds: u32, cx: &mut Context<Self>) {
        self.security_dialog_with(
            |dialog| {
                if let SecurityDialog::ExportKey { bcrypt_rounds, .. } = dialog {
                    *bcrypt_rounds = rounds;
                }
            },
            cx,
        );
    }

    /// Toggles writing a companion `.pub` file on private key export (R1).
    fn security_toggle_export_pub(&mut self, cx: &mut Context<Self>) {
        self.security_dialog_with(
            |dialog| {
                if let SecurityDialog::ExportKey {
                    include_public_key, ..
                } = dialog
                {
                    *include_public_key = !*include_public_key;
                }
            },
            cx,
        );
    }

    /// Toggles the secondary risk confirmation checkbox on forgotten local master reset (R4).
    fn security_toggle_reset_master_confirm(&mut self, cx: &mut Context<Self>) {
        self.security_dialog_with(
            |dialog| {
                if let SecurityDialog::ResetLocalMaster {
                    confirmed, refusal, ..
                } = dialog
                {
                    *confirmed = !*confirmed;
                    *refusal = None;
                }
            },
            cx,
        );
    }

    /// Chooses whether a rotation deletes the old key once nothing uses it.
    fn security_toggle_retire(&mut self, cx: &mut Context<Self>) {
        self.security_dialog_with(
            |dialog| {
                if let SecurityDialog::RotateKey {
                    retire, refusal, ..
                } = dialog
                {
                    *retire = !*retire;
                    *refusal = None;
                }
            },
            cx,
        );
    }

    /// Unbinds one connection from the record its detail card shows: the record
    /// keeps everything else and asks for a sign-in choice at the next
    /// connection.
    fn security_unbind(&mut self, record: SecurityRecord, host: HostId, cx: &mut Context<Self>) {
        if self.security.busy() || self.security.dialog.is_some() {
            return;
        }
        let Some(name) = self
            .book
            .connection(host)
            .map(|host| host.name().to_owned())
        else {
            return;
        };
        self.security_run(
            Box::new(move |content, hosts, connections| {
                // Only the record's reference goes; the vault's records keep
                // everything they had. An SSH host loses the method that read
                // the reference, which clears it (ADR-1); a desktop record has
                // no method, so the reference itself goes. The changed record
                // alone travels back, so the finish replays this one change
                // instead of overwriting the whole book the job started from.
                let changed = if let Some(target) =
                    hosts.iter().find(|candidate| candidate.id() == host)
                {
                    let mut unbound = target.clone();
                    match record {
                        SecurityRecord::Key(id) if unbound.managed_key_id() == Some(id) => {
                            unbound.set_auth(None);
                        }
                        SecurityRecord::Credential(id) if unbound.credential_id() == Some(id) => {
                            unbound.set_auth(None);
                        }
                        _ => return Err("the connection does not use this record".to_owned()),
                    }
                    ConnectionRecord::Ssh(unbound)
                } else if let Some(target) =
                    connections.iter().find(|candidate| candidate.id() == host)
                {
                    let mut unbound = target.clone();
                    match (&mut unbound, record) {
                        (ConnectionRecord::Rdp(config), SecurityRecord::Credential(id))
                            if config.credential_id() == Some(id) =>
                        {
                            config.set_credential_id(None);
                        }
                        (ConnectionRecord::Vnc(config), SecurityRecord::Credential(id))
                            if config.credential_id() == Some(id) =>
                        {
                            config.set_credential_id(None);
                        }
                        _ => return Err("the connection does not use this record".to_owned()),
                    }
                    unbound
                } else {
                    return Err("the connection is no longer saved".to_owned());
                };
                let _ = content;
                Ok(SecurityChange::Save {
                    report: SecurityReport::Unbound { host: name },
                    records: vec![changed],
                })
            }),
            cx,
        );
    }

    /// Creates an independent copy of a shared password: the same value under
    /// a new identity, so the original's hosts keep the original's future.
    fn security_duplicate(&mut self, id: CredentialId, cx: &mut Context<Self>) {
        if self.security.busy() {
            return;
        }
        let device = self.security.device.clone();
        self.security_run(
            Box::new(move |content, _, _| {
                let record = content
                    .credential(id)
                    .ok_or_else(|| "the vault holds no such password".to_owned())?;
                if record.meta().deleted().is_some() {
                    return Err("the vault holds no such password".to_owned());
                }
                let copy_meta = record.meta().duplicated(&device);
                let secret = record
                    .secret()
                    .cloned()
                    .ok_or_else(|| "the vault holds no such password".to_owned())?;
                content
                    .insert_credential(VaultCredentialRecord::new(copy_meta, secret))
                    .map_err(|error| error.to_string())?;
                Ok(SecurityChange::Save {
                    report: SecurityReport::CredentialDuplicated,
                    records: Vec::new(),
                })
            }),
            cx,
        );
    }

    // -----------------------------------------------------------------------
    // Dialog submission
    // -----------------------------------------------------------------------

    /// Runs what the open dialog describes. The dialog's fields are read as
    /// owned values first, so a refusal can be written back into the very
    /// dialog it came from without losing what was typed; the dialog leaves
    /// only when a job was started.
    pub(super) fn security_submit(&mut self, cx: &mut Context<Self>) {
        if self.security.busy() || self.security.dialog.is_none() || self.security_import_loading()
        {
            return;
        }
        let strings = self.security_strings();
        let snapshot = security_dialog_snapshot(self.security.dialog.as_ref(), cx);
        let Some(snapshot) = snapshot else {
            return;
        };
        match snapshot {
            DialogSnapshot::Import {
                pem,
                passphrase,
                name,
            } => {
                if pem.expose().trim().is_empty() || name.is_empty() {
                    if let Some(slot) = self.security_refusal_slot() {
                        *slot = Some(strings.import_missing.to_owned());
                    }
                    self.security_focus_missing_field(cx);
                    cx.notify();
                    return;
                }
                let device = self.security.device.clone();
                self.security_run(
                    Box::new(move |content, _, _| {
                        security_import(content, &pem, &passphrase, &name, &device, strings)
                    }),
                    cx,
                );
            }
            DialogSnapshot::Generate {
                kind,
                name,
                comment,
            } => {
                if name.is_empty() {
                    if let Some(slot) = self.security_refusal_slot() {
                        *slot = Some(strings.name_required.to_owned());
                    }
                    self.security_focus_missing_field(cx);
                    cx.notify();
                    return;
                }
                let device = self.security.device.clone();
                self.security_run(
                    Box::new(move |content, _, _| {
                        let key = keys_api::generate_with_comment(kind, &comment)
                            .map_err(|e| e.to_string())?;
                        let public =
                            keys_api::public_data(&key).map_err(|error| error.to_string())?;
                        // The vault stores the key as OpenSSH text it can hand
                        // to one attempt at a time; this build never re-encrypts
                        // it with a passphrase of its own.
                        let body = keys_api::export_private_key(&key, None)
                            .map_err(|error| error.to_string())?;
                        let id = KeyId::new();
                        content
                            .insert_key(VaultKeyRecord::new(
                                ManagedKeyMeta::new(
                                    id,
                                    name,
                                    public.algorithm,
                                    public.authorized_key,
                                    public.fingerprint,
                                    (!comment.is_empty()).then(|| comment.clone()),
                                    VaultRecordVersion::new(1, device),
                                ),
                                body,
                            ))
                            .map_err(|error| error.to_string())?;
                        Ok(SecurityChange::Save {
                            report: SecurityReport::KeySaved(id),
                            records: Vec::new(),
                        })
                    }),
                    cx,
                );
            }
            DialogSnapshot::EditKey { key, name, comment } => {
                if name.is_empty() {
                    if let Some(slot) = self.security_refusal_slot() {
                        *slot = Some(strings.name_required.to_owned());
                    }
                    self.security_focus_missing_field(cx);
                    cx.notify();
                    return;
                }
                let device = self.security.device.clone();
                self.security_run(
                    Box::new(move |content, _, _| {
                        let record = content
                            .key(key.id())
                            .filter(|record| record.meta() == key.as_ref())
                            .ok_or_else(|| strings.key_record_changed.to_owned())?;
                        let key = key.id();
                        let (updated_body, updated_public) = if let Some(body) =
                            record.private_key()
                            && let Ok((new_body, public)) =
                                keys_api::update_pem_comment(body, None, &comment)
                        {
                            (Some(new_body), public.authorized_key)
                        } else {
                            (None, record.meta().public_key().to_owned())
                        };
                        let edited = renamed_key_meta_with_public(
                            record.meta(),
                            name,
                            updated_public,
                            if comment.is_empty() {
                                None
                            } else {
                                Some(comment)
                            },
                            &device,
                        );
                        replace_key_record(content, key, edited, updated_body)?;
                        Ok(SecurityChange::Save {
                            report: SecurityReport::KeySaved(key),
                            records: Vec::new(),
                        })
                    }),
                    cx,
                );
            }
            DialogSnapshot::Export => {
                // The primary action of the export dialog is the file choice;
                // the job itself starts once a path came back.
                self.security_choose_export(cx);
            }
            DialogSnapshot::Rotate {
                previous,
                version,
                kind,
                name,
                moving,
                retire,
            } => {
                if name.is_empty() {
                    if let Some(slot) = self.security_refusal_slot() {
                        *slot = Some(strings.name_required.to_owned());
                    }
                    self.security_focus_missing_field(cx);
                    cx.notify();
                    return;
                }
                if let Some(SecurityDialog::RotateKey { hosts, .. }) = self.security.dialog.as_ref()
                    && !hosts.current(self.book.hosts(), previous)
                {
                    if let Some(slot) = self.security_refusal_slot() {
                        *slot = Some(strings.rotate_key_changed.to_owned());
                    }
                    cx.notify();
                    return;
                }
                if moving.is_empty() {
                    if let Some(slot) = self.security_refusal_slot() {
                        *slot = Some(strings.rotate_none.to_owned());
                    }
                    cx.notify();
                    return;
                }
                let device = self.security.device.clone();
                self.security_run(
                    Box::new(move |content, hosts, _connections| {
                        if content.key(previous).is_none_or(|key| {
                            !key.meta().is_live() || key.meta().version() != &version
                        }) {
                            return Err(strings.rotate_key_changed.to_owned());
                        }
                        security_rotate(
                            content, hosts, previous, kind, &name, moving, retire, device,
                        )
                    }),
                    cx,
                );
            }
            DialogSnapshot::DeleteRecord => self.submit_delete_record(cx),
            DialogSnapshot::NewCredential {
                name,
                user,
                password,
            } => {
                if name.is_empty() || password.is_empty() {
                    if let Some(slot) = self.security_refusal_slot() {
                        *slot = Some(
                            if name.is_empty() {
                                strings.name_required
                            } else {
                                strings.password_missing
                            }
                            .to_owned(),
                        );
                    }
                    self.security_focus_missing_field(cx);
                    cx.notify();
                    return;
                }
                let device = self.security.device.clone();
                self.security_run(
                    Box::new(move |content, _, _| {
                        let id = CredentialId::new();
                        content
                            .insert_credential(VaultCredentialRecord::new(
                                CredentialMeta::new(
                                    id,
                                    name,
                                    (!user.is_empty()).then_some(user),
                                    VaultRecordVersion::new(1, device),
                                ),
                                password,
                            ))
                            .map_err(|error| error.to_string())?;
                        Ok(SecurityChange::Save {
                            report: SecurityReport::CredentialSaved(id),
                            records: Vec::new(),
                        })
                    }),
                    cx,
                );
            }
            DialogSnapshot::EditCredential {
                credential,
                version,
                name,
                user,
                password,
            } => {
                if name.is_empty() {
                    if let Some(slot) = self.security_refusal_slot() {
                        *slot = Some(strings.name_required.to_owned());
                    }
                    self.security_focus_missing_field(cx);
                    cx.notify();
                    return;
                }
                let device = self.security.device.clone();
                self.security_run(
                    Box::new(move |content, _, _| {
                        let record = content
                            .credential(credential)
                            .filter(|entry| {
                                entry.meta().is_live() && entry.meta().version() == &version
                            })
                            .ok_or_else(|| strings.password_changed_elsewhere.to_owned())?;
                        let edited = renamed_credential_meta(
                            record.meta(),
                            name,
                            if user.is_empty() { None } else { Some(user) },
                            &device,
                        );
                        // An empty password field keeps the current one, and
                        // the record keeps its identity: that is what makes the
                        // edit reach every host that references it (R1).
                        let secret = if password.is_empty() {
                            record
                                .secret()
                                .cloned()
                                .ok_or_else(|| "the vault holds no such password".to_owned())?
                        } else {
                            password
                        };
                        replace_credential(content, credential, edited, secret)?;
                        Ok(SecurityChange::Save {
                            report: SecurityReport::CredentialEdited,
                            records: Vec::new(),
                        })
                    }),
                    cx,
                );
            }
            DialogSnapshot::DeleteTrust(review) => {
                self.security_forget_trust_entries_gated(review, cx);
            }
            DialogSnapshot::KnownHosts => self.submit_trust_import(cx),
            DialogSnapshot::TrustDetails => {
                self.security_close_dialog(cx);
            }
            DialogSnapshot::SetupLocalMaster {
                passphrase,
                confirm,
            } => {
                self.security_submit_setup_local_master(passphrase, confirm, cx);
            }
            DialogSnapshot::UnlockLocalMaster { passphrase } => {
                self.security_submit_unlock_local_master(passphrase, cx);
            }
            DialogSnapshot::ChangeLocalMaster {
                current,
                next,
                confirm,
            } => {
                self.security_submit_change_local_master(current, next, confirm, cx);
            }
            DialogSnapshot::DisableLocalMaster { current } => {
                self.security_submit_disable_local_master(current, cx);
            }
            DialogSnapshot::ResetLocalMaster { confirmed } => {
                self.security_submit_reset_local_master(confirmed, cx);
            }
            DialogSnapshot::BiometricRisk => {
                self.security_enable_session_only(cx);
            }
        }
    }

    /// Re-check the fingerprint against the vault opened by this job. A
    /// different window may have replaced the key since the review opened.
    pub(super) fn forget_reviewed_vault_key(
        &mut self,
        change: crate::app::remote::IdentityChange,
        cx: &mut Context<Self>,
    ) {
        if !VaultStore::at(self.store.root()).exists() {
            self.settle_trust_replace_retry(true, cx);
            return;
        }
        let conflict =
            copy::workbench_ux::workbench_ux_for(self.workspace.locale()).remote_review_expired;
        self.security_run(
            Box::new(move |content, _, _| {
                let mut trust = content.trust().clone();
                let algorithm = &change.algorithm;
                let host = &change.address;
                let port = change.port;
                let report = SecurityReport::TrustForgotten {
                    server: format!("{host}:{port} ({algorithm})"),
                };
                let Some(entry) = trust.entry_for(host, port, algorithm) else {
                    return Ok(SecurityChange::ReadOnly(report));
                };
                if entry.fingerprint() != change.stored {
                    return Err(conflict.to_owned());
                }
                trust.forget_algorithm(host, port, algorithm);
                content.set_trust(trust);
                Ok(SecurityChange::Save {
                    report,
                    records: Vec::new(),
                })
            }),
            cx,
        );
    }

    /// Mirrors one identity a connection just accepted into the vault and marks
    /// trust reconciliation dirty so entries are NEVER silently dropped when the
    /// vault is busy, locked, or not yet created (R3).
    pub(super) fn security_mirror_trust(&mut self, _entry: &TrustEntry, cx: &mut Context<Self>) {
        self.security.trust_sync_dirty = true;
        self.security_reconcile_trust(cx);
    }

    /// Reconciles any local `TrustBook` entries missing from the unlocked Vault (R3).
    ///
    /// Called immediately on trust acceptance, whenever the Vault finishes opening/unlocking,
    /// and whenever any Vault job becomes idle, ensuring eventual consistency with zero drops.
    pub(super) fn security_reconcile_trust(&mut self, cx: &mut Context<Self>) {
        if !self.security.trust_sync_dirty
            || self.security.busy()
            || self.security.lock.locked
            || !VaultStore::at(self.store.root()).exists()
        {
            return;
        }
        let Some(vault) = self.security.content.as_ref() else {
            return;
        };
        if vault.trust().covers_addresses(&self.trust_book) {
            self.security.trust_sync_dirty = false;
            return;
        }
        let local_trust = self.trust_book.clone();
        self.security_run_quietly(
            Box::new(move |content, _, _| {
                let mut trust = content.trust().clone();
                let added = trust.merge_missing_from(&local_trust);
                if added == 0 {
                    return Ok(SecurityChange::ReadOnly(SecurityReport::TrustMirrored));
                }
                content.set_trust(trust);
                Ok(SecurityChange::Save {
                    report: SecurityReport::TrustMirrored,
                    records: Vec::new(),
                })
            }),
            cx,
        );
    }

    fn security_refusal_slot(&mut self) -> Option<&mut Option<String>> {
        match self.security.dialog.as_mut() {
            Some(SecurityDialog::ImportKey { refusal, .. })
            | Some(SecurityDialog::GenerateKey { refusal, .. })
            | Some(SecurityDialog::EditKey { refusal, .. })
            | Some(SecurityDialog::ExportKey { refusal, .. })
            | Some(SecurityDialog::RotateKey { refusal, .. })
            | Some(SecurityDialog::Credential(credentials::Form { refusal, .. }))
            | Some(SecurityDialog::DeleteRecord { refusal, .. })
            | Some(SecurityDialog::DeleteTrust { refusal, .. })
            | Some(SecurityDialog::SetupLocalMaster { refusal, .. })
            | Some(SecurityDialog::UnlockLocalMaster { refusal, .. })
            | Some(SecurityDialog::ChangeLocalMaster { refusal, .. })
            | Some(SecurityDialog::DisableLocalMaster { refusal, .. })
            | Some(SecurityDialog::ResetLocalMaster { refusal, .. }) => Some(refusal),
            _ => None,
        }
    }

    /// Marks empty/invalid required fields red and places keyboard focus in the
    /// open dialog's first missing required field after a refusal.
    fn security_focus_missing_field(&mut self, cx: &mut Context<Self>) {
        let target = match self.security.dialog.as_ref() {
            Some(SecurityDialog::ImportKey { pem, name, .. }) => {
                let pem_empty = pem.read(cx).text().trim().is_empty();
                let name_empty = name.read(cx).text().trim().is_empty();
                let pem = pem.clone();
                let name = name.clone();
                pem.update(cx, |a, cx| a.set_invalid(pem_empty, cx));
                name.update(cx, |f, cx| f.set_invalid(name_empty, cx));
                if pem_empty {
                    Some(pem.read(cx).focus_handle().clone())
                } else {
                    Some(name.read(cx).focus_handle().clone())
                }
            }
            Some(
                SecurityDialog::GenerateKey { name, .. }
                | SecurityDialog::EditKey { name, .. }
                | SecurityDialog::RotateKey { name, .. },
            ) => {
                let name = name.clone();
                name.update(cx, |f, cx| f.set_invalid(true, cx));
                Some(name.read(cx).focus_handle().clone())
            }
            Some(SecurityDialog::Credential(form)) => {
                let name = &form.name;
                let secret = &form.secret;
                let name_empty = name.read(cx).text().trim().is_empty();
                let secret_empty = form.existing.is_none() && secret.read(cx).text().is_empty();
                let name = name.clone();
                let secret = secret.clone();
                name.update(cx, |f, cx| f.set_invalid(name_empty, cx));
                secret.update(cx, |f, cx| f.set_invalid(secret_empty, cx));
                if name_empty {
                    Some(name.read(cx).focus_handle().clone())
                } else {
                    Some(secret.read(cx).focus_handle().clone())
                }
            }
            Some(SecurityDialog::ExportKey {
                passphrase,
                confirm,
                ..
            }) => {
                let empty = passphrase.read(cx).text().trim().is_empty();
                let passphrase = passphrase.clone();
                let confirm = confirm.clone();
                passphrase.update(cx, |f, cx| f.set_invalid(empty, cx));
                confirm.update(cx, |f, cx| f.set_invalid(!empty, cx));
                if empty {
                    Some(passphrase.read(cx).focus_handle().clone())
                } else {
                    Some(confirm.read(cx).focus_handle().clone())
                }
            }
            _ => None,
        };
        if target.is_some() {
            self.field_focus_pending = target;
        }
    }

    /// Opens the system's save dialog for a private key export, and exports to
    /// the file it returns. A refused or cancelled choice writes nothing.
    fn security_choose_export(&mut self, cx: &mut Context<Self>) {
        let strings = self.security_strings();
        let (
            key,
            plain,
            plain_confirmed,
            bcrypt_rounds,
            include_public_key,
            pass,
            second,
            choosing,
        ) = match self.security.dialog.as_ref() {
            Some(SecurityDialog::ExportKey {
                key,
                plain,
                plain_confirmed,
                bcrypt_rounds,
                include_public_key,
                passphrase,
                confirm,
                choosing,
                ..
            }) => (
                key.clone(),
                *plain,
                *plain_confirmed,
                *bcrypt_rounds,
                *include_public_key,
                SecretString::new(passphrase.read(cx).text()),
                SecretString::new(confirm.read(cx).text()),
                *choosing,
            ),
            _ => return,
        };
        if choosing || self.security.busy() {
            return;
        }
        // Validate the export form BEFORE asking for fresh verification so:
        // (1) invalid inputs show inline refusals immediately, and
        // (2) validated parameters are carried inside `SecurityPending::ExportKey` so
        //     local master passphrase verification (which replaces the ExportKey dialog
        //     with UnlockLocalMaster) still completes the export cleanly (R1, R4).
        let refusal = if plain {
            (!plain_confirmed).then(|| strings.export_plain_risk.to_owned())
        } else if pass.expose().trim().is_empty() {
            Some(strings.export_passphrase_required.to_owned())
        } else if pass.expose() != second.expose() {
            Some(strings.export_mismatch.to_owned())
        } else {
            None
        };
        if let Some(text) = refusal {
            if let Some(slot) = self.security_refusal_slot() {
                *slot = Some(text);
            }
            if !plain {
                self.security_focus_missing_field(cx);
            }
            cx.notify();
            return;
        }
        let secret = (!plain).then_some(pass);
        let export_options = keys_api::KeyExportOptions {
            bcrypt_rounds,
            include_public_key,
        };
        // A private key leaving the vault is one of the operations that always
        // verify anew, whatever the policy: the gate runs before the file
        // chooser opens, so a cancelled verification leaves no file behind
        // (R3). The grant is one passage - the resumed chooser does not ask
        // for the pass it just got.
        if !self.security.operation_granted
            && self.security_begin_always(
                vec![SecurityPending::ExportKey {
                    key: key.clone(),
                    passphrase: secret.clone(),
                    options: export_options,
                }],
                cx,
            )
        {
            return;
        }
        self.security.operation_granted = false;
        self.security_prompt_export_path(key, secret, export_options, cx);
    }

    /// Opens the OS save chooser for a pre-validated & freshly-verified private key export.
    fn security_prompt_export_path(
        &mut self,
        key: Arc<ManagedKeyMeta>,
        secret: Option<SecretString>,
        export_options: keys_api::KeyExportOptions,
        cx: &mut Context<Self>,
    ) {
        if self.security.busy() {
            return;
        }
        #[cfg(test)]
        if let Some(path) = self.security.export_prompt_path.take() {
            self.security_export_to_with_options(key, path, secret, export_options, cx);
            return;
        }
        let epoch = self.security.vault_epoch;
        let owner = if let Some(SecurityDialog::ExportKey {
            choosing,
            passphrase,
            ..
        }) = self.security.dialog.as_mut()
        {
            *choosing = true;
            Some(passphrase.entity_id())
        } else {
            // Local master verification replaces the original form.
            None
        };
        let directory = default_ssh_directory();
        let name = format!("id_shellune_{}", remote_now());
        let answer = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn(async move |this, cx| {
            let chosen = match answer.await {
                Ok(Ok(Some(path))) => Some(path),
                _ => None,
            };
            let _ = this.update(cx, |view, cx| {
                if view.security.lock.locked || view.security.vault_epoch != epoch {
                    return;
                }
                match (&mut view.security.dialog, owner) {
                    (
                        Some(SecurityDialog::ExportKey {
                            choosing,
                            passphrase,
                            ..
                        }),
                        Some(id),
                    ) if passphrase.entity_id() == id && *choosing => *choosing = false,
                    (None, None) => {}
                    _ => return,
                }
                match chosen {
                    Some(path) => {
                        view.security_export_to_with_options(key, path, secret, export_options, cx)
                    }
                    None => cx.notify(),
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Writes one private key export to `path` with default options (100 KDF rounds + `.pub`).
    #[cfg(test)]
    pub(crate) fn security_export_to(
        &mut self,
        key: KeyId,
        path: PathBuf,
        passphrase: Option<SecretString>,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.security_key_meta(key) else {
            return;
        };
        self.security_export_to_with_options(
            key,
            path,
            passphrase,
            keys_api::KeyExportOptions::default(),
            cx,
        );
    }

    /// Writes one private key export to `path` with explicit KDF rounds and optional `.pub` file (R1).
    fn security_export_to_with_options(
        &mut self,
        key: Arc<ManagedKeyMeta>,
        path: PathBuf,
        passphrase: Option<SecretString>,
        options: keys_api::KeyExportOptions,
        cx: &mut Context<Self>,
    ) {
        if self.security.busy() || self.security.lock.locked {
            return;
        }
        let strings = self.security_strings();
        self.security_run(
            Box::new(move |content, _, _| {
                let body = content
                    .key(key.id())
                    .filter(|record| record.meta() == key.as_ref())
                    .and_then(|record| record.private_key())
                    .ok_or_else(|| strings.key_record_changed.to_owned())?;
                let parsed = keys_api::import_private_key(body, None).map_err(|e| e.to_string())?;
                let bundle = keys_api::export_private_key_with_options(
                    &parsed,
                    passphrase.as_ref(),
                    options,
                )
                .map_err(|error| error.to_string())?;
                write_private_export(&path, bundle.private_pem.expose().as_bytes())?;
                if let Some(public_key) = bundle.public_key {
                    let pub_path = companion_pub_path(&path);
                    write_public_export(&pub_path, public_key.as_bytes())?;
                }
                Ok(SecurityChange::ReadOnly(SecurityReport::Exported { path }))
            }),
            cx,
        );
    }

    /// Records the page's notice for the operation that just ended.
    pub(super) fn security_set_notice(&mut self, tone: Tone, text: String, cx: &mut Context<Self>) {
        // An empty sentence is no notice: the quiet reports (a trust mirror
        // behind a connection) draw nothing rather than an empty banner.
        self.security.notice = (!text.is_empty()).then_some((tone, text));
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // The background job
    // -----------------------------------------------------------------------

    /// Runs one vault edit on the background executor: the page turns busy,
    /// the window keeps drawing, and the outcome arrives as a notice.
    fn security_run(&mut self, edit: SecurityEdit, cx: &mut Context<Self>) {
        self.security.notice = None;
        self.security_run_quietly(edit, cx);
    }

    /// [`Self::security_run`] for a job nobody asked for on the page - the
    /// host passwords a form or a connection hands over: the notice already
    /// drawn stays where it is.
    fn security_run_quietly(&mut self, edit: SecurityEdit, cx: &mut Context<Self>) {
        let store = VaultStore::at(self.store.root());
        let secrets = self.secrets.clone();
        let local_secret = self.security.local_unseal_secret.clone();
        let hosts = self.book.hosts().to_vec();
        let connections = self.book.connections().to_vec();
        // A book that stands in for an unreadable hosts file says nothing about
        // which passwords are still wanted (R7).
        let prune_hosts = !self.hosts_load_blocked();
        self.security.busy = true;
        // The book as the job starts from it, so the finish can tell an edit
        // the user made meanwhile from the change the job itself made.
        self.security.job_book = Some(self.book.records());
        let work = cx.background_executor().spawn(async move {
            security_apply(
                store,
                secrets,
                local_secret,
                SecurityBook {
                    hosts,
                    connections,
                    prune_hosts,
                },
                edit,
            )
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |view, cx| view.security_finished(result, cx));
        })
        .detach();
        cx.notify();
    }

    /// Takes in what one background job did. Records are written only
    /// after the vault was saved; a host file that cannot be written rolls the
    /// vault back to what it was, so neither file describes a state the other
    /// contradicts.
    fn security_finished(&mut self, result: SecurityResult, cx: &mut Context<Self>) {
        // A test can hold the finish of one job, the way the sync panel does, so
        // the busy state the window draws while work is in flight is a thing a
        // test can see rather than a claim about the code.
        #[cfg(test)]
        if self.security.hold_finish {
            self.security.held = Some(result);
            cx.notify();
            return;
        }
        self.security.busy = false;
        if let Some(job) = self.security.host_job.take() {
            self.host_secrets_finished(job, result, cx);
            self.security_job_idle(cx);
            return;
        }
        if let Some(job) = self.security.ai_job.take() {
            self.ai_secrets_finished(job, result, cx);
            self.security_job_idle(cx);
            return;
        }
        if let Some(job) = self.security.mcp_client_job.take() {
            self.mcp_client_secrets_finished(job, result, cx);
            self.security_job_idle(cx);
            return;
        }
        let strings = self.security_strings();
        match result {
            SecurityResult::Applied {
                content,
                previous,
                records,
                changed,
                report,
            } => {
                // An old entry whose password this save now holds is deleted,
                // whichever job carried it (R3).
                self.host_legacy_cleanup(&content, cx);
                // A locked vault stays locked: a write that ran behind the
                // lock's back (a trust deletion, which needs no verification
                // by ADR-6) does not silently hand the secrets back to memory.
                if self.security.lock.locked {
                    self.security.replace_content(None);
                } else {
                    self.security.replace_content(Some(content));
                    self.publish_hub_vault_state(cx);
                }
                if let Some(dialog) = self.security.dialog.take() {
                    dialog.zeroize_sensitive_inputs(cx);
                }
                let mut drifted: Vec<String> = Vec::new();
                if !changed.is_empty() {
                    // The job changed some references, and the vault was
                    // saved against the book as the job saw it. The book may
                    // have moved since: instead of overwriting whole records
                    // with the job's copies - which would quietly revert every
                    // edit made while the Argon2 derivation ran - the job's
                    // sign-in change is replayed on each record as it stands
                    // now. Every other field the user edited is kept, and the
                    // vault stays the authority on what the references say,
                    // which is what keeps the saved mirror and the book
                    // describing one state (ADR-1).
                    let job_book = self
                        .security
                        .job_book
                        .take()
                        .unwrap_or_else(|| self.book.records());
                    let mut next = self.book.clone();
                    let mut failed = None;
                    for id in &changed {
                        let Some(post) = records.iter().find(|record| record.id() == *id) else {
                            continue;
                        };
                        let Some(pre) = job_book.iter().find(|record| record.id() == *id) else {
                            continue;
                        };
                        let Some(current) = self.book.connection(*id) else {
                            // The record was deleted while the job ran: there is
                            // nothing to replay on, and its reference row has
                            // to leave the vault's mirror as well, which the
                            // reconcile pass below does.
                            continue;
                        };
                        let mut merged = current.clone();
                        // The reference fields are the job's to say; everything
                        // else is the record's own, kept as it stands now.
                        match (&mut merged, post) {
                            (ConnectionRecord::Ssh(host), ConnectionRecord::Ssh(post)) => {
                                host.set_auth(post.auth());
                                host.set_managed_key_id(post.managed_key_id());
                                host.set_credential_id(post.credential_id());
                                // A job that moved a key file into the vault
                                // cleared the path: that is its change too.
                                if let ConnectionRecord::Ssh(before) = pre
                                    && before.identity_file() != post.identity_file()
                                {
                                    host.set_identity_file(post.identity_file());
                                }
                            }
                            (ConnectionRecord::Rdp(config), ConnectionRecord::Rdp(post)) => {
                                config.set_credential_id(post.credential_id());
                            }
                            (ConnectionRecord::Vnc(config), ConnectionRecord::Vnc(post)) => {
                                config.set_credential_id(post.credential_id());
                            }
                            // A record cannot change protocol under the job;
                            // the mismatch is not one to guess about.
                            _ => continue,
                        }
                        if current != *pre {
                            // An edit landed here while the job ran; the notice
                            // names it so the overlap is read, not silent.
                            drifted.push(current.name().to_owned());
                        }
                        if merged != current {
                            let outcome = match merged {
                                ConnectionRecord::Ssh(host) => next.update(host, *id),
                                other => next.update_connection(other, *id),
                            };
                            if let Err(error) = outcome {
                                failed = Some(error.to_string());
                                break;
                            }
                        }
                    }
                    match failed {
                        None => match self.write_hosts_file(&next) {
                            Ok(()) => {
                                self.book = next;
                                self.key_presence.forget();
                                self.note_data_changed(cx);
                                let items = self.book.hosts().to_vec();
                                self.workspace.replace_hosts(SectionStatus::Ready, items);
                            }
                            Err(error) => {
                                self.security_rollback(*previous, cx);
                                self.security_set_notice(
                                    Tone::Danger,
                                    format!("{}: {error}", strings.vault_refused),
                                    cx,
                                );
                                return;
                            }
                        },
                        Some(reason) => {
                            self.security_rollback(*previous, cx);
                            self.security_set_notice(Tone::Danger, reason, cx);
                            return;
                        }
                    }
                    // The saved mirror still describes the book the job saw. A
                    // record that vanished under the job is the one case the
                    // replay above cannot cover, so the mirror is rewritten
                    // against the book as it now stands - the vault's own save
                    // checks then see one state again.
                    if HostReference::snapshot_records(&self.book.records())
                        != HostReference::snapshot_records(&records)
                    {
                        self.security_reconcile(cx);
                    }
                }
                self.security.job_book = None;
                if matches!(
                    report,
                    SecurityReport::KeyDeleted | SecurityReport::CredentialDeleted
                ) {
                    self.security.detail = None;
                    self.security.revealed = false;
                }
                match (self.security.pending_bind.take(), &report) {
                    (
                        Some(PendingVaultBind::SshManagedKey),
                        SecurityReport::KeySaved(id)
                        | SecurityReport::ImportedWithWarning { id, .. },
                    ) => {
                        if let Some(draft) = self.hosts.draft_mut() {
                            draft.set_auth(shellune_core::AuthMethodKind::ManagedKey);
                            draft.set_managed_key(Some(*id));
                        }
                        if self.host_fields.is_some() {
                            self.focus_host_dialog = true;
                            self.focus_host_dialog_keep_return = true;
                        } else {
                            self.restore_focus_pending = true;
                        }
                    }
                    (
                        Some(PendingVaultBind::SshSharedCredential),
                        SecurityReport::CredentialSaved(id),
                    ) => {
                        if let Some(draft) = self.hosts.draft_mut() {
                            draft.set_auth(shellune_core::AuthMethodKind::Password);
                            draft.set_credential(Some(*id));
                        }
                        if self.host_fields.is_some() {
                            self.focus_host_dialog = true;
                            self.focus_host_dialog_keep_return = true;
                        } else {
                            self.restore_focus_pending = true;
                        }
                    }
                    (
                        Some(PendingVaultBind::DesktopSharedCredential),
                        SecurityReport::CredentialSaved(id),
                    ) => {
                        if let Some(draft) = self.hosts.protocol_draft_mut() {
                            draft.set_credential(Some(*id));
                            self.host_draft_dirty = true;
                            self.host_confirm_discard = false;
                        }
                        if self.protocol_fields.is_some() {
                            self.focus_host_dialog = true;
                            self.focus_host_dialog_keep_return = true;
                        } else {
                            self.restore_focus_pending = true;
                        }
                    }
                    (Some(_), _) | (None, _) => {
                        if self.host_fields.is_none()
                            && self.protocol_fields.is_none()
                            && self.backup.is_none()
                        {
                            self.modal_focus_captured = false;
                        }
                        self.restore_focus_pending = true;
                    }
                }
                let (tone, text) = if drifted.is_empty() {
                    security_report_text(&report, strings)
                } else {
                    (
                        Tone::Warning,
                        copy::fill(strings.drift_kept, &[("names", &drifted.join(", "))]),
                    )
                };
                match &report {
                    SecurityReport::Rotated {
                        previous_key,
                        previous_name,
                        new_key,
                        count,
                        public_key,
                        retired,
                    } => {
                        self.security.rotation_public_key = Some(public_key.clone());
                        if *retired {
                            self.security.pending_rotation = None;
                        } else {
                            self.security.pending_rotation = Some(PendingKeyRotation {
                                previous_key: *previous_key,
                                previous_name: previous_name.clone(),
                                new_key: *new_key,
                                public_key: public_key.clone(),
                                moved_count: *count,
                            });
                        }
                    }
                    SecurityReport::RotationRetired => {
                        self.security.pending_rotation = None;
                        self.security.rotation_public_key = None;
                    }
                    SecurityReport::TrustChanged => self.security.trust.clear_selection(),
                    SecurityReport::TrustMirrored => {
                        let still_missing =
                            self.security.content.as_ref().is_some_and(|vault| {
                                !vault.trust().covers_addresses(&self.trust_book)
                            });
                        self.security.trust_sync_dirty = still_missing;
                    }
                    _ => {}
                }
                if let SecurityReport::TrustRemoved(review) = &report
                    && !self.finish_local_trust_removal(review, cx)
                {
                    self.security_job_idle_with(false, cx);
                    return;
                }
                if !matches!(report, SecurityReport::TrustMirrored) || !text.is_empty() {
                    self.security_set_notice(tone, text, cx);
                }
                if matches!(report, SecurityReport::TrustForgotten { .. }) {
                    self.settle_trust_replace_retry(true, cx);
                }
                self.security_job_idle_with(true, cx);
                return;
            }
            SecurityResult::Refused(reason) => {
                if let Some(slot) = self.security_refusal_slot() {
                    *slot = Some(reason);
                    cx.notify();
                } else {
                    self.security_set_notice(Tone::Warning, reason, cx);
                }
            }
            SecurityResult::Failed(reason) => {
                let message = format!("{}: {reason}", strings.vault_failed);
                if let Some(slot) = self.security_refusal_slot() {
                    *slot = Some(message);
                    cx.notify();
                } else {
                    self.security_set_notice(Tone::Danger, message, cx);
                }
            }
        }
        // Host passwords that waited for this job go next, as one more job;
        // do not spin-retry a failed trust reconciliation immediately (it stays
        // dirty and retries on the next unlock or successful Vault job).
        self.settle_trust_replace_retry(false, cx);
        self.security_job_idle_with(false, cx);
    }

    /// Rewrites the vault's reference mirror against the book as it now
    /// stands, quietly.
    ///
    /// The bookkeeping half of a finish whose book moved under the job: the
    /// vault was saved against the book the job saw, and a host that vanished
    /// or changed references meanwhile is not one the replay above can carry.
    /// The rewrite says nothing of its own - the notice of the change the user
    /// made is already on the page - but it holds the one-job rule until it
    /// ends, so no second save can race it.
    fn security_reconcile(&mut self, cx: &mut Context<Self>) {
        let Some(mut content) = self.security.content.clone() else {
            return;
        };
        let store = VaultStore::at(self.store.root());
        let secrets = self.secrets.clone();
        let local_secret = self.security.local_unseal_secret.clone();
        let records = records_for_vault_mirror(&content, &content, &self.book.records());
        content.set_references(&HostReference::snapshot_records(&records));
        if !self.hosts_load_blocked() {
            content.prune_host_secrets(&records);
        }
        self.security.busy = true;
        let work = cx.background_executor().spawn(async move {
            store
                .save_records(
                    &content,
                    &records,
                    &vault_unseal_sources_with_local(
                        &store,
                        secrets.as_ref(),
                        local_secret.as_ref(),
                    ),
                    KdfParams::default(),
                    secrets.as_ref(),
                )
                .map(|()| content)
        });
        cx.spawn(async move |this, cx| {
            let outcome = work.await;
            let _ = this.update(cx, |view, cx| {
                view.security.busy = false;
                match outcome {
                    Ok(content) => {
                        if !view.security.lock.locked {
                            view.security.replace_content(Some(content));
                        }
                    }
                    Err(reason) => view.security_set_notice(
                        Tone::Danger,
                        format!("{}: {reason}", view.security_strings().vault_failed),
                        cx,
                    ),
                }
                view.security_job_idle(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Puts the vault back to what it was, against the host book that is still
    /// on disk - the undo of a change whose host file could not be written.
    fn security_rollback(&mut self, previous: VaultContent, cx: &mut Context<Self>) {
        let store = VaultStore::at(self.store.root());
        let secrets = self.secrets.clone();
        let local_secret = self.security.local_unseal_secret.clone();
        let records = records_for_vault_mirror(&previous, &previous, &self.book.records());
        self.security.busy = true;
        let work = cx.background_executor().spawn(async move {
            store
                .save_records(
                    &previous,
                    &records,
                    &vault_unseal_sources_with_local(
                        &store,
                        secrets.as_ref(),
                        local_secret.as_ref(),
                    ),
                    KdfParams::default(),
                    secrets.as_ref(),
                )
                .map(|()| previous)
        });
        cx.spawn(async move |this, cx| {
            let restored = work.await;
            let _ = this.update(cx, |view, cx| {
                view.security.busy = false;
                match restored {
                    Ok(content) => {
                        if !view.security.lock.locked {
                            view.security.replace_content(Some(content));
                        }
                    }
                    Err(reason) => view.security_set_notice(
                        Tone::Danger,
                        format!("{}: {reason}", view.security_strings().vault_failed),
                        cx,
                    ),
                }
                view.security_job_idle(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens this machine's vault at start-up, so a connection that needs it
    /// does not wait for the settings page to be visited first. A machine with
    /// no vault yet stays without one until the first record creates it.
    ///
    /// A device whose lock is engaged does not keep what it opened: the vault
    /// starts locked and one verification opens it (R3, ADR-4), so the open
    /// here only checks the file is readable and marks the lock.
    pub(super) fn vault_warm(&mut self, cx: &mut Context<Self>) {
        if self.security.content.is_some() || self.security.warming {
            return;
        }
        if self.hub_vault.borrow().initialized {
            self.apply_hub_vault_synced(cx);
            return;
        }
        if self.security.lock.engaged() {
            self.security.lock.locked = true;
            self.publish_hub_vault_locked(cx);
            cx.notify();
            return;
        }
        self.vault_open_quietly(cx);
    }

    /// Opens the vault file in the background and keeps what it held, without
    /// touching the lock: the start-up open of a device without the lock, the
    /// second half of an unlock, and the re-read after a sync applied a vault.
    pub(super) fn vault_open_quietly(&mut self, cx: &mut Context<Self>) {
        if self.security.lock.locked {
            return;
        }
        self.security.vault_epoch = self.security.vault_epoch.wrapping_add(1);
        let epoch = self.security.vault_epoch;
        self.security.warming = true;
        let store = VaultStore::at(self.store.root());
        let secrets = self.secrets.clone();
        let unseal = self.vault_local_unseal_source();
        let work = cx.background_executor().spawn(async move {
            match store.open(&unseal, secrets.as_ref()) {
                Ok(content) => Ok(Some(content)),
                Err(VaultStoreError::Missing { .. }) => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        });
        cx.spawn(async move |this, cx| {
            let opened = work.await;
            let _ = this.update(cx, |view, cx| {
                view.vault_open_quietly_finished(epoch, opened, cx);
            });
        })
        .detach();
    }

    fn vault_open_quietly_finished(
        &mut self,
        epoch: u64,
        opened: Result<Option<VaultContent>, String>,
        cx: &mut Context<Self>,
    ) {
        if self.security.vault_epoch != epoch || self.security.lock.locked {
            return;
        }
        #[cfg(test)]
        if self.security.hold_open {
            self.security.held_open = Some((epoch, opened));
            cx.notify();
            return;
        }
        self.security.warming = false;
        if opened.is_ok() {
            self.security.open_problem = None;
        }
        match opened {
            Ok(Some(content)) => {
                let first_live_key = content
                    .keys()
                    .filter(|record| record.meta().is_live())
                    .min_by(|a, b| a.meta().name().cmp(b.meta().name()))
                    .map(|record| record.meta().id());
                // Re-reading what a sync or an import wrote touches no old
                // `host-<uuid>` entry (R4): those go with the host's own
                // deletion, untick, form save or use-time migration.
                self.security.replace_content(Some(content));
                self.publish_hub_vault_state(cx);
                if let Some(first) = first_live_key
                    && let Some(draft) = self.hosts.draft_mut()
                    && draft.auth() == shellune_core::AuthMethodKind::ManagedKey
                    && draft.managed_key_id().is_none()
                {
                    draft.set_managed_key(Some(first));
                }
                // An unlock's follow-up steps waited for exactly this
                // file; they continue now that the vault is open, unless an
                // active verification prompt has not yet been answered.
                if !self.security.lock.verifying {
                    let waiting = std::mem::take(&mut self.security.lock.pending);
                    if !waiting.is_empty() {
                        self.security_resume(waiting, cx);
                    }
                }
            }
            Ok(None) => {
                // No vault exists: the steps that needed one simply
                // find nothing, once no verification prompt is still open.
                if !self.security.lock.verifying {
                    let waiting = std::mem::take(&mut self.security.lock.pending);
                    if !waiting.is_empty() {
                        self.security_resume(waiting, cx);
                    }
                }
            }
            Err(reason) => {
                // A vault that cannot be opened answers no request;
                // what waited for it dies with the reason shown.
                if self.security.lock.verifying {
                    self.security.verify_epoch = self.security.verify_epoch.wrapping_add(1);
                    self.security.lock.verifying = false;
                    #[cfg(test)]
                    {
                        self.security.held_verify = None;
                    }
                }
                self.security_abort_pending(&reason, cx);
                self.security.open_problem = Some(reason);
            }
        }
        // Host passwords, AI keys, external MCP client secrets, and local host-trust entries
        // queued while the vault was closed/locked are flushed now that it is open (R3, R7).
        self.host_secrets_flush(cx);
        self.ai_secrets_flush(cx);
        self.mcp_client_secrets_flush(cx);
        self.ext_mcp_on_vault_unlocked(cx);
        self.security_reconcile_trust(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // The lock of this device (R3, R4, ADR-4)
    // -----------------------------------------------------------------------

    /// Whether the vault of this device is locked: no secret is in memory, new
    /// secret reads and managed-key sign-ins are refused until it is unlocked.
    pub(crate) fn vault_locked(&self) -> bool {
        self.security.lock.locked
    }

    /// Re-reads the vault file into memory, dropping the copy the window held:
    /// what a sync (or any other writer outside this window) saved is what the
    /// connections and the pages see from now on. A locked device stays
    /// locked; only the file changed, not the memory.
    pub(super) fn vault_reread(&mut self, cx: &mut Context<Self>) {
        if self.security.lock.locked {
            return;
        }
        self.security.replace_content(None);
        self.vault_open_quietly(cx);
    }

    /// Publishes Vault locked state to [`AppHub`] and broadcasts to sibling windows (R5).
    pub(super) fn publish_hub_vault_locked(&self, cx: &mut Context<Self>) {
        if self.applying_hub_broadcast {
            return;
        }
        self.hub_vault.borrow_mut().mark_locked();
        self.broadcast_hub(crate::app::hub::HubBroadcast::VaultLocked, cx);
    }

    /// Publishes current Vault lock policy and unlocked content to [`AppHub`] and sibling windows (R5).
    pub(super) fn publish_hub_vault_state(&self, cx: &mut Context<Self>) {
        if self.applying_hub_broadcast {
            return;
        }
        self.hub_vault.borrow_mut().publish(
            self.security.lock.locked,
            self.security.lock.settings.policy,
            self.security.lock.settings.biometric_unlock == Some(true),
            self.security.lock.settings.idle_lock_minutes,
            self.security.lock.local_master_configured,
            self.security.content.clone(),
            self.security.local_unseal_secret.clone(),
        );
        self.broadcast_hub(crate::app::hub::HubBroadcast::VaultSynced, cx);
    }

    /// Applies a Vault lock broadcast received from a sibling window without re-broadcasting (R5).
    pub(super) fn apply_hub_vault_locked(&mut self, cx: &mut Context<Self>) {
        let cancel_reason = self.security_strings().lock_cancelled.to_owned();
        self.security.vault_epoch = self.security.vault_epoch.wrapping_add(1);
        self.security.verify_epoch = self.security.verify_epoch.wrapping_add(1);
        self.security.warming = false;
        self.security.lock.verifying = false;
        if !self.security.lock.pending.is_empty() {
            self.security_abort_pending(&cancel_reason, cx);
        }
        self.security.local_unseal_secret = None;
        self.secrets.clear_cache();
        self.security.lock.locked = true;
        self.security.lock.idle_deadline = None;
        self.security.lock.idle_generation += 1;
        self.security.operation_granted = false;
        self.security.replace_content(None);
        self.security.detail = None;
        self.security.cursor = None;
        self.security.notice = None;
        if self.security.dialog.is_some() {
            self.field_focus_pending = None;
            self.dismiss_security_dialog(cx);
        }
        cx.notify();
    }

    /// Applies a Vault unlock/content/settings broadcast received from a sibling window (R5).
    pub(super) fn apply_hub_vault_synced(&mut self, cx: &mut Context<Self>) {
        let (locked, policy, biometric, idle_lock_minutes, has_local_master, content, unseal) = {
            let state = self.hub_vault.borrow();
            if !state.initialized {
                return;
            }
            (
                state.locked,
                state.policy,
                state.biometric,
                state.idle_lock_minutes,
                state.has_local_master,
                state.content.clone(),
                state.local_unseal_secret.clone(),
            )
        };
        if let Some(policy) = policy {
            self.security.lock.settings.policy = policy;
        }
        if let Some(biometric) = biometric {
            self.security.lock.settings.biometric_unlock = Some(biometric);
        }
        if let Some(minutes) = idle_lock_minutes {
            self.security.lock.settings.idle_lock_minutes = minutes;
        }
        if let Some(has_master) = has_local_master {
            self.security.lock.local_master_configured = has_master;
        }
        if locked {
            self.apply_hub_vault_locked(cx);
        } else {
            self.security.lock.locked = false;
            self.security.replace_content(content);
            self.security.local_unseal_secret = unseal;
            self.security_touch(cx);
            cx.notify();
        }
    }

    /// Locks the vault now: the opened content leaves memory and the next
    /// secret read waits for one verification. Established sessions keep what
    /// they already have - a lock governs what may be read from now on, and
    /// never tears a live connection down (R3).
    pub(super) fn security_lock_now(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.security.held_verify = None;
            self.security.held_open = None;
        }
        self.apply_hub_vault_locked(cx);
        self.security_set_notice(
            Tone::Neutral,
            self.security_strings().lock_state_locked.to_owned(),
            cx,
        );
        self.publish_hub_vault_locked(cx);
    }

    /// Fails every queued connection step waiting on a verification or vault open.
    fn security_abort_pending(&mut self, reason: &str, cx: &mut Context<Self>) {
        let aborted = std::mem::take(&mut self.security.lock.pending);
        for step in aborted {
            match step {
                SecurityPending::ResumeChain { session, host, .. } => {
                    self.abort_chain_after_verify(session, host, reason);
                }
                SecurityPending::ReviewIdentity(review) => {
                    self.identity_review_error(&review, reason, cx);
                }
                SecurityPending::Desktop(session) | SecurityPending::Telnet(session) => {
                    self.security_fail_desktop(session, reason.to_owned());
                }
                // The session is live and stays usable; only its script does not run.
                SecurityPending::LoginScript(session) => {
                    self.skip_login_script_for(session, cx);
                }
                SecurityPending::LoginSecret { session, step, .. } => {
                    self.refuse_login_secret(session, step, cx);
                }
                SecurityPending::HostSecrets => {
                    self.host_form_save_failed(reason);
                }
                SecurityPending::AiSecrets => {
                    self.ai_provider_form_save_failed(reason, cx);
                }
                SecurityPending::McpClientSecrets => {
                    self.ext_mcp_form_save_failed(reason, cx);
                }
                _ => {}
            }
        }
    }

    /// Marks `session` failed due to a vault verification cancellation/failure and
    /// stores the human-readable reason so `failure_notice` renders it in-place.
    pub(crate) fn security_fail_desktop(
        &mut self,
        session: shellune_core::SessionId,
        reason: String,
    ) {
        self.forget_session_desktop_secret(session);
        if self.workspace.session(session).is_none() {
            return;
        }
        self.security
            .session_verify_failures
            .insert(session, reason.clone());
        self.workspace.session_failed(
            session,
            shellune_core::SessionFailure::ConnectionFailed { reason },
        );
    }

    /// Clears any recorded verification failure reason for `session` when starting anew.
    pub(crate) fn security_clear_session_failure(&mut self, session: shellune_core::SessionId) {
        self.security.session_verify_failures.remove(&session);
    }

    /// Returns the in-place vault verification failure reason recorded for `session`, if any.
    pub(crate) fn security_session_failure_reason(
        &self,
        session: shellune_core::SessionId,
    ) -> Option<&str> {
        self.security
            .session_verify_failures
            .get(&session)
            .map(String::as_str)
    }

    /// Notes a sensitive use and schedules the idle lock from now (R3). A
    /// system sleep counts: the deadline is wall clock, so a machine that
    /// slept past it locks the moment it is back.
    pub(super) fn security_touch(&mut self, cx: &mut Context<Self>) {
        let lock = &mut self.security.lock;
        if !lock.engaged() || lock.settings.policy.is_disabled() {
            lock.idle_deadline = None;
            return;
        }
        let wait = lock.idle_lock();
        lock.idle_deadline = Some(SystemTime::now() + wait);
        lock.idle_generation += 1;
        let generation = lock.idle_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |view, cx| {
                let lock = &mut view.security.lock;
                if lock.idle_generation != generation {
                    return;
                }
                lock.idle_deadline = None;
                if !lock.locked {
                    // A timer that still owns the generation is the idle time
                    // passing without a sensitive use: a system sleep holds
                    // the executor's timers and releases them on wake, so the
                    // lock lands then too (R3).
                    view.security_lock_now(cx);
                }
            });
        })
        .detach();
    }

    /// Shows the password of one record, behind the gate the lock asks for
    /// (R3): the "every sensitive operation" policy verifies afresh each time,
    /// and a locked vault unlocks first.
    fn security_reveal(&mut self, credential: CredentialId, cx: &mut Context<Self>) {
        if self.workspace.destination() == super::Destination::Settings {
            self.settings_note_keys_item();
        }
        if self.security_begin(vec![SecurityPending::Reveal(credential)], cx) {
            return;
        }
        self.security_show_password(credential, cx);
        cx.notify();
    }

    /// Shows the password of one record on its detail card, and hides it again
    /// by itself after [`REVEAL_HIDE_AFTER`] - a password left on screen is one
    /// a passer-by reads. A later reveal, a hide or a move owns the state from
    /// then on: the timer only hides the reveal it was started for.
    fn security_show_password(&mut self, credential: CredentialId, cx: &mut Context<Self>) {
        self.security.revealed = true;
        self.security.detail = Some(SecurityRecord::Credential(credential));
        self.security.reveal_generation = self.security.reveal_generation.wrapping_add(1);
        let generation = self.security.reveal_generation;
        self.security_touch(cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REVEAL_HIDE_AFTER).await;
            let _ = this.update(cx, |view, cx| {
                if view.security.reveal_generation == generation && view.security.revealed {
                    view.security.revealed = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Puts one password on the clipboard and clears it again after
    /// [`CLIPBOARD_CLEAR_AFTER`], when the clipboard still holds exactly that
    /// password - so a clipboard manager or a paste a minute later does not
    /// find it, and nothing the user copied since is touched.
    fn security_password_to_clipboard(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
        self.security.clipboard_generation = self.security.clipboard_generation.wrapping_add(1);
        let generation = self.security.clipboard_generation;
        let copied = SecretString::new(text);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CLIPBOARD_CLEAR_AFTER).await;
            let _ = this.update(cx, |view, cx| {
                if view.security.clipboard_generation != generation {
                    return;
                }
                let still_ours = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .is_some_and(|now| now == copied.expose());
                if still_ours {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
                }
            });
        })
        .detach();
        // One line, so the toast is no taller than any other copy toast: a stack of
        // them must not grow over the controls of a short window.
        let strings = self.security_strings();
        let title = copy::fill(
            strings.password_copied_clears,
            &[("seconds", &CLIPBOARD_CLEAR_AFTER.as_secs().to_string())],
        );
        self.toast(Tone::Positive, title, None, cx);
    }

    /// Copies the password of one record without drawing it, behind the same
    /// gate as showing it (R3).
    fn security_copy_password(&mut self, credential: CredentialId, cx: &mut Context<Self>) {
        if self.security_begin(vec![SecurityPending::Copy(credential)], cx) {
            return;
        }
        if let Some(text) = self
            .security
            .content
            .as_ref()
            .and_then(|vault| vault.credential(credential))
            .and_then(|record| record.secret())
            .map(|secret| secret.expose().to_owned())
        {
            self.security_password_to_clipboard(text, cx);
        }
        self.security_touch(cx);
    }

    /// Runs `steps` behind the gate the lock asks for, or right away when it
    /// asks for nothing. Returns whether the steps wait for a verification
    /// (the caller does nothing more in that case: the queue continues on its
    /// own, or dies with the prompt).
    ///
    /// - the lock off: nothing is asked, the steps run at once - nobody is
    ///   forced to set a password for daily local use (R3);
    /// - the vault locked: one verification opens it and the steps follow;
    /// - every sensitive operation: one fresh verification per request, and a
    ///   success is never carried to the next one (R3).
    pub(super) fn security_begin(
        &mut self,
        steps: Vec<SecurityPending>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.security_begin_when(false, steps, cx)
    }

    /// [`Self::security_begin`] for the operations that verify anew in both
    /// modes - a private key export, resetting the biometric protection (R3).
    pub(super) fn security_begin_always(
        &mut self,
        steps: Vec<SecurityPending>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.security_begin_when(true, steps, cx)
    }

    /// The one gate both entry points share.
    fn security_begin_when(
        &mut self,
        always: bool,
        steps: Vec<SecurityPending>,
        cx: &mut Context<Self>,
    ) -> bool {
        let lock = &self.security.lock;
        let requires_verify =
            lock.locked || (lock.engaged() && (lock.verifies_every_operation() || always));
        if requires_verify {
            if self.security_gate_busy() {
                // One prompt (or already-verified warming queue) at a time; a
                // second request while the gate is occupied is refused rather
                // than overwriting or queueing behind a prompt the user may cancel.
                let strings = self.security_strings();
                self.security_set_notice(Tone::Warning, strings.lock_busy.to_owned(), cx);
                return true;
            }
            let mut queue = Vec::with_capacity(steps.len() + 1);
            if lock.locked {
                queue.push(SecurityPending::Unlock);
            }
            queue.extend(steps);
            self.security.lock.pending = queue;
            self.security_verify(cx);
            return true;
        }
        if !lock.locked && self.security.content.is_none() && self.security.warming {
            self.security.lock.pending.extend(steps);
            cx.notify();
            return true;
        }
        false
    }

    /// Returns the local unseal source currently active on this device: the
    /// in-memory secret unsealed via local master passphrase or macOS biometry,
    /// falling back to the OS keyring's `LocalMachine` entry (R4).
    pub(super) fn vault_local_unseal_source(&self) -> UnsealSource {
        match &self.security.local_unseal_secret {
            Some(secret) => UnsealSource::LocalSecret(secret.clone()),
            None => UnsealSource::LocalMachine,
        }
    }

    /// Whether macOS `BiometryProtectedEntry` (`kSecAccessControlBiometryCurrentSet`)
    /// is active for this device's vault unseal key (R4).
    #[cfg(target_os = "macos")]
    fn macos_biometry_entry_active(&self) -> bool {
        !cfg!(test)
            && !self.security.lock.local_master_configured
            && self.security.lock.settings.biometric_unlock == Some(true)
            && self
                .security
                .lock
                .authenticator
                .capability()
                .can_verify_user()
    }

    /// Asks the system to verify the user once (or opens the local master passphrase
    /// prompt when a device-local master passphrase is configured) (R4).
    fn security_verify(&mut self, cx: &mut Context<Self>) {
        self.security.verify_epoch = self.security.verify_epoch.wrapping_add(1);
        let epoch = self.security.verify_epoch;
        self.security.lock.verifying = true;
        if self.security.lock.local_master_configured {
            let passphrase = self.security_secret_field(cx);
            self.field_focus_pending = Some(passphrase.read(cx).focus_handle().clone());
            if let Some(prev) = self.security.dialog.take() {
                prev.zeroize_sensitive_inputs(cx);
            }
            self.security.dialog = Some(SecurityDialog::UnlockLocalMaster {
                passphrase,
                refusal: None,
            });
            cx.notify();
            return;
        }
        #[cfg(target_os = "macos")]
        if self.macos_biometry_entry_active() {
            let authenticator = self.security.lock.authenticator.clone();
            let reason = self.security_strings().lock_unlock.to_owned();
            let secrets = self.secrets.clone();
            let background = cx.background_executor().clone();
            cx.spawn(async move |this, cx| {
                let outcome = background
                    .spawn(async move {
                        let entry = BiometryProtectedEntry::vault_local_unseal();
                        match entry.load() {
                            Ok(Some(secret)) => Ok(Some(secret)),
                            Ok(None) => {
                                // Entry not yet migrated: verify with LocalAuthentication first,
                                // then migrate any existing plain keychain unseal key into the
                                // biometry-protected keychain item.
                                authenticator.verify(&VerificationPrompt::new(reason))?;
                                if let Ok(Some(secret)) =
                                    secrets.load_app(AppSecret::VaultLocalUnseal)
                                {
                                    if entry.save(&secret).is_ok() {
                                        let _ = secrets.forget_app(AppSecret::VaultLocalUnseal);
                                    }
                                    Ok(Some(secret))
                                } else {
                                    Ok(None)
                                }
                            }
                            Err(error) => Err(error),
                        }
                    })
                    .await;
                let _ = this.update(cx, |view, cx| match outcome {
                    Ok(secret) => {
                        if view.security.verify_epoch != epoch || !view.security.lock.verifying {
                            return;
                        }
                        if let Some(secret) = secret {
                            view.security.local_unseal_secret = Some(secret);
                        }
                        view.security_verify_finished(epoch, Ok(()), cx);
                    }
                    Err(error) => {
                        view.security_verify_finished(epoch, Err(error), cx);
                    }
                });
            })
            .detach();
            cx.notify();
            return;
        }
        let authenticator = self.security.lock.authenticator.clone();
        let reason = self.security_strings().lock_unlock.to_owned();
        let window_handle = self
            .window_handle
            .or(self.own_window)
            .or_else(|| cx.active_window());
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let parent_window = window_handle
                .and_then(|handle| {
                    cx.update_window(handle, |_, window, _| security_parent_hwnd(window))
                        .ok()
                })
                .flatten();
            let mut prompt = VerificationPrompt::new(reason);
            if let Some(hwnd) = parent_window {
                prompt = prompt.with_parent_window(hwnd);
            }
            let answer = background
                .spawn(async move { authenticator.verify(&prompt) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.security_verify_finished(epoch, answer, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Takes in the system's answer to the one verification in flight. A pass
    /// runs what waited; anything else keeps the vault exactly as it was - a
    /// cancellation, a mismatch or a busy system is never a pass (R3, R4).
    fn security_verify_finished(
        &mut self,
        epoch: u64,
        answer: Result<(), BiometricError>,
        cx: &mut Context<Self>,
    ) {
        if self.security.verify_epoch != epoch || !self.security.lock.verifying {
            return;
        }
        #[cfg(test)]
        if self.security.hold_verify {
            self.security.held_verify = Some((epoch, answer));
            cx.notify();
            return;
        }
        self.security.lock.verifying = false;
        let strings = self.security_strings();
        match answer {
            Ok(()) => {
                let queue = std::mem::take(&mut self.security.lock.pending);
                self.security_resume(queue, cx);
            }
            Err(error) => {
                let reason = if error.is_enrollment_changed() {
                    // The biometric set changed, so this device's protection
                    // no longer holds: biometric unlocking is turned off here
                    // until the user re-enables it with a fresh verification
                    // (R4), and the vault stays as it was.
                    self.security_set_biometric(false, cx);
                    strings.lock_enrollment_changed.to_owned()
                } else if error.is_cancelled() {
                    strings.lock_cancelled.to_owned()
                } else {
                    match &error {
                        BiometricError::Busy { .. } => strings.lock_busy.to_owned(),
                        _ => format!("{} {}", strings.lock_failed, error),
                    }
                };
                self.security_set_notice(Tone::Warning, reason.clone(), cx);
                self.security_abort_pending(&reason, cx);
            }
        }
        cx.notify();
    }

    /// Writes the biometric switch of this device to its own file and this
    /// window's state. Nothing here asks the system anything: the callers
    /// either just verified, or are turning a dead setting off.
    fn security_set_biometric(&mut self, on: bool, cx: &mut Context<Self>) {
        // On macOS, when disabling biometric lock, restore the local unseal secret back
        // into the plain OS keychain BEFORE deleting `BiometryProtectedEntry` or saving
        // `biometric_unlock = Some(false)` so a keychain write failure can never destroy
        // the sole persisted copy of the local Vault unseal key (R4).
        #[cfg(target_os = "macos")]
        let mut macos_restored_plain = false;
        #[cfg(target_os = "macos")]
        if !on
            && !cfg!(test)
            && !self.security.lock.local_master_configured
            && let Some(secret) = self.security.local_unseal_secret.clone()
        {
            if let Err(error) = self.secrets.save_app(AppSecret::VaultLocalUnseal, &secret) {
                self.security_set_notice(
                    Tone::Danger,
                    format!("{}: {error}", self.security_strings().vault_failed),
                    cx,
                );
                cx.notify();
                return;
            }
            macos_restored_plain = true;
        }
        self.security.lock.settings.biometric_unlock = Some(on);
        let store = SecurityStore::at(self.store.root());
        if let Err(error) = store.save(&self.security.lock.settings) {
            self.security_set_notice(
                Tone::Danger,
                format!("{}: {error}", self.security_strings().vault_failed),
                cx,
            );
            return;
        }
        self.security.lock.problem = None;
        #[cfg(target_os = "macos")]
        if !cfg!(test) && !self.security.lock.local_master_configured {
            let entry = BiometryProtectedEntry::vault_local_unseal();
            if on {
                if let Some(secret) = self.security.local_unseal_secret.clone().or_else(|| {
                    self.secrets
                        .load_app(AppSecret::VaultLocalUnseal)
                        .ok()
                        .flatten()
                }) && entry.save(&secret).is_ok()
                {
                    let _ = self.secrets.forget_app(AppSecret::VaultLocalUnseal);
                    self.security.local_unseal_secret = Some(secret);
                }
            } else {
                let plain_present = macos_restored_plain
                    || self
                        .secrets
                        .load_app(AppSecret::VaultLocalUnseal)
                        .ok()
                        .flatten()
                        .is_some();
                if plain_present || !VaultStore::at(self.store.root()).exists() {
                    let _ = entry.delete();
                    self.security.local_unseal_secret = None;
                }
            }
        }
        if !on && !self.security.lock.locked {
            // Turning the protection off while the vault is open leaves it
            // open the plain way - the machine's own unseal secret is the
            // whole protection now, and every function stays available (R3).
            // A locked vault is not opened by this: the one path here that
            // reaches a locked vault is an enrollment change, and that vault
            // waits for a fresh verification (re-enabling, behind the switch)
            // rather than falling back on silence (R4).
            if self.security.content.is_none() && !self.security.warming {
                self.vault_open_quietly(cx);
            }
        }
        self.publish_hub_vault_state(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Cross-platform local master passphrase lock (R4)
    // -----------------------------------------------------------------------

    /// Opens the dialog to set up a device-local Argon2id master passphrase.
    ///
    /// Gated behind [`Self::security_begin_always`] so a locked or biometric-protected
    /// Vault must be unlocked & freshly verified first (preventing biometric lock bypass
    /// and ensuring macOS `BiometryProtectedEntry` loads the existing `local_unseal_secret`) (R4).
    pub(crate) fn security_open_setup_local_master(&mut self, cx: &mut Context<Self>) {
        if self.security.busy() || self.security.dialog.is_some() {
            return;
        }
        if !self.security.operation_granted
            && self.security_begin_always(vec![SecurityPending::SetupLocalMaster], cx)
        {
            return;
        }
        self.security.operation_granted = false;
        if self.security.lock.locked {
            return;
        }
        let passphrase = self.security_secret_field(cx);
        let confirm = self.security_secret_field(cx);
        TextField::wire_tab_ring(&[passphrase.clone(), confirm.clone()], cx);
        self.field_focus_pending = Some(passphrase.read(cx).focus_handle().clone());
        self.security.dialog = Some(SecurityDialog::SetupLocalMaster {
            passphrase,
            confirm,
            refusal: None,
        });
        cx.notify();
    }

    /// Opens the dialog to change the device-local master passphrase.
    pub(crate) fn security_open_change_local_master(&mut self, cx: &mut Context<Self>) {
        if self.security.busy() || self.security.dialog.is_some() {
            return;
        }
        let current = self.security_secret_field(cx);
        let next = self.security_secret_field(cx);
        let confirm = self.security_secret_field(cx);
        TextField::wire_tab_ring(&[current.clone(), next.clone(), confirm.clone()], cx);
        self.field_focus_pending = Some(current.read(cx).focus_handle().clone());
        self.security.dialog = Some(SecurityDialog::ChangeLocalMaster {
            current,
            next,
            confirm,
            refusal: None,
        });
        cx.notify();
    }

    /// Opens the dialog to disable the device-local master passphrase (migrating back to OS keyring).
    pub(crate) fn security_open_disable_local_master(&mut self, cx: &mut Context<Self>) {
        if self.security.busy() || self.security.dialog.is_some() {
            return;
        }
        let current = self.security_secret_field(cx);
        self.field_focus_pending = Some(current.read(cx).focus_handle().clone());
        self.security.dialog = Some(SecurityDialog::DisableLocalMaster {
            current,
            refusal: None,
        });
        cx.notify();
    }

    /// Opens the explicit two-step reset dialog for a forgotten local master passphrase.
    pub(crate) fn security_open_reset_local_master(&mut self, cx: &mut Context<Self>) {
        if self.security.busy() || self.security.dialog.is_some() {
            return;
        }
        self.security.dialog = Some(SecurityDialog::ResetLocalMaster {
            confirmed: false,
            refusal: None,
        });
        cx.notify();
    }

    pub(crate) fn security_submit_setup_local_master(
        &mut self,
        passphrase: String,
        confirm: String,
        cx: &mut Context<Self>,
    ) {
        let strings = self.security_strings();
        if self.security.lock.locked {
            if let Some(slot) = self.security_refusal_slot() {
                *slot = Some(strings.lock_state_locked.to_owned());
            }
            cx.notify();
            return;
        }
        if passphrase.trim().is_empty() {
            if let Some(slot) = self.security_refusal_slot() {
                *slot = Some(strings.master_passphrase_required.to_owned());
            }
            cx.notify();
            return;
        }
        if passphrase != confirm {
            if let Some(slot) = self.security_refusal_slot() {
                *slot = Some(strings.master_mismatch.to_owned());
            }
            cx.notify();
            return;
        }
        let root = self.store.root().to_path_buf();
        let secrets = self.secrets.clone();
        let existing_local = self.security.local_unseal_secret.clone();
        let secret_pass = SecretString::new(passphrase);
        let kdf = if cfg!(test) {
            KdfParams::new(8 * 1024, 1, 1).unwrap_or_else(default_local_master_kdf)
        } else {
            default_local_master_kdf()
        };
        self.security.busy = true;
        let work = cx.background_executor().spawn(async move {
            let store = LocalMasterStore::at(&root);
            if let Some(local) = existing_local {
                store.seal_local_secret(&local, &secret_pass, kdf)?;
                let _ = secrets.forget_app(AppSecret::VaultLocalUnseal);
                Ok(local)
            } else {
                store.enable(&secret_pass, kdf, secrets.as_ref())
            }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |view, cx| {
                view.security.busy = false;
                match result {
                    Ok(local_secret) => {
                        if !view.security.lock.locked {
                            view.security.local_unseal_secret = Some(local_secret);
                        }
                        view.security.lock.local_master_configured = true;
                        if view.security.lock.settings.policy.is_disabled() {
                            view.security.lock.settings.policy = LockPolicy::UnlockVault;
                            view.security_save_lock_settings(cx);
                        }
                        if let Some(dialog) = view.security.dialog.take() {
                            dialog.zeroize_sensitive_inputs(cx);
                        }
                        view.security_touch(cx);
                        view.publish_hub_vault_state(cx);
                        view.security_set_notice(
                            Tone::Positive,
                            view.security_strings().master_enabled_done.to_owned(),
                            cx,
                        );
                    }
                    Err(error) => {
                        if let Some(slot) = view.security_refusal_slot() {
                            *slot = Some(error.to_string());
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn security_submit_unlock_local_master(
        &mut self,
        passphrase: String,
        cx: &mut Context<Self>,
    ) {
        let strings = self.security_strings();
        if passphrase.trim().is_empty() {
            if let Some(slot) = self.security_refusal_slot() {
                *slot = Some(strings.master_passphrase_required.to_owned());
            }
            cx.notify();
            return;
        }
        let root = self.store.root().to_path_buf();
        let epoch = self.security.verify_epoch;
        let secret_pass = SecretString::new(passphrase);
        self.security.busy = true;
        let work = cx
            .background_executor()
            .spawn(async move { LocalMasterStore::at(&root).unseal_local_secret(&secret_pass) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |view, cx| {
                view.security.busy = false;
                match result {
                    Ok(local_secret) => {
                        if view.security.verify_epoch == epoch && view.security.lock.verifying {
                            view.security.local_unseal_secret = Some(local_secret);
                        }
                        if let Some(dialog) = view.security.dialog.take() {
                            dialog.zeroize_sensitive_inputs(cx);
                        }
                        view.security_verify_finished(epoch, Ok(()), cx);
                    }
                    Err(VaultStoreError::Sealed) => {
                        let msg = view.security_strings().master_wrong.to_owned();
                        if let Some(SecurityDialog::UnlockLocalMaster {
                            passphrase,
                            refusal,
                        }) = view.security.dialog.as_mut()
                        {
                            let field = passphrase.clone();
                            *refusal = Some(msg);
                            field.update(cx, |f, cx| f.zeroize_and_clear(cx));
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        if let Some(slot) = view.security_refusal_slot() {
                            *slot = Some(error.to_string());
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn security_submit_change_local_master(
        &mut self,
        current: String,
        next: String,
        confirm: String,
        cx: &mut Context<Self>,
    ) {
        let strings = self.security_strings();
        if current.trim().is_empty() || next.trim().is_empty() {
            if let Some(slot) = self.security_refusal_slot() {
                *slot = Some(strings.master_passphrase_required.to_owned());
            }
            cx.notify();
            return;
        }
        if next != confirm {
            if let Some(slot) = self.security_refusal_slot() {
                *slot = Some(strings.master_mismatch.to_owned());
            }
            cx.notify();
            return;
        }
        let root = self.store.root().to_path_buf();
        let current_pass = SecretString::new(current);
        let next_pass = SecretString::new(next);
        let kdf = if cfg!(test) {
            KdfParams::new(8 * 1024, 1, 1).unwrap_or_else(default_local_master_kdf)
        } else {
            default_local_master_kdf()
        };
        self.security.busy = true;
        let work = cx.background_executor().spawn(async move {
            LocalMasterStore::at(&root).change_passphrase(&current_pass, &next_pass, kdf)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |view, cx| {
                view.security.busy = false;
                match result {
                    Ok(local_secret) => {
                        if !view.security.lock.locked {
                            view.security.local_unseal_secret = Some(local_secret);
                        }
                        if let Some(dialog) = view.security.dialog.take() {
                            dialog.zeroize_sensitive_inputs(cx);
                        }
                        view.publish_hub_vault_state(cx);
                        view.security_set_notice(
                            Tone::Positive,
                            view.security_strings().master_changed_done.to_owned(),
                            cx,
                        );
                    }
                    Err(VaultStoreError::Sealed) => {
                        let msg = view.security_strings().master_wrong.to_owned();
                        if let Some(slot) = view.security_refusal_slot() {
                            *slot = Some(msg);
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        if let Some(slot) = view.security_refusal_slot() {
                            *slot = Some(error.to_string());
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn security_submit_disable_local_master(
        &mut self,
        current: String,
        cx: &mut Context<Self>,
    ) {
        let strings = self.security_strings();
        if current.trim().is_empty() {
            if let Some(slot) = self.security_refusal_slot() {
                *slot = Some(strings.master_passphrase_required.to_owned());
            }
            cx.notify();
            return;
        }
        let root = self.store.root().to_path_buf();
        let secrets = self.secrets.clone();
        let current_pass = SecretString::new(current);
        self.security.busy = true;
        let work = cx.background_executor().spawn(async move {
            LocalMasterStore::at(&root).disable(&current_pass, secrets.as_ref())
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |view, cx| {
                view.security.busy = false;
                match result {
                    Ok(()) => {
                        view.security.lock.local_master_configured = false;
                        view.security.local_unseal_secret = None;
                        if let Some(dialog) = view.security.dialog.take() {
                            dialog.zeroize_sensitive_inputs(cx);
                        }
                        if view.security.lock.locked && !view.security.lock.engaged() {
                            view.security.lock.locked = false;
                            view.vault_open_quietly(cx);
                        }
                        view.publish_hub_vault_state(cx);
                        view.security_set_notice(
                            Tone::Positive,
                            view.security_strings().master_disabled_done.to_owned(),
                            cx,
                        );
                    }
                    Err(VaultStoreError::Sealed) => {
                        let msg = view.security_strings().master_wrong.to_owned();
                        if let Some(slot) = view.security_refusal_slot() {
                            *slot = Some(msg);
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        if let Some(slot) = view.security_refusal_slot() {
                            *slot = Some(error.to_string());
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn security_submit_reset_local_master(
        &mut self,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        if !confirmed {
            let msg = self.security_strings().master_reset_confirm.to_owned();
            if let Some(slot) = self.security_refusal_slot() {
                *slot = Some(msg);
            }
            cx.notify();
            return;
        }
        let root = self.store.root().to_path_buf();
        let secrets = self.secrets.clone();
        self.security.busy = true;
        let work = cx.background_executor().spawn(async move {
            let master = LocalMasterStore::at(&root);
            master.remove_file().map_err(|e| e.to_string())?;
            let vault_path = VaultStore::at(&root).path();
            if vault_path.exists() {
                let _ = std::fs::remove_file(&vault_path);
            }
            let _ = secrets.forget_app(AppSecret::VaultLocalUnseal);
            Ok::<(), String>(())
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |view, cx| {
                view.security.busy = false;
                match result {
                    Ok(()) => {
                        view.security.lock.local_master_configured = false;
                        view.security.lock.locked = false;
                        view.security.lock.verifying = false;
                        view.security.local_unseal_secret = None;
                        view.security.replace_content(None);
                        view.security.open_problem = None;
                        if let Some(dialog) = view.security.dialog.take() {
                            dialog.zeroize_sensitive_inputs(cx);
                        }
                        view.publish_hub_vault_state(cx);
                        view.security_set_notice(
                            Tone::Positive,
                            view.security_strings().master_reset_done.to_owned(),
                            cx,
                        );
                    }
                    Err(reason) => {
                        if let Some(slot) = view.security_refusal_slot() {
                            *slot = Some(reason);
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Saves the lock choices of this device after a page edit. The policy
    /// itself never prompts: it is a choice about this machine, not a secret.
    pub(super) fn security_save_lock_settings(&mut self, cx: &mut Context<Self>) {
        let store = SecurityStore::at(self.store.root());
        if let Err(error) = store.save(&self.security.lock.settings) {
            self.security_set_notice(
                Tone::Danger,
                format!("{}: {error}", self.security_strings().vault_failed),
                cx,
            );
            return;
        }
        self.security.lock.problem = None;
        self.publish_hub_vault_state(cx);
        cx.notify();
    }

    /// Turns the biometric switch, behind one fresh verification in both
    /// directions: re-setting the biometric protection is one of the
    /// operations that always verify anew (R3).
    pub(super) fn security_toggle_biometric(&mut self, on: bool, cx: &mut Context<Self>) {
        let current = self.security.lock.settings.biometric_unlock == Some(true);
        if on == current || self.security_gate_busy() {
            return;
        }
        if !on {
            // The session-only shape has no prompt to ask: turning it off is
            // the unlocked session's own decision, and demanding a
            // verification nothing can answer were the same lock-out in the
            // other direction (R4, P1-2).
            if !self.security.lock.session_only()
                && self.security_begin_always(vec![SecurityPending::DisableBiometric], cx)
            {
                return;
            }
            self.security_set_biometric(false, cx);
            return;
        }
        // Turning it on asks the system first, the way the storage layer's
        // fallback model says (R4): a system that can verify gets one fresh
        // verification, and a system with nothing to call gets the unlocked
        // session behind an explicit risk confirmation - never a silent
        // enable, and never a lock there is no way out of (P1-2).
        let capability = self.security.lock.authenticator.capability();
        match LocalOnlyFallback::for_capability(capability) {
            LocalOnlyFallback::SystemUserVerification => {
                self.security.lock.pending = vec![SecurityPending::EnableBiometric];
                self.security_verify(cx);
            }
            LocalOnlyFallback::UnlockedSessionWithConfirmation => {
                if self.security.dialog.is_some() {
                    return;
                }
                self.security.dialog = Some(SecurityDialog::BiometricRisk);
                cx.notify();
            }
        }
    }

    /// Enables the biometric switch in the shape a machine without any system
    /// verification can have: the unlocked session plus the user's explicit
    /// acceptance, recorded in this device's own file. The lock never
    /// auto-locks in this shape - there is nothing to unlock it with (R4,
    /// `LocalOnlyFallback::UnlockedSessionWithConfirmation`).
    pub(super) fn security_enable_session_only(&mut self, cx: &mut Context<Self>) {
        self.security.dialog = None;
        self.security.lock.settings.biometric_unlock = Some(true);
        let store = SecurityStore::at(self.store.root());
        if let Err(error) = store.save(&self.security.lock.settings) {
            self.security_set_notice(
                Tone::Danger,
                format!("{}: {error}", self.security_strings().vault_failed),
                cx,
            );
            return;
        }
        self.security.lock.problem = None;
        self.publish_hub_vault_state(cx);
        cx.notify();
    }
    pub(super) fn security_set_lock_policy(&mut self, every: bool, cx: &mut Context<Self>) {
        self.security.lock.settings.policy = if every {
            LockPolicy::EverySensitiveOperation
        } else {
            LockPolicy::UnlockVault
        };
        self.security_save_lock_settings(cx);
        self.security_touch(cx);
    }

    /// The lock page's idle minutes, as far as they parse.
    pub(super) fn security_set_idle_minutes(
        &mut self,
        minutes: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let strings = self.security_strings();
        let Ok(value) = minutes.trim().parse::<u16>() else {
            self.security
                .idle_field
                .update(cx, |f, cx| f.set_invalid(true, cx));
            self.security_set_notice(Tone::Warning, strings.lock_idle_refusal.to_owned(), cx);
            return false;
        };
        if !(1..=1440).contains(&value) {
            self.security
                .idle_field
                .update(cx, |f, cx| f.set_invalid(true, cx));
            self.security_set_notice(Tone::Warning, strings.lock_idle_refusal.to_owned(), cx);
            return false;
        }
        self.security
            .idle_field
            .update(cx, |f, cx| f.set_invalid(false, cx));
        self.security.lock.settings.idle_lock_minutes = Some(value);
        self.security_save_lock_settings(cx);
        self.security_touch(cx);
        true
    }

    /// Runs what a granted verification waited for, in order. The queue is the
    /// only thing a pass buys: by the time it ends there is no standing
    /// permission, so the next request asks the system again (R3).
    fn security_resume(&mut self, queue: Vec<SecurityPending>, cx: &mut Context<Self>) {
        let mut queue = queue.into_iter();
        while let Some(step) = queue.next() {
            let needs_vault_content = matches!(
                step,
                SecurityPending::Reveal(_)
                    | SecurityPending::Copy(_)
                    | SecurityPending::ResumeChain { .. }
                    | SecurityPending::Desktop(_)
                    | SecurityPending::Telnet(_)
                    | SecurityPending::LoginScript(_)
                    | SecurityPending::LoginSecret { .. }
                    | SecurityPending::ExportKey { .. }
                    | SecurityPending::OpenAction(_)
                    | SecurityPending::HostSecrets
                    | SecurityPending::AiSecrets
                    | SecurityPending::McpClientSecrets
                    | SecurityPending::Batch
                    | SecurityPending::BatchQuick(_)
                    | SecurityPending::DeleteTrustEntries(_)
                    | SecurityPending::BackupSecretsExport
            );
            if needs_vault_content
                && !self.security.lock.locked
                && self.security.content.is_none()
                && self.security.warming
            {
                let mut deferred = Vec::with_capacity(queue.len() + 1);
                deferred.push(step);
                deferred.extend(queue);
                self.security.lock.pending = deferred;
                cx.notify();
                return;
            }
            match step {
                SecurityPending::Unlock => {
                    if self.security.lock.locked {
                        self.security.lock.locked = false;
                        self.security_set_notice(
                            Tone::Positive,
                            self.security_strings().lock_state_open.to_owned(),
                            cx,
                        );
                        // The idle clock starts with the unlock, and an
                        // automatic sync that waited for it starts now, not
                        // at the next poll (ADR-4).
                        self.security_touch(cx);
                        self.resume_deferred_sync(cx);
                        self.publish_hub_vault_state(cx);
                    }
                    if self.security.content.is_none() {
                        // The rest of the queue needs the file open; it waits
                        // for the background read and continues there.
                        self.security.lock.pending = queue.collect();
                        if !self.security.warming {
                            self.vault_open_quietly(cx);
                        }
                        return;
                    }
                }
                SecurityPending::Reveal(credential) => {
                    if self.is_security_keys_surface_visible()
                        && self
                            .security
                            .content
                            .as_ref()
                            .and_then(|v| v.credential(credential))
                            .is_some_and(|record| record.meta().is_live())
                    {
                        self.security_show_password(credential, cx);
                    }
                }
                SecurityPending::Copy(credential) => {
                    if !self.is_security_keys_surface_visible() {
                        continue;
                    }
                    if let Some(text) = self
                        .security
                        .content
                        .as_ref()
                        .and_then(|vault| vault.credential(credential))
                        .and_then(|record| record.secret())
                        .map(|secret| secret.expose().to_owned())
                    {
                        self.security_password_to_clipboard(text, cx);
                        self.security_touch(cx);
                    }
                }
                SecurityPending::ResumeChain {
                    session,
                    host,
                    take_panel,
                } => {
                    // One passage of the connection gate, already paid for:
                    // the dial continues where it was interrupted (R3).
                    self.security.operation_granted = true;
                    self.security_touch(cx);
                    self.resume_chain_after_verify(session, host, take_panel, cx);
                    self.security.operation_granted = false;
                }
                SecurityPending::Desktop(session) => {
                    self.security.operation_granted = true;
                    self.security_touch(cx);
                    self.start_desktop_session(session, cx);
                    self.security.operation_granted = false;
                }
                SecurityPending::Telnet(session) => {
                    self.security.operation_granted = true;
                    self.security_touch(cx);
                    self.start_telnet_session(session, cx);
                    self.security.operation_granted = false;
                }
                SecurityPending::LoginScript(session) => {
                    self.security_touch(cx);
                    self.resume_login_script(session, cx);
                }
                SecurityPending::LoginSecret {
                    session,
                    step,
                    credential,
                } => {
                    self.security_touch(cx);
                    self.resume_login_secret(session, step, credential, cx);
                }
                SecurityPending::ExportKey {
                    key,
                    passphrase,
                    options,
                } => {
                    // One passage of the export gate, already paid for: the
                    // save chooser opens with the pre-validated parameters even when
                    // UnlockLocalMaster replaced the ExportKey dialog (R1, R4).
                    self.security.operation_granted = true;
                    self.security_touch(cx);
                    self.security_prompt_export_path(key, passphrase, options, cx);
                    self.security.operation_granted = false;
                }
                SecurityPending::SetupLocalMaster => {
                    self.security.operation_granted = true;
                    self.security_touch(cx);
                    self.security_open_setup_local_master(cx);
                    self.security.operation_granted = false;
                }
                SecurityPending::BackupVaultExport => {
                    self.security.operation_granted = true;
                    self.security_touch(cx);
                    self.choose_backup_export_path(cx);
                    self.security.operation_granted = false;
                }
                SecurityPending::BackupSecretsExport => {
                    self.security_touch(cx);
                    self.choose_backup_export_path(cx);
                }
                SecurityPending::EnableBiometric => {
                    self.security_set_biometric(true, cx);
                    self.security_touch(cx);
                }
                SecurityPending::DisableBiometric => {
                    self.security_set_biometric(false, cx);
                }
                SecurityPending::OpenAction(action) => {
                    self.security_start(action, cx);
                }
                SecurityPending::HostSecrets => {
                    self.host_secrets_flush(cx);
                }
                SecurityPending::AiSecrets => {
                    self.ai_secrets_flush(cx);
                }
                SecurityPending::McpClientSecrets => {
                    self.mcp_client_secrets_flush(cx);
                    self.ext_mcp_on_vault_unlocked(cx);
                }
                SecurityPending::BatchQuick(task) => self.start_batch(Some(*task), cx),
                SecurityPending::Batch => {
                    self.confirm_batch(cx);
                }
                SecurityPending::ReviewIdentity(review) => {
                    self.security_touch(cx);
                    self.resume_identity_review(*review, cx);
                }
                SecurityPending::DeleteTrustEntries(entries) => {
                    self.security_touch(cx);
                    self.security_forget_trust_entries_now(entries, cx);
                }
            }
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Cross-surface vault queries & entry points
    // -----------------------------------------------------------------------

    /// Total live keys and shared passwords currently loaded in the unlocked vault.
    pub(crate) fn security_record_count(&self) -> usize {
        let Some(content) = self.security.content.as_ref() else {
            return 0;
        };
        content.keys().filter(|r| r.meta().is_live()).count()
            + content.credentials().filter(|r| r.meta().is_live()).count()
    }

    /// Whether the topbar should display the vault lock/unlock quick control.
    pub(crate) fn security_topbar_lock_shown(&self) -> bool {
        self.security.lock.engaged() || self.security.lock.locked
    }

    /// Whether a system/biometric verification prompt (or a verified queue waiting on
    /// background vault warming) currently occupies the security gate.
    pub(crate) fn security_gate_busy(&self) -> bool {
        self.security.lock.verifying
            || (self.security.warming && !self.security.lock.pending.is_empty())
    }

    /// Whether a vault job is in flight.
    pub(crate) fn security_busy(&self) -> bool {
        self.security.busy()
    }

    /// Whether a system/biometric verification prompt is currently in flight.
    pub(crate) fn security_verifying(&self) -> bool {
        self.security.lock.verifying
    }

    /// Focuses `security.list_focus` without altering the current cursor.
    pub(crate) fn security_focus_list_handle(&self, window: &mut Window) {
        window.focus(&self.security.list_focus);
    }

    /// Whether the currently displayed SSH/chain connection attempt is waiting on vault verification/open.
    pub(crate) fn security_verifying_for_chain(&self) -> bool {
        let Some((session, host)) = self.current_chain_target() else {
            return false;
        };
        (self.security.lock.verifying || self.security.warming)
            && self.security.lock.pending.iter().any(|step| {
                matches!(
                    step,
                    SecurityPending::ResumeChain {
                        session: pending_session,
                        host: pending_host,
                        ..
                    } if *pending_session == session && *pending_host == host
                )
            })
    }

    /// Binds a newly registered `SessionId` onto an in-flight `ResumeChain` when an
    /// unassigned foreground connection form gets parked onto its own session tab.
    pub(crate) fn security_bind_parked_chain(
        &mut self,
        host: HostId,
        session: shellune_core::SessionId,
    ) {
        for step in &mut self.security.lock.pending {
            if let SecurityPending::ResumeChain {
                session: slot @ None,
                host: pending_host,
                ..
            } = step
                && *pending_host == host
            {
                *slot = Some(session);
            }
        }
    }

    /// Drops any queued verification continuation and stale verification failure record
    /// owned by a session that was closed.
    pub(crate) fn security_drop_pending_session(&mut self, session: shellune_core::SessionId) {
        self.security.session_verify_failures.remove(&session);
        self.security.lock.pending.retain(|step| match step {
            SecurityPending::Desktop(id)
            | SecurityPending::Telnet(id)
            | SecurityPending::LoginScript(id)
            | SecurityPending::LoginSecret { session: id, .. } => *id != session,
            SecurityPending::ResumeChain {
                session: Some(id), ..
            } => *id != session,
            _ => true,
        });
    }

    /// Drops any unassigned foreground `ResumeChain` step when its connection dialog is cancelled.
    pub(crate) fn security_drop_unassigned_chain(&mut self) {
        self.security
            .lock
            .pending
            .retain(|step| !matches!(step, SecurityPending::ResumeChain { session: None, .. }));
    }

    /// Whether `session` (an RDP/VNC desktop session) is waiting on vault verification/open.
    pub(crate) fn security_verifying_for_desktop(&self, session: shellune_core::SessionId) -> bool {
        (self.security.lock.verifying || self.security.warming)
            && self
                .security
                .lock
                .pending
                .iter()
                .any(|step| matches!(step, SecurityPending::Desktop(id) if *id == session))
    }

    /// Whether any desktop session is currently waiting on vault verification/open, returning its ID.
    pub(crate) fn security_verifying_desktop_session(&self) -> Option<shellune_core::SessionId> {
        if !(self.security.lock.verifying || self.security.warming) {
            return None;
        }
        self.security
            .lock
            .pending
            .iter()
            .find_map(|step| match step {
                SecurityPending::Desktop(id) => Some(*id),
                _ => None,
            })
    }

    /// Whether a vault modal dialog is currently open.
    pub(crate) fn security_dialog_open(&self) -> bool {
        self.security.dialog.is_some()
    }

    /// Whether `handle` belongs to one of the text inputs owned by the open vault dialog.
    pub(crate) fn security_dialog_owns_focus(&self, handle: &gpui::FocusHandle, cx: &App) -> bool {
        self.security
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.owns_focus(handle, cx))
    }

    /// Focus handle of the vault search input.
    pub(crate) fn security_search_focus(&self, cx: &App) -> gpui::FocusHandle {
        self.security.search.read(cx).focus_handle().clone()
    }

    pub(super) fn settings_trust_field_focus(&self, cx: &App) -> gpui::FocusHandle {
        self.security.trust_search.read(cx).focus_handle().clone()
    }

    /// Starts a vault search with a letter typed on the list, and gives the search the
    /// keyboard, as the hosts list does.
    pub(crate) fn security_type_to_search(
        &mut self,
        letter: char,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.security.search.update(cx, |field, cx| {
            let mut phrase = field.text().to_owned();
            phrase.push(letter);
            field.set_text(phrase, cx);
        });
        let handle = self.security_search_focus(cx);
        window.focus(&handle);
        cx.notify();
    }

    /// The phrase in the vault search, for a test.
    #[cfg(test)]
    pub(crate) fn security_search_text_for_test(&self, cx: &App) -> String {
        self.security.search.read(cx).text().to_owned()
    }

    /// Whether the vault list focus handle currently holds keyboard focus.
    pub(crate) fn security_list_focused(&self, window: &Window) -> bool {
        self.security.list_focus.is_focused(window)
    }

    /// Clears the vault search input on Escape when it is focused and non-empty.
    pub(crate) fn security_clear_search_if_focused(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .security
            .search
            .read(cx)
            .focus_handle()
            .is_focused(window)
            && !self.security.search.read(cx).text().is_empty()
        {
            let search = self.security.search.clone();
            search.update(cx, |field, cx| field.set_text("", cx));
            self.security.revealed = false;
            cx.notify();
            return true;
        }
        false
    }

    /// Whether `id` is known to be missing from the unlocked vault.
    pub(crate) fn security_vault_key_missing(&self, id: KeyId) -> bool {
        if self.security.lock.locked || self.security.warming {
            return false;
        }
        match self.security.content.as_ref() {
            Some(vault) => vault.key(id).is_none_or(|record| !record.meta().is_live()),
            None => !VaultStore::at(self.store.root()).exists(),
        }
    }

    /// Whether `id` is known to be missing from the unlocked vault.
    pub(crate) fn security_vault_credential_missing(&self, id: CredentialId) -> bool {
        if self.security.lock.locked || self.security.warming {
            return false;
        }
        match self.security.content.as_ref() {
            Some(vault) => vault
                .credential(id)
                .is_none_or(|record| !record.meta().is_live()),
            None => !VaultStore::at(self.store.root()).exists(),
        }
    }

    /// Opens a vault creation dialog stacked above an open connection draft,
    /// auto-binding the saved record back into that draft.
    pub(crate) fn security_open_inline(
        &mut self,
        action: SecurityAction,
        bind: PendingVaultBind,
        cx: &mut Context<Self>,
    ) {
        if self.security.busy() || self.security.dialog.is_some() {
            return;
        }
        self.security.pending_bind = Some(bind);
        self.security_start(action, cx);
    }

    /// How many saved SSH connections sign in with a key file only this device
    /// has ([`host_uses_key_file`]).
    pub(crate) fn security_key_file_count(&self) -> usize {
        self.book
            .hosts()
            .iter()
            .filter(|host| host_uses_key_file(host))
            .count()
    }

    /// Moves every key file the connections use into the vault, as one job.
    pub(crate) fn security_adopt_key_files_now(&mut self, cx: &mut Context<Self>) {
        if self.security.busy()
            || self.security.dialog.is_some()
            || self.security.lock.locked
            || self.security.content.is_none()
        {
            return;
        }
        let device = self.security.device.clone();
        let strings = self.security_strings();
        self.security_run(
            Box::new(move |content, hosts, _connections| {
                security_adopt_key_files(content, hosts, &device, strings)
            }),
            cx,
        );
    }

    /// Opens the import dialog on the key file the open host form names, with
    /// the passphrase the form holds, and binds the imported key to the form
    /// once it is saved: the one-host way into the vault, for a key whose
    /// passphrase the vault does not remember.
    pub(crate) fn security_import_key_file_for_draft(
        &mut self,
        path: &str,
        passphrase: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.security_open_inline(SecurityAction::Import, PendingVaultBind::SshManagedKey, cx);
        if !matches!(self.security.dialog, Some(SecurityDialog::ImportKey { .. })) {
            return;
        }
        self.security_load_import_file(&shellune_ssh::auth::expand_home(path), cx);
        if let Some(text) = passphrase.filter(|text| !text.is_empty())
            && let Some(SecurityDialog::ImportKey {
                passphrase: field, ..
            }) = &self.security.dialog
        {
            let field = field.clone();
            field.update(cx, |field, cx| field.set_text(text, cx));
        }
    }

    /// Opens a vault creation dialog from the Command Palette, unlocking first if locked.
    pub(crate) fn security_open_palette_action(
        &mut self,
        action: SecurityAction,
        cx: &mut Context<Self>,
    ) {
        self.security.pending_bind = None;
        if self.security.lock.locked {
            self.security_begin(vec![SecurityPending::OpenAction(action)], cx);
            return;
        }
        self.security_start(action, cx);
    }

    // -----------------------------------------------------------------------
    // Dialog drawing
    // -----------------------------------------------------------------------

    /// The page's dialog, while one is open.
    pub(super) fn security_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let dialog = self.security.dialog.as_ref()?;
        let strings = self.security_strings();
        let metrics = self.metrics();
        let (title, intro, icon, body, footer) = match dialog {
            SecurityDialog::ImportKey {
                pem,
                passphrase,
                name,
                refusal,
                loading,
            } => {
                let busy = *loading || self.security.busy();
                let browse = components::icon_label_button(
                    Icon::FolderOpen,
                    if *loading {
                        strings.import_reading
                    } else {
                        strings.import_browse_file
                    },
                    Variant::Secondary,
                    metrics,
                )
                .id("security.dialog.import.browse")
                .debug_selector(|| "security.dialog.import.browse".to_owned())
                .when(busy, |btn| btn.opacity(0.55).cursor_default())
                .when(!busy, |btn| {
                    btn.on_click(cx.listener(|this, _, _, cx| {
                        this.security_browse_import_file(cx);
                    }))
                });
                let body = self
                    .security_dialog_body("security.dialog.import", cx)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .min_w_0()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                div()
                                    .flex()
                                    .min_w_0()
                                    .items_center()
                                    .justify_between()
                                    .child(components::form_label(strings.import_pem, metrics))
                                    .child(browse),
                            )
                            .child(
                                div()
                                    .flex()
                                    .min_w_0()
                                    .w_full()
                                    .h(metrics.scale(PEM_AREA_MAX_HEIGHT))
                                    .debug_selector(|| "security.dialog.pem".to_owned())
                                    .child(pem.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .min_w_0()
                            .gap(metrics.space(spacing::SNUG))
                            .child(
                                self.security_dialog_field(
                                    "security.dialog.passphrase",
                                    strings.import_passphrase,
                                    Some(passphrase),
                                )
                                .flex_1(),
                            )
                            .child(
                                self.security_dialog_field(
                                    "security.dialog.name",
                                    strings.import_name,
                                    Some(name),
                                )
                                .flex_1(),
                            ),
                    )
                    .children(
                        refusal
                            .clone()
                            .map(|reason| security_refusal_banner(reason, metrics)),
                    );
                let footer =
                    self.security_dialog_footer(strings.import_submit, Variant::Primary, cx);
                (
                    strings.import_title.to_owned(),
                    Some(strings.import_intro.to_owned()),
                    Icon::Import,
                    body,
                    footer,
                )
            }
            SecurityDialog::GenerateKey { kind, refusal, .. } => {
                let mut body = self
                    .security_dialog_body("security.dialog.generate", cx)
                    .child(self.security_kind_segments(*kind, cx));
                if kind.is_post_quantum() {
                    body = body.child(
                        components::banner(Tone::Info, metrics)
                            .debug_selector(|| "security.dialog.generate.pq-notice".to_owned())
                            .gap(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(strings.generate_pq_notice),
                            )
                            .child(
                                div().flex().w_full().justify_end().child(
                                    components::compact_button(
                                        strings.generate_switch_ed25519,
                                        Variant::Secondary,
                                        metrics,
                                    )
                                    .id("security.dialog.kind.switch-ed25519")
                                    .debug_selector(|| {
                                        "security.dialog.kind.switch-ed25519".to_owned()
                                    })
                                    .on_click(cx.listener(
                                        |this, _event, _window, cx| {
                                            this.security_set_generate_kind(
                                                keys_api::ManagedKeyKind::Ed25519,
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                            ),
                    );
                }
                body = body.child(self.security_key_names(dialog));
                body = body.children(
                    refusal
                        .clone()
                        .map(|reason| security_refusal_banner(reason, metrics)),
                );
                let footer =
                    self.security_dialog_footer(strings.generate_submit, Variant::Primary, cx);
                (
                    strings.generate_title.to_owned(),
                    None,
                    Icon::Plus,
                    body,
                    footer,
                )
            }
            SecurityDialog::EditKey { key, refusal, .. } => {
                let body = self
                    .security_dialog_body("security.dialog.edit-key", cx)
                    .child(self.security_key_identity(key))
                    .child(self.security_key_names(dialog))
                    .children(
                        refusal
                            .clone()
                            .map(|reason| security_refusal_banner(reason, metrics)),
                    );
                let footer = self.security_dialog_footer(strings.save, Variant::Primary, cx);
                (
                    strings.edit_key_title.to_owned(),
                    Some(strings.edit_key_note.to_owned()),
                    Icon::Pencil,
                    body,
                    footer,
                )
            }
            SecurityDialog::ExportKey {
                bcrypt_rounds,
                include_public_key,
                plain,
                plain_confirmed,
                refusal,
                key,
                ..
            } => {
                let mut body = self
                    .security_dialog_body("security.dialog.export", cx)
                    .child(self.security_key_identity(key))
                    .child(
                        checkbox(
                            "security.dialog.export.plain",
                            strings.export_plain,
                            *plain,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.security_toggle_plain_export(cx);
                            },
                        )),
                    );
                if *plain {
                    body = body
                        .child(
                            components::banner(Tone::Warning, metrics)
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .whitespace_normal()
                                .debug_selector(|| "security.dialog.export.risk".to_owned())
                                .child(strings.export_plain_risk),
                        )
                        .child(
                            checkbox(
                                "security.dialog.export.plain.confirm",
                                strings.export_plain_confirm,
                                *plain_confirmed,
                                metrics,
                            )
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.security_toggle_plain_confirm(cx);
                                },
                            )),
                        );
                } else {
                    let mut kdf_row = components::segmented(metrics)
                        .debug_selector(|| "security.dialog.export.kdf".to_owned());
                    for (rounds, label, selector) in [
                        (
                            keys_api::STANDARD_BCRYPT_ROUNDS,
                            strings.export_kdf_standard,
                            "security.dialog.export.kdf.32",
                        ),
                        (
                            keys_api::DEFAULT_BCRYPT_ROUNDS,
                            strings.export_kdf_recommended,
                            "security.dialog.export.kdf.100",
                        ),
                        (
                            keys_api::HIGH_BCRYPT_ROUNDS,
                            strings.export_kdf_high,
                            "security.dialog.export.kdf.200",
                        ),
                    ] {
                        kdf_row = kdf_row.child(
                            components::segment(label, *bcrypt_rounds == rounds, metrics)
                                .id(selector)
                                .debug_selector(move || selector.to_owned())
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.security_set_export_rounds(rounds, cx);
                                })),
                        );
                    }
                    body = body
                        .child(
                            div()
                                .flex()
                                .min_w_0()
                                .w_full()
                                .gap(metrics.space(spacing::SNUG))
                                .child(
                                    self.security_dialog_field(
                                        "security.dialog.passphrase",
                                        strings.export_passphrase,
                                        dialog_passphrase(dialog),
                                    )
                                    .flex_1(),
                                )
                                .child(
                                    self.security_dialog_field(
                                        "security.dialog.confirm",
                                        strings.export_confirm,
                                        dialog_confirm(dialog),
                                    )
                                    .flex_1(),
                                ),
                        )
                        .children(self.security_strength_meter(dialog_passphrase(dialog), cx))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(metrics.scale(spacing::HAIRLINE))
                                .child(components::form_label(strings.export_kdf_label, metrics))
                                .child(kdf_row),
                        );
                }
                body = body
                    .child(
                        checkbox(
                            "security.dialog.export.pub",
                            strings.export_include_pub,
                            *include_public_key,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.security_toggle_export_pub(cx);
                            },
                        )),
                    )
                    .children(
                        refusal
                            .clone()
                            .map(|reason| security_refusal_banner(reason, metrics)),
                    );
                let footer = self.security_dialog_footer(
                    strings.export_choose,
                    if *plain {
                        Variant::Danger
                    } else {
                        Variant::Primary
                    },
                    cx,
                );
                (
                    strings.export_title.to_owned(),
                    (!*plain).then(|| strings.export_intro.to_owned()),
                    Icon::Transfer,
                    body,
                    footer,
                )
            }
            SecurityDialog::RotateKey {
                previous,
                kind,
                name,
                hosts,
                retire,
                refusal,
            } => {
                let body = self
                    .security_dialog_body("security.dialog.rotate", cx)
                    .child(self.security_dialog_field(
                        "security.dialog.name",
                        strings.rotate_new_name,
                        Some(name),
                    ))
                    .child(self.security_kind_segments(*kind, cx))
                    .child(self.rotation_targets(hosts, *retire, cx))
                    .children(
                        refusal
                            .clone()
                            .map(|reason| security_refusal_banner(reason, metrics)),
                    );
                let footer = self.security_dialog_footer(
                    if *retire {
                        strings.rotate_delete
                    } else {
                        strings.rotate_submit
                    },
                    if *retire {
                        Variant::Danger
                    } else {
                        Variant::Primary
                    },
                    cx,
                );
                let source = self
                    .security
                    .content
                    .as_ref()
                    .and_then(|v| v.key(*previous))
                    .map(|k| k.meta().name())
                    .unwrap_or_default();
                (
                    strings.rotate_title.to_owned(),
                    Some(copy::fill(strings.rotate_intro, &[("name", source)])),
                    Icon::Refresh,
                    body,
                    footer,
                )
            }
            SecurityDialog::DeleteRecord {
                impact,
                scroll,
                refusal,
            } => {
                let (title, body) = self.security_delete_body(impact, scroll, refusal.as_ref(), cx);
                let footer = self.security_dialog_footer(strings.delete, Variant::Danger, cx);
                (title.to_owned(), None, Icon::Trash, body, footer)
            }
            SecurityDialog::Credential(form) => {
                let (title, icon) = if form.existing.is_some() {
                    (strings.edit_credential_title, Icon::Pencil)
                } else {
                    (strings.new_credential_title, Icon::Lock)
                };
                let body = self.password_form_body(form, cx);
                let footer = self.security_dialog_footer(strings.save, Variant::Primary, cx);
                (title.to_owned(), None, icon, body, footer)
            }
            SecurityDialog::DeleteTrust {
                review,
                scroll,
                refusal,
            } => self.trust_review_dialog(review, scroll, refusal.as_deref(), cx),
            SecurityDialog::KnownHosts(import) => self.trust_import_dialog(import, cx),
            SecurityDialog::TrustDetails { row } => self.trust_details_dialog(row, cx),
            SecurityDialog::SetupLocalMaster {
                passphrase,
                confirm,
                refusal,
            } => {
                let body = self
                    .security_dialog_body("security.dialog.setup-master", cx)
                    .child(self.security_dialog_field(
                        "security.dialog.master.passphrase",
                        strings.master_new_label,
                        Some(passphrase),
                    ))
                    .children(self.security_strength_meter(Some(passphrase), cx))
                    .child(self.security_dialog_field(
                        "security.dialog.master.confirm",
                        strings.master_confirm_label,
                        Some(confirm),
                    ))
                    .children(
                        refusal
                            .clone()
                            .map(|reason| security_refusal_banner(reason, metrics)),
                    );
                let footer = self.security_dialog_footer(strings.save, Variant::Primary, cx);
                (
                    strings.master_setup_title.to_owned(),
                    Some(strings.master_setup_intro.to_owned()),
                    Icon::Lock,
                    body,
                    footer,
                )
            }
            SecurityDialog::UnlockLocalMaster {
                passphrase,
                refusal,
            } => {
                let body = self
                    .security_dialog_body("security.dialog.unlock-master", cx)
                    .child(self.security_dialog_field(
                        "security.dialog.master.unlock",
                        strings.master_current_label,
                        Some(passphrase),
                    ))
                    .children(
                        refusal
                            .clone()
                            .map(|reason| security_refusal_banner(reason, metrics)),
                    );
                let footer = self.security_dialog_footer(strings.lock_unlock, Variant::Primary, cx);
                (
                    strings.master_unlock_title.to_owned(),
                    Some(strings.master_unlock_intro.to_owned()),
                    Icon::Lock,
                    body,
                    footer,
                )
            }
            SecurityDialog::ChangeLocalMaster {
                current,
                next,
                confirm,
                refusal,
            } => {
                let body = self
                    .security_dialog_body("security.dialog.change-master", cx)
                    .child(self.security_dialog_field(
                        "security.dialog.master.current",
                        strings.master_current_label,
                        Some(current),
                    ))
                    .child(self.security_dialog_field(
                        "security.dialog.master.next",
                        strings.master_new_label,
                        Some(next),
                    ))
                    .children(self.security_strength_meter(Some(next), cx))
                    .child(self.security_dialog_field(
                        "security.dialog.master.confirm",
                        strings.master_confirm_label,
                        Some(confirm),
                    ))
                    .children(
                        refusal
                            .clone()
                            .map(|reason| security_refusal_banner(reason, metrics)),
                    );
                let footer = self.security_dialog_footer(strings.save, Variant::Primary, cx);
                (
                    strings.master_change_title.to_owned(),
                    None,
                    Icon::Lock,
                    body,
                    footer,
                )
            }
            SecurityDialog::DisableLocalMaster { current, refusal } => {
                let body = self
                    .security_dialog_body("security.dialog.disable-master", cx)
                    .child(self.security_dialog_field(
                        "security.dialog.master.current",
                        strings.master_current_label,
                        Some(current),
                    ))
                    .children(
                        refusal
                            .clone()
                            .map(|reason| security_refusal_banner(reason, metrics)),
                    );
                let footer =
                    self.security_dialog_footer(strings.master_disable_action, Variant::Danger, cx);
                (
                    strings.master_disable_title.to_owned(),
                    Some(strings.master_disable_intro.to_owned()),
                    Icon::Lock,
                    body,
                    footer,
                )
            }
            SecurityDialog::ResetLocalMaster { confirmed, refusal } => {
                let body = self
                    .security_dialog_body("security.dialog.reset-master", cx)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(Tone::Warning.text())
                            .child(strings.master_reset_warning),
                    )
                    .child(
                        checkbox(
                            "security.dialog.reset-master.confirm",
                            strings.master_reset_confirm,
                            *confirmed,
                            metrics,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.security_toggle_reset_master_confirm(cx);
                            },
                        )),
                    )
                    .children(
                        refusal
                            .clone()
                            .map(|reason| security_refusal_banner(reason, metrics)),
                    );
                let footer = self.security_dialog_footer(strings.delete, Variant::Danger, cx);
                (
                    strings.master_reset_title.to_owned(),
                    None,
                    Icon::Trash,
                    body,
                    footer,
                )
            }
            SecurityDialog::BiometricRisk => {
                let metrics = self.metrics();
                let body = self
                    .security_dialog_body("security.dialog.biometric-risk", cx)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .debug_selector(|| "security.dialog.biometric-risk.body".to_owned())
                            .child(strings.biometric_risk_body),
                    );
                let footer = self.security_dialog_footer(
                    strings.biometric_risk_confirm,
                    Variant::Primary,
                    cx,
                );
                (
                    strings.biometric_risk_title.to_owned(),
                    None,
                    Icon::Lock,
                    body,
                    footer,
                )
            }
        };

        let (header, subtitle) = self.modal_header(
            Some(icon),
            title,
            intro,
            "security.dialog.close",
            cx,
            |this, cx| this.security_close_dialog(cx),
        );
        Some(self.modal_with(
            window,
            "security.dialog",
            DIALOG_WIDTH,
            ModalContent {
                header,
                subtitle,
                body: body.into_any_element(),
                footer: Some(footer),
            },
            ModalBehaviour {
                scroll: Some(self.security.dialog_scroll.clone()),
                dismiss: None,
                // Review lists and destructive actions are interactive immediately.
                // Keep them under the pointer even during the opening animation.
                entrance: Some(theme::Enter::Fade),
                ..Default::default()
            },
        ))
    }

    /// The scrolling column every dialog body shares, with Escape as the way
    /// out that changes nothing.
    fn security_dialog_body(&self, selector: &'static str, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .px(metrics.scale(spacing::LOOSE))
            .py(metrics.scale(spacing::LOOSE))
            .debug_selector(move || selector.to_owned())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                if crate::app::text_field::composing_key(window, key) {
                    return;
                }
                let mods = &event.keystroke.modifiers;
                if key == "escape" {
                    cx.stop_propagation();
                    this.security_close_dialog(cx);
                } else if key == "enter" && (mods.platform || mods.control) {
                    cx.stop_propagation();
                    this.security_submit(cx);
                }
            }))
    }

    fn security_import_loading(&self) -> bool {
        matches!(
            self.security.dialog,
            Some(SecurityDialog::ImportKey { loading: true, .. })
        )
    }

    /// One labelled field of a dialog, under a selector the tests can type into.
    fn security_dialog_field(
        &self,
        selector: &'static str,
        label: &'static str,
        field: Option<&Entity<TextField>>,
    ) -> Div {
        let metrics = self.metrics();
        let mut cell = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(components::form_label(label, metrics));
        if let Some(field) = field {
            // The selector names the field itself, not its label, so a click
            // through it lands in the text the way the host form's fields do.
            cell = cell.child(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .debug_selector(move || selector.to_owned())
                    .child(field.clone()),
            );
        }
        cell
    }

    fn security_key_identity(&self, key: &ManagedKeyMeta) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HALF))
            .child(
                div()
                    .text_size(metrics.body_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .whitespace_normal()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "security.dialog.key.name".to_owned())
                    .child(key.name().to_owned()),
            )
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .whitespace_normal()
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .font_family(crate::app::terminal::monospace_family())
                    .debug_selector(|| "security.dialog.key.fingerprint".to_owned())
                    .child(key.fingerprint().to_owned()),
            )
    }

    fn security_key_names(&self, dialog: &SecurityDialog) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        div()
            .flex()
            .min_w_0()
            .w_full()
            .gap(metrics.space(spacing::SNUG))
            .child(
                self.security_dialog_field(
                    "security.dialog.name",
                    strings.generate_name,
                    dialog_name(dialog),
                )
                .flex_1(),
            )
            .child(
                self.security_dialog_field(
                    "security.dialog.comment",
                    strings.generate_comment,
                    dialog_comment(dialog),
                )
                .flex_1(),
            )
    }

    /// The chooser of all 7 supported key kinds (post-quantum hybrids + classical, R1).
    fn security_kind_segments(
        &self,
        chosen: keys_api::ManagedKeyKind,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let mut container = div()
            .flex()
            .flex_wrap()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .debug_selector(|| "security.dialog.kind".to_owned());
        for kind in keys_api::ManagedKeyKind::ALL {
            let label = kind.label();
            let selected = kind == chosen;
            let selector = format!("security.dialog.kind.{label}");
            let mut btn = components::compact_button(
                if kind.is_post_quantum() {
                    SharedString::from(format!("{label} ({})", strings.pq_chip))
                } else {
                    SharedString::from(label)
                },
                if selected {
                    Variant::Primary
                } else {
                    Variant::Secondary
                },
                metrics,
            )
            .id(SharedString::from(selector.clone()))
            .debug_selector({
                let selector = selector.clone();
                move || selector.clone()
            })
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.security_set_generate_kind(kind, cx);
            }));
            if kind == keys_api::ManagedKeyKind::MlDsa44Ed25519 {
                btn = btn.tooltip(components::tooltip(kind.algorithm_name()));
            }
            container = container.child(btn);
        }
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(components::form_label(strings.label_algorithm, metrics))
            .child(container)
    }

    fn security_dialog_footer(
        &self,
        primary: impl Into<SharedString>,
        variant: Variant,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let busy = self.security.busy()
            || self.security_import_loading()
            || matches!(
                self.security.dialog,
                Some(SecurityDialog::ExportKey { choosing: true, .. })
            )
            || (matches!(self.security.dialog, Some(SecurityDialog::ExportKey { .. }))
                && self.security.lock.verifying);
        let submit_button = components::button_with_state(
            primary,
            variant,
            if busy {
                ControlState::Loading
            } else {
                ControlState::Resting
            },
            metrics,
        )
        .id("security.dialog.submit")
        .debug_selector(|| "security.dialog.submit".to_owned())
        .when(!busy, |button| {
            button.on_click(cx.listener(|this, _event, _window, cx| {
                this.security_submit(cx);
            }))
        });
        components::modal_footer(metrics)
            .child(
                self.text_button(
                    SharedString::from("security.dialog.cancel"),
                    strings.cancel,
                    Variant::Ghost,
                    cx,
                    |this, cx| this.security_close_dialog(cx),
                )
                .h(metrics.control_height()),
            )
            .child(submit_button)
    }
}

// ---------------------------------------------------------------------------
// Remembered host passwords (R1, R2, R3, ADR-4, ADR-5)
// ---------------------------------------------------------------------------

impl ShelluneView {
    /// Whether `step` waits in the verification queue (R3).
    pub(crate) fn security_pending_contains(&self, step: &SecurityPending) -> bool {
        self.security.lock.pending.contains(step)
    }

    /// Whether the vault's records can be read now: not locked, and not still
    /// being opened at start-up. A machine without a vault file is ready - it
    /// simply holds nothing.
    pub(crate) fn vault_content_ready(&self) -> bool {
        !self.security.lock.locked && !(self.security.content.is_none() && self.security.warming)
    }

    /// Holds `step` until the vault's records can be read: a locked vault asks
    /// for the one unlock first, a vault still opening is waited for. Returns
    /// whether the step waits (it then runs, or fails, on its own).
    pub(crate) fn security_wait_for_vault(
        &mut self,
        step: SecurityPending,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.security.lock.locked {
            let waiting = self.security_begin(vec![step.clone()], cx);
            if waiting && !self.security.lock.pending.contains(&step) {
                // Another prompt holds the gate; this request is refused, and
                // says so where it was made.
                let reason = self.security_strings().lock_busy.to_owned();
                if step == SecurityPending::HostSecrets {
                    self.host_form_save_failed(&reason);
                } else if step == SecurityPending::AiSecrets {
                    self.ai_provider_form_save_failed(&reason, cx);
                } else if step == SecurityPending::McpClientSecrets {
                    self.ext_mcp_form_save_failed(&reason, cx);
                }
            }
            return waiting;
        }
        if self.security.content.is_none() && self.security.warming {
            if !self.security.lock.pending.contains(&step) {
                self.security.lock.pending.push(step);
            }
            cx.notify();
            return true;
        }
        false
    }

    /// Opens a vault file this window has not read yet - written by another
    /// writer since the start, with no lock engaged - and holds `step` until
    /// it is open. Returns whether the step waits.
    pub(crate) fn vault_open_for(&mut self, step: SecurityPending, cx: &mut Context<Self>) -> bool {
        if self.security.lock.locked
            || self.security.content.is_some()
            || self.security.warming
            || self.security.open_problem.is_some()
            || !VaultStore::at(self.store.root()).exists()
        {
            return false;
        }
        if !self.security.lock.pending.contains(&step) {
            self.security.lock.pending.push(step);
        }
        self.vault_open_quietly(cx);
        cx.notify();
        true
    }

    /// The password one record remembers, for the connection about to use it
    /// (R2). The one place a remembered password is read:
    ///
    /// - a record that does not remember one has none;
    /// - a change the window has not written into the vault yet answers first;
    /// - the vault answers when it holds the password, and a deleted one is
    ///   not looked for anywhere else - the system store is not asked;
    /// - a vault that holds no record of the host (or no vault at all) has the
    ///   host's old `host-<uuid>` entry read once and migrated (R3);
    /// - a vault that cannot be read now (locked, still opening) answers
    ///   nothing, and one that could not be opened answers its reason, never
    ///   an empty password.
    pub(crate) fn remembered_secret(
        &mut self,
        id: HostId,
        remembers: bool,
        cx: &mut Context<Self>,
    ) -> Result<Option<SecretString>, String> {
        if !remembers {
            return Ok(None);
        }
        // A locked window answers no password, not even one still waiting for
        // the vault: the lock governs every secret read (R2).
        let waiting = if self.security.lock.locked {
            None
        } else {
            self.security.pending_host_secrets.get(&id).or_else(|| {
                self.security
                    .host_job
                    .as_ref()
                    .and_then(|job| job.changes.get(&id))
            })
        };
        if let Some(change) = waiting {
            return Ok(match change {
                PendingHostSecret::Set(secret) | PendingHostSecret::Migrate(secret) => {
                    Some(secret.clone())
                }
                PendingHostSecret::Remove => None,
            });
        }
        match self.security.content.as_ref() {
            Some(content) => match content.host_secret_state(id) {
                HostSecretState::Live => return Ok(content.host_secret(id).cloned()),
                HostSecretState::Tombstoned => return Ok(None),
                HostSecretState::Absent => {}
            },
            None => {
                if let Some(problem) = &self.security.open_problem {
                    return Err(problem.clone());
                }
                if self.security.lock.locked
                    || self.security.warming
                    || VaultStore::at(self.store.root()).exists()
                {
                    return Ok(None);
                }
            }
        }
        Ok(self.host_secret_migrate(id, cx))
    }

    /// Reads one host's old entry for its migration into the vault (R3): the
    /// password is used at once and queued for the vault; the entry is deleted
    /// only after the vault holds it. A read that fails or is refused is "not
    /// saved" for now, and the entry is kept for the next use.
    fn host_secret_migrate(&mut self, id: HostId, cx: &mut Context<Self>) -> Option<SecretString> {
        match self.secrets.load_legacy_host(id) {
            Ok(Some(secret)) => {
                self.security
                    .pending_host_secrets
                    .insert(id, PendingHostSecret::Migrate(secret.clone()));
                self.security.legacy_forget.insert(id);
                self.host_secrets_flush(cx);
                Some(secret)
            }
            // Nothing saved, or a read that failed or was refused: the entry,
            // if any, is kept and read again next time.
            Ok(None) | Err(_) => None,
        }
    }

    /// Whether a form save is waiting for its password to be in the vault.
    pub(crate) fn host_form_save_pending(&self) -> bool {
        self.security.host_form_save.is_some()
            || self
                .security
                .host_job
                .as_ref()
                .is_some_and(|job| job.form.is_some())
    }

    /// Whether a form save is on its way to the vault and will finish without
    /// the user: a close waits for it, so the record its password belongs to is
    /// written first. One waiting for an unlock is the user's to finish.
    pub(crate) fn host_form_save_in_flight(&self) -> bool {
        self.security
            .host_job
            .as_ref()
            .is_some_and(|job| job.form.is_some())
            || (self.security.host_form_save.is_some() && !self.security.lock.locked)
    }

    /// Saves a form whose record remembers a newly typed password (R1): the
    /// password goes into the vault first, and the record is written only once
    /// the vault holds it. A locked vault is unlocked first.
    pub(crate) fn begin_host_form_save(
        &mut self,
        save: HostFormSave,
        secret: SecretString,
        cx: &mut Context<Self>,
    ) {
        let id = save.edit.record().id();
        // A host this machine remembered before the vault held its password
        // may still have its old entry: it is deleted once the vault holds the
        // new one, never before (R1).
        let unmigrated = self
            .book
            .connection(id)
            .is_some_and(|record| record.remembers_secret())
            && self
                .security
                .content
                .as_ref()
                .is_none_or(|content| content.host_secret_state(id) != HostSecretState::Live);
        if unmigrated {
            self.security.legacy_forget.insert(id);
        }
        self.security
            .pending_host_secrets
            .insert(id, PendingHostSecret::Set(secret));
        self.security.host_form_save = Some(save);
        if self.security_wait_for_vault(SecurityPending::HostSecrets, cx) {
            return;
        }
        self.host_secrets_flush(cx);
        cx.notify();
    }

    /// Ends a form save that could not reach the vault: the form stays open
    /// with the reason, and nothing was written.
    pub(crate) fn host_form_save_failed(&mut self, reason: &str) {
        if let Some(form) = self.security.host_form_save.take() {
            let id = form.edit.record().id();
            if matches!(
                self.security.pending_host_secrets.get(&id),
                Some(PendingHostSecret::Set(_))
            ) {
                self.security.pending_host_secrets.remove(&id);
            }
        }
        self.host_form_message(reason);
    }

    fn host_form_message(&mut self, reason: &str) {
        let message = format!("{}: {reason}", self.strings().host_secret_failed);
        self.hosts.set_message(message, true);
    }

    /// The passwords of records the book no longer remembers - deleted, or no
    /// longer remembering - leave the vault (R1). The old entry of each is
    /// deleted as well, whatever the vault holds: a password re-saved, synced
    /// or imported into the vault does not prove the old entry is gone, and
    /// this is the user's own action, asked for once per host.
    pub(crate) fn host_secrets_forget(&mut self, ids: &[HostId], cx: &mut Context<Self>) {
        let vault_known =
            self.security.content.is_some() || self.security.lock.locked || self.security.warming;
        for id in ids {
            let state = self
                .security
                .content
                .as_ref()
                .map(|content| content.host_secret_state(*id));
            let pending = self.security.pending_host_secrets.contains_key(id)
                || self
                    .security
                    .host_job
                    .as_ref()
                    .is_some_and(|job| job.changes.contains_key(id));
            let recorded =
                matches!(state, Some(HostSecretState::Live)) || (state.is_none() && vault_known);
            if recorded || pending {
                self.security
                    .pending_host_secrets
                    .insert(*id, PendingHostSecret::Remove);
            }
        }
        // A store that cannot be reached leaves an entry nobody reads, which
        // is not a reason to keep the record.
        self.host_legacy_forget(ids.to_vec(), cx);
        self.host_secrets_flush(cx);
    }

    /// Reads one AI provider's encrypted API key from the Vault (R5).
    ///
    /// Checks queued changes AND in-flight Vault jobs before `self.security.content`
    /// so prompts sent while a Vault write is running never race with stale state,
    /// and never exposes any key while the Vault is locked.
    pub(crate) fn ai_api_key(
        &self,
        provider_id: AiProviderId,
    ) -> Result<Option<SecretString>, crate::app::ai::AiVaultKeyError> {
        if self.security.lock.locked {
            return Err(crate::app::ai::AiVaultKeyError::Locked);
        }
        let waiting = self
            .security
            .pending_ai_secrets
            .get(&provider_id)
            .or_else(|| {
                self.security
                    .ai_job
                    .as_ref()
                    .and_then(|job| job.changes.get(&provider_id))
            });
        if let Some(pending) = waiting {
            return Ok(match pending {
                PendingAiSecret::Set(secret) => Some(secret.clone()),
                PendingAiSecret::Remove => None,
            });
        }
        if let Some(content) = self.security.content.as_ref() {
            return Ok(content.ai_secret(provider_id).cloned());
        }
        if let Some(problem) = &self.security.open_problem {
            return Err(crate::app::ai::AiVaultKeyError::Problem(problem.clone()));
        }
        if self.security.warming {
            return Err(crate::app::ai::AiVaultKeyError::Opening);
        }
        // If a vault file exists on disk but has not been opened in memory yet,
        // avoid claiming the key is absent.
        if VaultStore::at(self.store.root()).exists() {
            return Err(crate::app::ai::AiVaultKeyError::Opening);
        }
        Ok(None)
    }

    /// Whether an AI provider form save is waiting for unlock or sealing in the Vault.
    pub(crate) fn ai_provider_form_save_pending(&self) -> bool {
        self.security.ai_form_save.is_some()
            || self
                .security
                .ai_job
                .as_ref()
                .is_some_and(|job| job.form.is_some())
    }

    /// Whether an AI provider form save is on its way to the Vault and will finish
    /// without further user interaction (a close/quit waits for it; one waiting for
    /// a locked-Vault unlock is the user's to finish).
    pub(crate) fn ai_provider_form_save_in_flight(&self) -> bool {
        self.security
            .ai_job
            .as_ref()
            .is_some_and(|job| job.form.is_some())
            || (self.security.ai_form_save.is_some() && !self.security.lock.locked)
    }

    /// Seals an AI provider's API key change into the encrypted Vault first, and
    /// commits `ai_providers.json` only after the Vault write succeeds (R5).
    pub(crate) fn begin_ai_provider_vault_save(
        &mut self,
        form: AiProviderFormSave,
        secret: Option<SecretString>,
        cx: &mut Context<Self>,
    ) {
        let change = match secret {
            Some(secret) => PendingAiSecret::Set(secret),
            None => PendingAiSecret::Remove,
        };
        self.security.pending_ai_secrets.insert(form.id, change);
        self.security.ai_form_save = Some(form);
        if self.security_wait_for_vault(SecurityPending::AiSecrets, cx) {
            return;
        }
        self.ai_secrets_flush(cx);
        cx.notify();
    }

    /// Queues a standalone AI provider API key removal (e.g. provider deletion) for the Vault.
    pub(crate) fn ai_secret_queue(
        &mut self,
        provider_id: AiProviderId,
        secret: Option<SecretString>,
        cx: &mut Context<Self>,
    ) {
        let change = match secret {
            Some(secret) => PendingAiSecret::Set(secret),
            None => PendingAiSecret::Remove,
        };
        self.security.pending_ai_secrets.insert(provider_id, change);
        if self.security_wait_for_vault(SecurityPending::AiSecrets, cx) {
            return;
        }
        self.ai_secrets_flush(cx);
    }

    /// Tombstones the API keys of AI providers the catalog no longer wants —
    /// deleted, or no longer marked as holding a key — in a single Vault write
    /// without prompting unlock when no vault exists or the vault is locked
    /// (R4, R5).
    pub(crate) fn ai_secrets_forget(&mut self, ids: &[AiProviderId], cx: &mut Context<Self>) {
        let vault_known = self.security.content.is_some()
            || self.security.lock.locked
            || self.security.warming
            || VaultStore::at(self.store.root()).exists();
        for id in ids {
            if self
                .security
                .ai_form_save
                .as_ref()
                .is_some_and(|form| form.id == *id)
            {
                continue;
            }
            let state = self
                .security
                .content
                .as_ref()
                .map(|content| content.ai_secret_state(*id));
            let pending = self.security.pending_ai_secrets.contains_key(id)
                || self
                    .security
                    .ai_job
                    .as_ref()
                    .is_some_and(|job| job.changes.contains_key(id));
            let recorded =
                matches!(state, Some(AiSecretState::Live)) || (state.is_none() && vault_known);
            if recorded || pending {
                self.security
                    .pending_ai_secrets
                    .insert(*id, PendingAiSecret::Remove);
            }
        }
        self.ai_secrets_flush(cx);
    }

    /// Ends a pending AI provider form save that could not reach the Vault:
    /// surfaces the error on the editor (or as a Danger toast if closed) and
    /// never writes `ai_providers.json`.
    pub(crate) fn ai_provider_form_save_failed(&mut self, reason: &str, cx: &mut Context<Self>) {
        if let Some(form) = self.security.ai_form_save.take() {
            self.security.pending_ai_secrets.remove(&form.id);
            self.ai_provider_form_save_message(reason, cx);
            self.exit_after_form_save(false, cx);
        }
    }

    /// Wraps a raw Vault/unlock failure reason with `ai.save_failed` and surfaces it.
    fn ai_provider_form_save_message(&mut self, reason: &str, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        let message = copy::fill(copy::ai_for(locale).save_failed, &[("reason", reason)]);
        self.report_ai_provider_form_error(message, cx);
    }

    /// Displays an already-formatted AI provider save error in the open editor,
    /// falling back to a Danger toast if the user closed the editor meanwhile.
    pub(crate) fn report_ai_provider_form_error(
        &mut self,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.ai_provider_editor.as_mut() {
            editor.problem = Some(message);
        } else {
            self.toast(Tone::Danger, message, None, cx);
        }
    }

    /// Flushes queued AI provider API key changes into `vault.json` (v4).
    pub(crate) fn ai_secrets_flush(&mut self, cx: &mut Context<Self>) {
        if self.security.ai_job.is_some() || self.security.busy() || self.security.lock.locked {
            return;
        }
        if self.security.pending_ai_secrets.is_empty() && self.security.ai_form_save.is_none() {
            return;
        }
        let form = self.security.ai_form_save.take();
        let mut changes = std::mem::take(&mut self.security.pending_ai_secrets);
        if !VaultStore::at(self.store.root()).exists() {
            changes.retain(|_, change| matches!(change, PendingAiSecret::Set(_)));
            if changes.is_empty() {
                if let Some(form) = form {
                    let saved = match self.finish_ai_provider_form_save(form, cx) {
                        Ok(()) => true,
                        Err(message) => {
                            self.report_ai_provider_form_error(message, cx);
                            false
                        }
                    };
                    self.exit_after_form_save(saved, cx);
                }
                return;
            }
        }
        let device = self.security.device.clone();
        let writes = changes.clone();
        let edit: SecurityEdit = Box::new(move |content, _hosts, _connections| {
            for (id, change) in writes {
                match change {
                    PendingAiSecret::Set(secret) => {
                        content.set_ai_secret(id, secret, &device);
                    }
                    PendingAiSecret::Remove => {
                        content.remove_ai_secret(id);
                    }
                }
            }
            Ok(SecurityChange::Save {
                report: SecurityReport::AiSecretsSaved,
                records: Vec::new(),
            })
        });
        self.security.ai_job = Some(AiSecretsJob { changes, form });
        self.security_run_quietly(edit, cx);
    }

    /// Handles completion of an `AiSecretsJob` without disturbing `self.security.dialog`.
    fn ai_secrets_finished(
        &mut self,
        job: AiSecretsJob,
        result: SecurityResult,
        cx: &mut Context<Self>,
    ) {
        self.security.job_book = None;
        let had_form = job.form.is_some();
        let mut form_saved = false;
        match result {
            SecurityResult::Applied {
                content, previous, ..
            } => {
                if !self.security.lock.locked {
                    self.security.replace_content(Some(content));
                }
                let written = match job.form {
                    Some(form) => self.finish_ai_provider_form_save(form, cx),
                    None => Ok(()),
                };
                match written {
                    Ok(()) => {
                        form_saved = true;
                        self.publish_hub_vault_state(cx);
                    }
                    Err(message) => {
                        self.security_rollback(*previous, cx);
                        self.report_ai_provider_form_error(message, cx);
                    }
                }
            }
            SecurityResult::Refused(reason) | SecurityResult::Failed(reason) => {
                if had_form {
                    self.ai_provider_form_save_message(&reason, cx);
                } else {
                    let msg = format!("{}: {reason}", self.security_strings().vault_failed);
                    self.toast(Tone::Danger, msg, None, cx);
                }
            }
        }
        if had_form {
            self.exit_after_form_save(form_saved, cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // External MCP Client Vault v5 Secrets (R7)
    // -----------------------------------------------------------------------

    /// Reads one external MCP server's encrypted env/header secrets from the Vault (R7).
    ///
    /// Checks queued changes and in-flight jobs before `self.security.content`,
    /// and never exposes any secret while the Vault is locked.
    pub(crate) fn mcp_client_secret(
        &self,
        server_id: ExternalMcpServerId,
    ) -> Result<Option<VaultMcpClientSecretRecord>, crate::app::ai::AiVaultKeyError> {
        if self.security.lock.locked {
            return Err(crate::app::ai::AiVaultKeyError::Locked);
        }
        let waiting = self
            .security
            .pending_mcp_client_secrets
            .get(&server_id)
            .or_else(|| {
                self.security
                    .mcp_client_job
                    .as_ref()
                    .and_then(|job| job.changes.get(&server_id))
            });
        if let Some(pending) = waiting {
            return Ok(match pending {
                PendingMcpClientSecret::Set(record) => Some(record.clone()),
                PendingMcpClientSecret::Remove => None,
            });
        }
        if let Some(content) = self.security.content.as_ref() {
            return Ok(content.mcp_client_secret(server_id).cloned());
        }
        if let Some(problem) = &self.security.open_problem {
            return Err(crate::app::ai::AiVaultKeyError::Problem(problem.clone()));
        }
        if self.security.warming {
            return Err(crate::app::ai::AiVaultKeyError::Opening);
        }
        if VaultStore::at(self.store.root()).exists() {
            return Err(crate::app::ai::AiVaultKeyError::Opening);
        }
        Ok(None)
    }

    /// Seals an external MCP server's env/header secrets into the encrypted Vault v5
    /// first, and commits `mcp_clients.json` only after the Vault write succeeds (R7).
    pub(crate) fn begin_mcp_client_vault_save(
        &mut self,
        form: McpClientFormSave,
        secret: Option<VaultMcpClientSecretRecord>,
        cx: &mut Context<Self>,
    ) {
        let change = match secret {
            Some(record) if !record.is_empty() => PendingMcpClientSecret::Set(record),
            _ => PendingMcpClientSecret::Remove,
        };
        self.security
            .pending_mcp_client_secrets
            .insert(form.id, change);
        self.security.mcp_client_form_save = Some(form);
        if self.security_wait_for_vault(SecurityPending::McpClientSecrets, cx) {
            return;
        }
        self.mcp_client_secrets_flush(cx);
        cx.notify();
    }

    /// Removes stored Vault secrets for a deleted external MCP server (R7).
    pub(crate) fn mcp_client_secrets_forget(
        &mut self,
        server_id: ExternalMcpServerId,
        cx: &mut Context<Self>,
    ) {
        let vault_known = self.security.content.is_some()
            || self.security.lock.locked
            || self.security.warming
            || VaultStore::at(self.store.root()).exists();
        let has_in_memory = self
            .security
            .content
            .as_ref()
            .is_some_and(|c| c.mcp_client_secret(server_id).is_some())
            || self
                .security
                .pending_mcp_client_secrets
                .contains_key(&server_id)
            || self
                .security
                .mcp_client_job
                .as_ref()
                .is_some_and(|job| job.changes.contains_key(&server_id));
        if has_in_memory || (self.security.content.is_none() && vault_known) {
            self.security
                .pending_mcp_client_secrets
                .insert(server_id, PendingMcpClientSecret::Remove);
            self.mcp_client_secrets_flush(cx);
        }
    }

    /// Ends a pending external MCP form save that could not reach the Vault.
    pub(crate) fn ext_mcp_form_save_failed(&mut self, reason: &str, cx: &mut Context<Self>) {
        if let Some(form) = self.security.mcp_client_form_save.take() {
            self.security.pending_mcp_client_secrets.remove(&form.id);
            self.report_ext_mcp_form_error(reason.to_owned(), cx);
        }
    }

    /// Flushes queued external MCP client env/header secret changes into `vault.json` (v5).
    pub(crate) fn mcp_client_secrets_flush(&mut self, cx: &mut Context<Self>) {
        if self.security.mcp_client_job.is_some()
            || self.security.busy()
            || self.security.lock.locked
        {
            return;
        }
        if self.security.pending_mcp_client_secrets.is_empty()
            && self.security.mcp_client_form_save.is_none()
        {
            return;
        }
        let form = self.security.mcp_client_form_save.take();
        let mut changes = std::mem::take(&mut self.security.pending_mcp_client_secrets);
        if !VaultStore::at(self.store.root()).exists() {
            changes.retain(|_, change| matches!(change, PendingMcpClientSecret::Set(_)));
            if changes.is_empty() {
                if let Some(form) = form
                    && let Err(message) = self.finish_ext_mcp_form_save(form, cx)
                {
                    self.report_ext_mcp_form_error(message, cx);
                }
                return;
            }
        }
        let writes = changes.clone();
        let edit: SecurityEdit = Box::new(move |content, _hosts, _connections| {
            for (id, change) in writes {
                match change {
                    PendingMcpClientSecret::Set(record) => {
                        content.set_mcp_client_secret(id, record);
                    }
                    PendingMcpClientSecret::Remove => {
                        content.remove_mcp_client_secret(id);
                    }
                }
            }
            Ok(SecurityChange::Save {
                report: SecurityReport::McpClientSecretsSaved,
                records: Vec::new(),
            })
        });
        self.security.mcp_client_job = Some(McpClientSecretsJob { changes, form });
        self.security_run_quietly(edit, cx);
    }

    fn mcp_client_secrets_finished(
        &mut self,
        job: McpClientSecretsJob,
        result: SecurityResult,
        cx: &mut Context<Self>,
    ) {
        self.security.job_book = None;
        let had_form = job.form.is_some();
        match result {
            SecurityResult::Applied {
                content, previous, ..
            } => {
                if !self.security.lock.locked {
                    self.security.replace_content(Some(content));
                }
                let written = match job.form {
                    Some(form) => self.finish_ext_mcp_form_save(form, cx),
                    None => Ok(()),
                };
                match written {
                    Ok(()) => {
                        self.publish_hub_vault_state(cx);
                    }
                    Err(message) => {
                        self.security_rollback(*previous, cx);
                        self.report_ext_mcp_form_error(message, cx);
                    }
                }
            }
            SecurityResult::Refused(reason) | SecurityResult::Failed(reason) => {
                if had_form {
                    self.report_ext_mcp_form_error(reason, cx);
                } else {
                    let msg = format!("{}: {reason}", self.security_strings().vault_failed);
                    self.toast(Tone::Danger, msg, None, cx);
                }
            }
        }
        cx.notify();
    }

    /// Starts the one job that writes every waiting host password change, when
    /// the vault is free and open. A busy vault takes them after its job, a
    /// locked one after its unlock.
    pub(crate) fn host_secrets_flush(&mut self, cx: &mut Context<Self>) {
        if self.security.host_job.is_some() || self.security.busy() || self.security.lock.locked {
            return;
        }
        if self.security.pending_host_secrets.is_empty() && self.security.host_form_save.is_none() {
            return;
        }
        let form = self.security.host_form_save.take();
        let mut changes = std::mem::take(&mut self.security.pending_host_secrets);
        if form.is_none() && !VaultStore::at(self.store.root()).exists() {
            // Without a vault a deletion has nothing to delete; only a
            // password to keep creates one.
            changes.retain(|_, change| {
                matches!(
                    change,
                    PendingHostSecret::Set(_) | PendingHostSecret::Migrate(_)
                )
            });
            if changes.is_empty() {
                return;
            }
        }
        let device = self.security.device.clone();
        let records: Vec<ConnectionRecord> = form
            .as_ref()
            .map(|form| form.edit.record())
            .into_iter()
            .collect();
        let writes = changes.clone();
        let edit: SecurityEdit = Box::new(move |content, _hosts, _connections| {
            for (id, change) in writes {
                match change {
                    PendingHostSecret::Set(secret) => {
                        content.set_host_secret(id, secret, &device);
                    }
                    // The vault opened for this job is the one a sync may
                    // have written since the old entry was read: a record it
                    // holds, live or deleted, stands.
                    PendingHostSecret::Migrate(secret) => {
                        if content.host_secret_state(id) == HostSecretState::Absent {
                            content.set_host_secret(id, secret, &device);
                        }
                    }
                    PendingHostSecret::Remove => {
                        content.remove_host_secret(id);
                    }
                }
            }
            Ok(SecurityChange::Save {
                report: SecurityReport::HostSecretsSaved,
                records,
            })
        });
        self.security.host_job = Some(HostSecretsJob { changes, form });
        self.security_run_quietly(edit, cx);
    }

    /// Takes in what one host password job did. A form that waited writes its
    /// record now; a record that cannot be written puts the vault back, so the
    /// vault and the host file never disagree (R1). Old entries whose
    /// passwords the vault now holds are deleted (R3).
    fn host_secrets_finished(
        &mut self,
        job: HostSecretsJob,
        result: SecurityResult,
        cx: &mut Context<Self>,
    ) {
        self.security.job_book = None;
        let had_form = job.form.is_some();
        let mut form_saved = false;
        match result {
            SecurityResult::Applied {
                content, previous, ..
            } => {
                let migrated: Vec<HostId> = self
                    .security
                    .legacy_forget
                    .iter()
                    .copied()
                    .filter(|id| content.host_secret_state(*id) == HostSecretState::Live)
                    .collect();
                if !self.security.lock.locked {
                    self.security.replace_content(Some(content));
                }
                let written = match job.form {
                    Some(form) => self.finish_host_form_save(form, cx),
                    None => Ok(()),
                };
                match written {
                    Ok(()) => {
                        form_saved = true;
                        self.host_legacy_forget(migrated, cx);
                        self.publish_hub_vault_state(cx);
                    }
                    Err(reason) => {
                        self.security_rollback(*previous, cx);
                        self.host_form_message(&reason);
                    }
                }
            }
            SecurityResult::Refused(reason) | SecurityResult::Failed(reason) => {
                // Nothing was written: a migrated password stays in its old
                // entry, and a form keeps what was typed.
                if had_form {
                    self.host_form_message(&reason);
                } else {
                    self.security_set_notice(
                        Tone::Danger,
                        format!("{}: {reason}", self.security_strings().vault_failed),
                        cx,
                    );
                }
            }
        }
        if had_form {
            // A close that waited for this form goes now, or is called off
            // so the reason can be read.
            self.exit_after_form_save(form_saved, cx);
        }
        cx.notify();
    }

    /// What runs once a vault job ended: a backup import that waited for it
    /// first, else the host passwords that waited, else a sync that waited.
    fn security_job_idle(&mut self, cx: &mut Context<Self>) {
        self.security_job_idle_with(true, cx);
    }

    fn security_job_idle_with(&mut self, reconcile_trust: bool, cx: &mut Context<Self>) {
        if !self.security.busy
            && let Some(task) = self.security.import_waiting.take()
        {
            task(self, cx);
            return;
        }
        self.host_secrets_flush(cx);
        self.ai_secrets_flush(cx);
        self.mcp_client_secrets_flush(cx);
        if reconcile_trust {
            self.security_reconcile_trust(cx);
        }
        if !self.security.busy {
            self.resume_sync_after_vault_job(cx);
        }
    }

    /// Marks a sync job as running, or ends the mark: while it holds, no vault
    /// job starts. Ending it does not flush the host passwords that waited;
    /// the sync's finish does, after its vault re-read started, so they are
    /// written onto what the sync left (R4).
    pub(crate) fn security_set_sync_writing(&mut self, writing: bool) {
        self.security.sync_writing = writing;
    }

    /// Runs `task` - a backup import that writes the vault file itself - once
    /// no vault job runs: now, or when the running one ends. A later request
    /// replaces one that still waits. Returns whether it waits.
    pub(crate) fn security_when_no_job(
        &mut self,
        task: VaultWriterTask,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.security.busy {
            self.security.import_waiting = Some(task);
            return true;
        }
        task(self, cx);
        false
    }

    /// Marks a backup import as writing the vault, or ends the mark: while
    /// it holds, no vault job starts, and the host passwords that waited are
    /// written once it ends.
    pub(crate) fn security_set_import_writing(&mut self, writing: bool, cx: &mut Context<Self>) {
        self.security.import_writing = writing;
        if !writing {
            self.host_secrets_flush(cx);
            self.ai_secrets_flush(cx);
            self.mcp_client_secrets_flush(cx);
        }
    }

    /// Whether a vault job runs now (the start-up open does not count).
    pub(crate) fn security_job_running(&self) -> bool {
        self.security.busy
    }

    /// Why the vault's records cannot be read now, when they cannot: what a
    /// writer that needs them (a backup export sealing host passwords) says
    /// instead of reading the file behind the lock. `None` when they can, or
    /// when this machine has no vault.
    pub(crate) fn vault_unreadable_reason(&self) -> Option<String> {
        if self.security.content.is_some() || !VaultStore::at(self.store.root()).exists() {
            return None;
        }
        Some(
            self.security
                .open_problem
                .clone()
                .unwrap_or_else(|| self.security_strings().lock_state_locked.to_owned()),
        )
    }

    /// Deletes the old entries of hosts the saved vault now holds, after any
    /// successful job: a deletion that failed earlier is tried again here.
    fn host_legacy_cleanup(&mut self, content: &VaultContent, cx: &mut Context<Self>) {
        let migrated: Vec<HostId> = self
            .security
            .legacy_forget
            .iter()
            .copied()
            .filter(|id| content.host_secret_state(*id) == HostSecretState::Live)
            .collect();
        self.host_legacy_forget(migrated, cx);
    }

    /// Deletes these hosts' old entries off the UI thread (a deletion may wait
    /// on the system's own prompt). One that fails is kept for the next try;
    /// the connection it served was never affected.
    pub(crate) fn host_legacy_forget(&mut self, ids: Vec<HostId>, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        for id in &ids {
            self.security.legacy_forget.remove(id);
        }
        let secrets = self.secrets.clone();
        let work = cx.background_executor().spawn(async move {
            ids.into_iter()
                .filter(|id| secrets.forget_legacy_host(*id).is_err())
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let failed = work.await;
            if failed.is_empty() {
                return;
            }
            let _ = this.update(cx, |view, _cx| {
                view.security.legacy_forget.extend(failed);
            });
        })
        .detach();
    }

    /// What a batch run reads remembered passwords from, besides the vault
    /// copy: the changes not written yet, and whether a host the vault does not
    /// know may have its old entry read.
    pub(crate) fn batch_remembered(&self) -> (BTreeMap<HostId, Option<SecretString>>, bool) {
        let mut pending = BTreeMap::new();
        let in_flight = self
            .security
            .host_job
            .iter()
            .flat_map(|job| job.changes.iter());
        for (id, change) in in_flight.chain(self.security.pending_host_secrets.iter()) {
            let answer = match change {
                // A locked window hands out no password, not even one still
                // waiting for the vault.
                PendingHostSecret::Set(_) | PendingHostSecret::Migrate(_)
                    if self.security.lock.locked =>
                {
                    continue;
                }
                PendingHostSecret::Set(secret) | PendingHostSecret::Migrate(secret) => {
                    Some(secret.clone())
                }
                PendingHostSecret::Remove => None,
            };
            pending.insert(*id, answer);
        }
        let legacy = match self.security.content {
            Some(_) => true,
            None => {
                !self.security.lock.locked
                    && !self.security.warming
                    && self.security.open_problem.is_none()
                    && !VaultStore::at(self.store.root()).exists()
            }
        };
        (pending, legacy)
    }

    /// Keeps the passwords a started batch run will read from old entries.
    pub(crate) fn batch_started_with(&mut self, migrations: crate::app::batch::BatchMigrations) {
        self.security.batch_migrations = Some(migrations);
    }

    /// Moves what the ended batch run read from old entries into the vault, as
    /// one job, and deletes those entries once it is saved (R3).
    pub(crate) fn batch_finished_migrations(&mut self, cx: &mut Context<Self>) {
        let Some(migrations) = self.security.batch_migrations.take() else {
            return;
        };
        let read = match migrations.lock() {
            Ok(mut read) => std::mem::take(&mut *read),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        };
        for (id, secret) in read {
            let known =
                self.security.content.as_ref().is_some_and(|content| {
                    content.host_secret_state(id) != HostSecretState::Absent
                });
            let remembers = self
                .book
                .connection(id)
                .is_some_and(|record| record.remembers_secret());
            if known || !remembers || self.security.pending_host_secrets.contains_key(&id) {
                continue;
            }
            self.security
                .pending_host_secrets
                .insert(id, PendingHostSecret::Migrate(secret));
            self.security.legacy_forget.insert(id);
        }
        self.host_secrets_flush(cx);
    }
}
// ---------------------------------------------------------------------------
// What the tests read and drive
// ---------------------------------------------------------------------------

#[cfg(test)]
impl ShelluneView {
    /// Holds (or releases) the finish of the next vault job, so the busy state
    /// the window draws while work is in flight can be asserted.
    pub fn security_hold_finish_for_test(&mut self, hold: bool) {
        self.security.hold_finish = hold;
    }

    /// Lets a held job finish, and applies what it did.
    pub fn security_release_finish_for_test(&mut self, cx: &mut Context<Self>) {
        self.security.hold_finish = false;
        if let Some(result) = self.security.held.take() {
            self.security_finished(result, cx);
        }
    }

    /// Holds (or releases) the finish of the next system verification prompt.
    pub fn security_hold_verify_for_test(&mut self, hold: bool) {
        self.security.hold_verify = hold;
    }

    /// Lets a held system verification finish, applying its answer.
    pub fn security_release_verify_for_test(&mut self, cx: &mut Context<Self>) {
        self.security.hold_verify = false;
        if let Some((epoch, answer)) = self.security.held_verify.take() {
            self.security_verify_finished(epoch, answer, cx);
        }
    }

    /// Holds (or releases) the finish of `vault_open_quietly` for deterministic warming tests.
    pub fn security_hold_open_for_test(&mut self, hold: bool) {
        self.security.hold_open = hold;
    }

    /// Lets a held `vault_open_quietly` finish, applying its result if its epoch is still valid.
    pub fn security_release_open_for_test(&mut self, cx: &mut Context<Self>) {
        self.security.hold_open = false;
        if let Some((epoch, opened)) = self.security.held_open.take() {
            self.vault_open_quietly_finished(epoch, opened, cx);
        }
    }

    /// Returns the vault list scroll handle for tests verifying independent master-detail scroll.
    pub fn security_list_scroll_for_test(&self) -> ScrollHandle {
        self.security.list_scroll.0.borrow().base_handle.clone()
    }

    /// Returns the name of the currently opened detail record, if any, for tests.
    pub fn security_detail_name_for_test(&self) -> Option<String> {
        let vault = self.security.content.as_ref()?;
        match self.security.detail? {
            SecurityRecord::Key(id) => vault.key(id).map(|r| r.meta().name().to_owned()),
            SecurityRecord::Credential(id) => {
                vault.credential(id).map(|r| r.meta().name().to_owned())
            }
        }
    }

    /// Triggers a background vault re-read (`warming = true`) for tests.
    pub fn security_reread_for_test(&mut self, cx: &mut Context<Self>) {
        self.vault_reread(cx);
    }

    /// Keeps the passwords alone, or shows every record, as the filter menu does.
    #[cfg(test)]
    pub(crate) fn security_filter_passwords_for_test(&mut self, on: bool, cx: &mut Context<Self>) {
        let filter = if on {
            SecurityFilter::Credentials
        } else {
            SecurityFilter::All
        };
        self.security_set_filter(filter, cx);
    }

    /// Locks the vault immediately for tests.
    pub fn security_lock_now_for_test(&mut self, cx: &mut Context<Self>) {
        self.security_lock_now(cx);
    }

    /// Starts an independent verification prompt (`security_begin_always`) for concurrent-prompt tests.
    pub fn security_begin_always_for_test(&mut self, cx: &mut Context<Self>) {
        self.security_begin_always(Vec::new(), cx);
    }

    /// Reads the open dialog's `name` field text, when present, for tests.
    pub fn security_dialog_name_for_test(&self, cx: &App) -> Option<String> {
        dialog_name(self.security.dialog.as_ref()?).map(|field| field.read(cx).text().to_owned())
    }

    pub(crate) fn security_pem_area_for_test(&self) -> Option<Entity<TextArea>> {
        dialog_pem(self.security.dialog.as_ref()?).cloned()
    }

    pub(crate) fn security_password_input_for_test(&self, cx: &App) -> Option<String> {
        let SecurityDialog::Credential(form) = self.security.dialog.as_ref()? else {
            return None;
        };
        Some(form.secret.read(cx).text().to_owned())
    }

    /// Reads the open import dialog's `pem` field text, when present, for tests.
    pub fn security_dialog_pem_for_test(&self, cx: &App) -> Option<String> {
        dialog_pem(self.security.dialog.as_ref()?).map(|field| field.read(cx).text().to_owned())
    }

    /// Whether a vault detail card is currently open.
    pub fn security_detail_open_for_test(&self) -> bool {
        self.security.detail.is_some()
    }

    /// The live keys of the vault: their identity, name and fingerprint.
    pub fn security_keys_for_test(&self) -> Vec<(KeyId, String, String)> {
        self.security
            .content
            .as_ref()
            .map(|vault| {
                vault
                    .keys()
                    .filter(|record| record.meta().is_live())
                    .map(|record| {
                        (
                            record.meta().id(),
                            record.meta().name().to_owned(),
                            record.meta().fingerprint().to_owned(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The live shared passwords of the vault: their identity and name.
    pub fn security_credentials_for_test(&self) -> Vec<(CredentialId, String)> {
        self.security
            .content
            .as_ref()
            .map(|vault| {
                vault
                    .credentials()
                    .filter(|record| record.meta().is_live())
                    .map(|record| (record.meta().id(), record.meta().name().to_owned()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The password of one shared credential, for the assertions that follow a
    /// connection's credential to the value it really signs in with.
    pub fn security_credential_password_for_test(&self, id: CredentialId) -> Option<String> {
        self.security
            .content
            .as_ref()
            .and_then(|vault| vault.credential(id))
            .and_then(|record| record.secret())
            .map(|secret| secret.expose().to_owned())
    }

    /// The one-time private key body a connection would receive, by identity.
    pub fn security_key_body_for_test(&self, id: KeyId) -> Option<String> {
        self.security
            .content
            .as_ref()
            .and_then(|vault| vault.key(id))
            .and_then(|record| record.private_key())
            .map(|secret| secret.expose().to_owned())
    }

    /// The notice of the last operation, and whether it refused or failed.
    pub fn security_notice_for_test(&self) -> Option<(String, bool)> {
        self.security
            .notice
            .as_ref()
            .map(|(tone, text)| (text.clone(), matches!(tone, Tone::Danger | Tone::Warning)))
    }

    /// The refusal drawn inside the open dialog, when one is.
    pub fn security_dialog_refusal_for_test(&self) -> Option<String> {
        match self.security.dialog.as_ref() {
            Some(SecurityDialog::ImportKey { refusal, .. })
            | Some(SecurityDialog::GenerateKey { refusal, .. })
            | Some(SecurityDialog::EditKey { refusal, .. })
            | Some(SecurityDialog::ExportKey { refusal, .. })
            | Some(SecurityDialog::RotateKey { refusal, .. })
            | Some(SecurityDialog::Credential(credentials::Form { refusal, .. }))
            | Some(SecurityDialog::DeleteRecord { refusal, .. })
            | Some(SecurityDialog::DeleteTrust { refusal, .. }) => refusal.clone(),
            _ => None,
        }
    }

    /// Whether a vault job is in flight.
    pub fn security_busy_for_test(&self) -> bool {
        self.security.busy()
    }

    /// The unlocked vault itself, for the assertions that follow a connection's
    /// credentials all the way to the body it would sign with.
    pub fn security_content_clone_for_test(&self) -> Option<VaultContent> {
        self.security.content.clone()
    }

    /// Fills the open import dialog the way a paste would, with text a test
    /// cannot type through the keyboard path.
    pub fn security_fill_import_for_test(
        &mut self,
        pem: &str,
        passphrase: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(SecurityDialog::ImportKey {
            pem: pem_field,
            passphrase: pass_field,
            name: name_field,
            ..
        }) = self.security.dialog.as_ref()
        {
            let pem_field = pem_field.clone();
            let pass_field = pass_field.clone();
            let name_field = name_field.clone();
            pem_field.update(cx, |area, cx| area.replace_all(pem, cx));
            pass_field.update(cx, |field, cx| field.set_text(passphrase, cx));
            name_field.update(cx, |field, cx| field.set_text(name, cx));
        }
        cx.notify();
    }

    /// Hands the window a scripted verifier, so a test states the answers the
    /// system would give without ever raising a real prompt (R3, R4).
    pub fn security_set_authenticator_for_test(
        &mut self,
        authenticator: std::sync::Arc<dyn BiometricAuthenticator>,
    ) {
        self.security.lock.authenticator = authenticator;
    }

    /// Turns the device's biometric protection on with a policy and an idle
    /// time, the way the lock page does, and locks the vault as a start under
    /// that protection would (R3).
    pub fn security_enable_lock_for_test(
        &mut self,
        policy: LockPolicy,
        idle_minutes: u16,
        cx: &mut Context<Self>,
    ) {
        self.security.lock.settings = SecuritySettings {
            policy,
            idle_lock_minutes: Some(idle_minutes),
            biometric_unlock: Some(true),
        };
        SecurityStore::at(self.store.root())
            .save(&self.security.lock.settings)
            .expect("the lock settings are written");
        self.security_lock_now(cx);
    }

    /// Whether the vault of this device is locked right now.
    pub fn security_locked_for_test(&self) -> bool {
        self.security.lock.locked
    }

    /// Whether a local master passphrase is configured on this device.
    pub fn security_local_master_configured_for_test(&self) -> bool {
        self.security.lock.local_master_configured
    }

    /// Whether the vault lock policy is currently engaged.
    pub fn security_lock_engaged_for_test(&self) -> bool {
        self.security.lock.engaged()
    }

    /// Snapshot of the trust book mirrored inside the open vault, when open.
    pub fn security_vault_trust_snapshot_for_test(&self) -> Option<shellune_storage::HostTrust> {
        self.security
            .content
            .as_ref()
            .map(|vault| vault.trust().clone())
    }

    /// The currently selected key kind in an open GenerateKey/RotateKey dialog.
    pub fn security_generate_kind_for_test(&self) -> Option<keys_api::ManagedKeyKind> {
        match self.security.dialog.as_ref()? {
            SecurityDialog::GenerateKey { kind, .. } | SecurityDialog::RotateKey { kind, .. } => {
                Some(*kind)
            }
            _ => None,
        }
    }

    /// Injects a target path for the next `security_prompt_export_path` call in tests.
    pub fn security_set_export_prompt_path_for_test(&mut self, path: PathBuf) {
        self.security.export_prompt_path = Some(path);
    }

    /// Whether an in-memory local unseal secret is currently cached.
    pub fn security_has_local_unseal_secret_for_test(&self) -> bool {
        self.security.local_unseal_secret.is_some()
    }

    /// Whether `trust_sync_dirty` still marks local trust entries awaiting Vault reconciliation.
    pub fn security_trust_sync_dirty_for_test(&self) -> bool {
        self.security.trust_sync_dirty
    }

    /// Re-runs the start-up decision about the lock, as a relaunch would, so
    /// a test can change the verifier first and watch what a machine like
    /// that would really do (R3, R4).
    pub fn security_relaunch_for_test(&mut self, cx: &mut Context<Self>) {
        *self.hub_vault.borrow_mut() = crate::app::hub::SharedVaultState::default();
        self.security.vault_epoch = self.security.vault_epoch.wrapping_add(1);
        self.security.warming = false;
        self.security.replace_content(None);
        self.security.lock.locked = false;
        self.vault_warm(cx);
    }

    /// The biometric switch as it stands on this device.
    pub fn security_biometric_for_test(&self) -> bool {
        self.security.lock.settings.biometric_unlock == Some(true)
    }

    /// Unlocks the vault the way the page's button does: one system
    /// verification, then the file opens.
    pub fn security_unlock_for_test(&mut self, cx: &mut Context<Self>) {
        self.security_begin(Vec::new(), cx);
    }

    /// The rows of the host-trust page: host, port, algorithm, fingerprint and
    /// whether the vault holds the record.
    pub fn security_trust_rows_for_test(
        &self,
        _cx: &App,
    ) -> Vec<(String, u16, String, String, bool)> {
        self.visible_trust_rows()
            .iter()
            .map(|row| row.test_values())
            .collect()
    }

    /// Addresses currently stored in the vault.
    pub fn security_vault_trust_for_test(&self) -> Vec<(String, u16)> {
        self.security
            .content
            .as_ref()
            .map(|vault| {
                vault
                    .trust()
                    .entries()
                    .iter()
                    .map(|entry| (entry.host().to_owned(), entry.port()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Changes the lock policy the way the page does, without locking what is
    /// already open: a test of the per-operation gate starts from an unlocked
    /// vault (R3).
    pub fn security_lock_settings_for_test(&mut self, policy: LockPolicy, cx: &mut Context<Self>) {
        self.security.lock.settings.policy = policy;
        self.security.lock.settings.biometric_unlock = Some(true);
        SecurityStore::at(self.store.root())
            .save(&self.security.lock.settings)
            .expect("the lock settings are written");
        self.publish_hub_vault_state(cx);
        cx.notify();
    }

    /// Shows the password of one record behind the lock's gate, as the card's
    /// button does.
    pub fn security_reveal_for_test(&mut self, credential: CredentialId, cx: &mut Context<Self>) {
        self.security_reveal(credential, cx);
    }

    /// Hides the shown password again, as the card's own button does.
    pub fn security_hide_password_for_test(&mut self, cx: &mut Context<Self>) {
        self.security.revealed = false;
        cx.notify();
    }

    /// Whether the detail card is showing a password.
    pub fn security_password_shown_for_test(&self) -> bool {
        self.security.revealed
    }

    /// Whether the one-shot sensitive-operation grant flag is currently set.
    pub fn security_operation_granted_for_test(&self) -> bool {
        self.security.operation_granted
    }

    /// The saved sync passphrase, the one secret a vault backup and a
    /// passwordless WebDAV share (R9).
    pub fn saved_sync_passphrase_for_test(&self) -> Option<SecretString> {
        self.saved_sync_passphrase()
    }

    /// Configured idle lock timeout in minutes, for multi-window sync tests.
    pub fn security_idle_lock_minutes_for_test(&self) -> Option<u16> {
        self.security.lock.settings.idle_lock_minutes
    }

    /// Whether an idle auto-lock timer deadline is currently armed on this window.
    pub fn security_has_idle_deadline_for_test(&self) -> bool {
        self.security.lock.idle_deadline.is_some()
    }

    /// Sets the idle lock timeout through the real save & broadcast path, for tests.
    pub fn security_set_idle_minutes_for_test(
        &mut self,
        minutes: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.security_set_idle_minutes(minutes, cx)
    }

    /// Writes a host password into the Vault via the real `host_secrets_flush` ->
    /// `host_secrets_finished` path, for multi-window sync tests.
    pub fn security_save_host_password_for_test(
        &mut self,
        id: HostId,
        secret: &str,
        cx: &mut Context<Self>,
    ) {
        self.security
            .pending_host_secrets
            .insert(id, PendingHostSecret::Set(SecretString::new(secret)));
        self.host_secrets_flush(cx);
    }

    /// Writes an AI provider key into the Vault via the real `ai_secrets_flush` ->
    /// `ai_secrets_finished` path, for multi-window sync tests.
    pub fn security_save_ai_key_for_test(
        &mut self,
        id: shellune_core::AiProviderId,
        secret: &str,
        cx: &mut Context<Self>,
    ) {
        self.security
            .pending_ai_secrets
            .insert(id, PendingAiSecret::Set(SecretString::new(secret)));
        self.ai_secrets_flush(cx);
    }
}

// ---------------------------------------------------------------------------
// Field pickers of the dialog, so one draw can name any variant's fields
// without matching the whole enum again.
// ---------------------------------------------------------------------------

/// Everything the open dialog's fields hold, as owned values, so a submit can
/// decide on them without borrowing the dialog it is about to change.
enum DialogSnapshot {
    Import {
        pem: SecretString,
        passphrase: SecretString,
        name: String,
    },
    Generate {
        kind: keys_api::ManagedKeyKind,
        name: String,
        comment: String,
    },
    EditKey {
        key: Arc<ManagedKeyMeta>,
        name: String,
        comment: String,
    },
    Export,
    Rotate {
        previous: KeyId,
        version: VaultRecordVersion,
        kind: keys_api::ManagedKeyKind,
        name: String,
        moving: Vec<HostId>,
        retire: bool,
    },
    DeleteRecord,
    NewCredential {
        name: String,
        user: String,
        password: SecretString,
    },
    EditCredential {
        credential: CredentialId,
        version: VaultRecordVersion,
        name: String,
        user: String,
        password: SecretString,
    },
    DeleteTrust(trust::Review),
    KnownHosts,
    TrustDetails,
    SetupLocalMaster {
        passphrase: String,
        confirm: String,
    },
    UnlockLocalMaster {
        passphrase: String,
    },
    ChangeLocalMaster {
        current: String,
        next: String,
        confirm: String,
    },
    DisableLocalMaster {
        current: String,
    },
    ResetLocalMaster {
        confirmed: bool,
    },
    BiometricRisk,
}

/// Reads the open dialog's fields into owned values.
fn security_dialog_snapshot(dialog: Option<&SecurityDialog>, cx: &App) -> Option<DialogSnapshot> {
    let text = |field: &Entity<TextField>| field.read(cx).text().to_owned();
    Some(match dialog? {
        SecurityDialog::ImportKey {
            pem,
            passphrase,
            name,
            ..
        } => DialogSnapshot::Import {
            pem: SecretString::new(pem.read(cx).text()),
            passphrase: SecretString::new(passphrase.read(cx).text()),
            name: text(name).trim().to_owned(),
        },
        SecurityDialog::GenerateKey {
            kind,
            name,
            comment,
            ..
        } => DialogSnapshot::Generate {
            kind: *kind,
            name: text(name).trim().to_owned(),
            comment: text(comment).trim().to_owned(),
        },
        SecurityDialog::EditKey {
            key, name, comment, ..
        } => DialogSnapshot::EditKey {
            key: key.clone(),
            name: text(name).trim().to_owned(),
            comment: text(comment).trim().to_owned(),
        },
        SecurityDialog::ExportKey { .. } => DialogSnapshot::Export,
        SecurityDialog::RotateKey {
            previous,
            kind,
            name,
            hosts,
            retire,
            ..
        } => DialogSnapshot::Rotate {
            previous: *previous,
            kind: *kind,
            name: text(name).trim().to_owned(),
            version: hosts.version.clone(),
            moving: hosts.moving(),
            retire: *retire,
        },
        SecurityDialog::DeleteRecord { .. } => DialogSnapshot::DeleteRecord,
        SecurityDialog::Credential(form) => form.snapshot(cx),
        SecurityDialog::DeleteTrust { review, .. } => DialogSnapshot::DeleteTrust(review.clone()),
        SecurityDialog::KnownHosts(_) => DialogSnapshot::KnownHosts,
        SecurityDialog::TrustDetails { .. } => DialogSnapshot::TrustDetails,
        SecurityDialog::SetupLocalMaster {
            passphrase,
            confirm,
            ..
        } => DialogSnapshot::SetupLocalMaster {
            passphrase: text(passphrase),
            confirm: text(confirm),
        },
        SecurityDialog::UnlockLocalMaster { passphrase, .. } => DialogSnapshot::UnlockLocalMaster {
            passphrase: text(passphrase),
        },
        SecurityDialog::ChangeLocalMaster {
            current,
            next,
            confirm,
            ..
        } => DialogSnapshot::ChangeLocalMaster {
            current: text(current),
            next: text(next),
            confirm: text(confirm),
        },
        SecurityDialog::DisableLocalMaster { current, .. } => DialogSnapshot::DisableLocalMaster {
            current: text(current),
        },
        SecurityDialog::ResetLocalMaster { confirmed, .. } => DialogSnapshot::ResetLocalMaster {
            confirmed: *confirmed,
        },
        SecurityDialog::BiometricRisk => DialogSnapshot::BiometricRisk,
    })
}

fn dialog_pem(dialog: &SecurityDialog) -> Option<&Entity<TextArea>> {
    match dialog {
        SecurityDialog::ImportKey { pem, .. } => Some(pem),
        _ => None,
    }
}

fn dialog_passphrase(dialog: &SecurityDialog) -> Option<&Entity<TextField>> {
    match dialog {
        SecurityDialog::ImportKey { passphrase, .. } => Some(passphrase),
        SecurityDialog::ExportKey { passphrase, .. } => Some(passphrase),
        _ => None,
    }
}

fn dialog_confirm(dialog: &SecurityDialog) -> Option<&Entity<TextField>> {
    match dialog {
        SecurityDialog::ExportKey { confirm, .. } => Some(confirm),
        _ => None,
    }
}

fn dialog_name(dialog: &SecurityDialog) -> Option<&Entity<TextField>> {
    match dialog {
        SecurityDialog::ImportKey { name, .. }
        | SecurityDialog::GenerateKey { name, .. }
        | SecurityDialog::EditKey { name, .. }
        | SecurityDialog::RotateKey { name, .. } => Some(name),
        SecurityDialog::Credential(form) => Some(&form.name),
        _ => None,
    }
}

fn dialog_comment(dialog: &SecurityDialog) -> Option<&Entity<TextField>> {
    match dialog {
        SecurityDialog::GenerateKey { comment, .. } | SecurityDialog::EditKey { comment, .. } => {
            Some(comment)
        }
        _ => None,
    }
}

/// The banner a dialog's refusal is drawn as.
fn security_refusal_banner(reason: String, metrics: Metrics) -> Div {
    components::banner(Tone::Warning, metrics)
        .debug_selector(|| "security.dialog.refusal".to_owned())
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .child(SharedString::from(reason))
}

/// A checkbox row whose id is built at draw time, for the rows whose set is
/// the data (the generator's character classes).
///
/// The same shape as [`components::checkbox`], which asks for a static id.
fn security_check(
    id: String,
    label: impl Into<SharedString>,
    checked: bool,
    metrics: Metrics,
    cx: &mut Context<ShelluneView>,
    on_click: impl Fn(&mut ShelluneView, &mut Context<ShelluneView>) + 'static,
) -> Stateful<Div> {
    let selector = id.clone();
    let hover = theme::swatch(palette::TEXT_PRIMARY);
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector.clone())
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.scale(spacing::TIGHT))
        .cursor_pointer()
        .text_size(metrics.label_size())
        .text_color(theme::swatch(if checked {
            palette::TEXT_PRIMARY
        } else {
            palette::TEXT_SECONDARY
        }))
        .hover(move |style| style.text_color(hover))
        .child(components::checkbox_box(checked, metrics))
        .child(label.into())
        .on_click(cx.listener(move |this, _event, _window, cx| on_click(this, cx)))
}

/// Extracts the Win32 parent `HWND` for Windows Hello consent parenting so a
/// verification prompt triggered from a background thread stays parented to
/// this application window. Returns `None` in tests (where GPUI test windows
/// have no OS window handle) and on non-Windows platforms.
#[cfg(all(target_os = "windows", not(test)))]
fn security_parent_hwnd(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

#[cfg(not(all(target_os = "windows", not(test))))]
fn security_parent_hwnd(_window: &Window) -> Option<isize> {
    None
}

// ---------------------------------------------------------------------------
// The vault job, off the UI thread
// ---------------------------------------------------------------------------

/// The ways a save of this machine's vault keeps itself openable: the local
/// unseal secret (or an in-memory `local_secret` from local master passphrase /
/// macOS `BiometryProtectedEntry` so saves never write a plaintext
/// `AppSecret::VaultLocalUnseal` back into the OS keyring), plus every passphrase
/// wrap the file already carries whose secret the system store can still hand over
/// (R4).
pub(super) fn vault_unseal_sources_with_local(
    store: &VaultStore,
    secrets: &dyn SecretStore,
    local_secret: Option<&SecretString>,
) -> Vec<UnsealSource> {
    let mut sources = vec![match local_secret {
        Some(secret) => UnsealSource::LocalSecret(secret.clone()),
        None => UnsealSource::LocalMachine,
    }];
    if let Ok(Some(cipher)) = store.read_cipher() {
        for purpose in cipher.passphrase_purposes() {
            let held = match purpose {
                PassphrasePurpose::WebDavPassword => secrets.load_app(AppSecret::WebDavPassword),
                PassphrasePurpose::SyncPassphrase => secrets.load_app(AppSecret::SyncPassphrase),
            };
            if let Ok(Some(secret)) = held
                && !secret.expose().trim().is_empty()
            {
                sources.push(match purpose {
                    PassphrasePurpose::WebDavPassword => UnsealSource::WebDavPassword(secret),
                    PassphrasePurpose::SyncPassphrase => UnsealSource::SyncPassphrase(secret),
                });
            }
        }
    }
    sources
}

/// The connection book a vault job runs against.
struct SecurityBook {
    hosts: Vec<HostConfig>,
    connections: Vec<ConnectionRecord>,
    /// Whether passwords the book no longer asks for become tombstones. False
    /// while the hosts file could not be read: the book is then a stand-in.
    prune_hosts: bool,
}

/// Opens the vault of this machine, applies one edit and saves it - all off
/// the UI thread. Nothing partial is ever written: the edit either returned a
/// change, which is saved as a whole, or a refusal, which writes nothing.
fn security_apply(
    store: VaultStore,
    secrets: std::sync::Arc<dyn SecretStore>,
    local_secret: Option<SecretString>,
    book: SecurityBook,
    edit: SecurityEdit,
) -> SecurityResult {
    let SecurityBook {
        hosts,
        connections,
        prune_hosts,
    } = book;
    let open_source = match &local_secret {
        Some(secret) => UnsealSource::LocalSecret(secret.clone()),
        None => UnsealSource::LocalMachine,
    };
    let mut content = match store.open(&open_source, secrets.as_ref()) {
        Ok(content) => content,
        // No vault yet: the first record creates one, sealed for this machine
        // only, which is the no-master-password local mode of R2.
        Err(VaultStoreError::Missing { .. }) => VaultContent::new(),
        Err(error) => return SecurityResult::Failed(error.to_string()),
    };
    let previous = Box::new(content.clone());
    match edit(&mut content, &hosts, &connections) {
        Ok(SecurityChange::ReadOnly(report)) => SecurityResult::Applied {
            content,
            previous,
            records: {
                let mut all: Vec<ConnectionRecord> =
                    hosts.into_iter().map(ConnectionRecord::Ssh).collect();
                all.extend(connections);
                all
            },
            changed: Vec::new(),
            report,
        },
        Ok(SecurityChange::Save {
            report,
            records: changed_records,
        }) => {
            let mut all: Vec<ConnectionRecord> =
                hosts.into_iter().map(ConnectionRecord::Ssh).collect();
            all.extend(connections);
            for record in &changed_records {
                if let Some(slot) = all
                    .iter_mut()
                    .find(|candidate| candidate.id() == record.id())
                {
                    *slot = record.clone();
                } else {
                    // A record the edit creates - a new host whose form waits
                    // for its password to be in the vault - is part of the book
                    // the vault is saved against.
                    all.push(record.clone());
                }
            }
            // The backstop of every app-side save (ADR-1): a password the book
            // no longer asks for - its host deleted, or no longer remembering -
            // becomes a tombstone, so the vault never keeps one nobody sees.
            // Not while the hosts file could not be read: the book is then an
            // empty stand-in, and every remembered password would look unwanted.
            if prune_hosts {
                content.prune_host_secrets(&all);
            }
            // The reference snapshot and the catalog checks run inside the
            // save: an edit that removed a live record without unbinding its
            // hosts is refused before any file is touched, while pre-existing
            // orphan references in `hosts.json` (already absent before this
            // edit) do not deadlock creating a new record to heal them (R2).
            let mirror_records = records_for_vault_mirror(&previous, &content, &all);
            content.set_references(&HostReference::snapshot_records(&mirror_records));
            if let Err(error) = store.save_records(
                &content,
                &mirror_records,
                &vault_unseal_sources_with_local(&store, secrets.as_ref(), local_secret.as_ref()),
                KdfParams::default(),
                secrets.as_ref(),
            ) {
                return SecurityResult::Failed(error.to_string());
            }
            let changed = changed_records.iter().map(ConnectionRecord::id).collect();
            SecurityResult::Applied {
                content,
                previous,
                records: all,
                changed,
                report,
            }
        }
        Err(reason) => SecurityResult::Refused(reason),
    }
}

/// Filters pre-existing orphan vault references (already missing in `previous` and still
/// missing in `content`) out of the mirror slice passed to `VaultStore::save_records`, so
/// a user can create/import a replacement key or password to heal a broken connection while
/// still rejecting any edit that deletes a live bound record without unbinding its hosts.
pub(super) fn records_for_vault_mirror(
    previous: &VaultContent,
    content: &VaultContent,
    records: &[ConnectionRecord],
) -> Vec<ConnectionRecord> {
    let key_live = |vault: &VaultContent, id: KeyId| {
        vault.key(id).is_some_and(|record| record.meta().is_live())
    };
    let cred_live = |vault: &VaultContent, id: CredentialId| {
        vault
            .credential(id)
            .is_some_and(|record| record.meta().is_live())
    };
    records
        .iter()
        .cloned()
        .map(|mut record| {
            match &mut record {
                ConnectionRecord::Ssh(host) => {
                    if let Some(id) = host.managed_key_id()
                        && !key_live(previous, id)
                        && !key_live(content, id)
                    {
                        host.set_auth(None);
                    }
                    if let Some(id) = host.credential_id()
                        && !cred_live(previous, id)
                        && !cred_live(content, id)
                    {
                        host.set_auth(None);
                    }
                }
                ConnectionRecord::Rdp(cfg) => {
                    if let Some(id) = cfg.credential_id()
                        && !cred_live(previous, id)
                        && !cred_live(content, id)
                    {
                        cfg.set_credential_id(None);
                    }
                }
                ConnectionRecord::Vnc(cfg) => {
                    if let Some(id) = cfg.credential_id()
                        && !cred_live(previous, id)
                        && !cred_live(content, id)
                    {
                        cfg.set_credential_id(None);
                    }
                }
                ConnectionRecord::Serial(_) | ConnectionRecord::Telnet(_) => {}
            }
            record
        })
        .collect()
}

/// The localized sentence of one report, and the tone it is drawn in.
fn security_report_text(report: &SecurityReport, strings: &SecurityStrings) -> (Tone, String) {
    match report {
        SecurityReport::KeySaved(_) => (Tone::Positive, strings.key_saved.to_owned()),
        SecurityReport::CredentialSaved(_) => {
            (Tone::Positive, strings.credential_created.to_owned())
        }
        SecurityReport::CredentialEdited => (Tone::Positive, strings.credential_edited.to_owned()),
        SecurityReport::CredentialDuplicated => {
            (Tone::Positive, strings.credential_duplicated.to_owned())
        }
        SecurityReport::KeyDeleted => (Tone::Positive, strings.delete_key_done.to_owned()),
        SecurityReport::CredentialDeleted => {
            (Tone::Positive, strings.delete_credential_done.to_owned())
        }
        SecurityReport::Unbound { host } => (
            Tone::Positive,
            copy::fill(strings.unbind_done, &[("host", host)]),
        ),
        SecurityReport::Rotated { count, .. } => (
            Tone::Positive,
            copy::fill(strings.rotate_done, &[("count", &count.to_string())]),
        ),
        SecurityReport::RotationRetired => (Tone::Positive, strings.rotate_retired_done.to_owned()),
        SecurityReport::Exported { path } => (
            Tone::Positive,
            copy::fill(
                strings.export_done_path,
                &[("path", &path.display().to_string())],
            ),
        ),
        SecurityReport::ImportedWithWarning { warning, .. } => (Tone::Warning, warning.clone()),
        SecurityReport::KeyFilesAdopted {
            keys,
            hosts,
            skipped,
        } => {
            let done = copy::fill(
                strings.key_files_done,
                &[("keys", &keys.to_string()), ("hosts", &hosts.to_string())],
            );
            if skipped.is_empty() {
                (Tone::Positive, done)
            } else {
                (
                    Tone::Warning,
                    copy::fill(
                        strings.key_files_partly,
                        &[("done", &done), ("skipped", &skipped.join("; "))],
                    ),
                )
            }
        }
        SecurityReport::TrustForgotten { server } => (
            Tone::Positive,
            copy::fill(strings.trust_deleted_note, &[("server", server)]),
        ),
        SecurityReport::TrustRemoved(review) => (Tone::Positive, review.success(strings)),
        SecurityReport::TrustChanged => (Tone::Warning, strings.trust_changed.to_owned()),
        // The mirror runs behind a connection; its own line never displaces
        // what the connection is saying, so it is drawn nowhere on its own.
        SecurityReport::TrustMirrored
        | SecurityReport::HostSecretsSaved
        | SecurityReport::AiSecretsSaved
        | SecurityReport::McpClientSecretsSaved => (Tone::Neutral, String::new()),
    }
}

// ---------------------------------------------------------------------------
// The edits themselves, as functions the background job runs
// ---------------------------------------------------------------------------

/// Imports one private key: parsed, decrypted with its own passphrase when it
/// needs one, checked for the RSA floor, deduplicated by its public key and
/// stored as a record the vault protects from here on.
fn security_import(
    content: &mut VaultContent,
    pem: &SecretString,
    passphrase: &SecretString,
    name: &str,
    device: &str,
    strings: &SecurityStrings,
) -> Result<SecurityChange, String> {
    let offered = (!passphrase.is_empty()).then_some(passphrase);
    let key = keys_api::import_private_key(pem, offered).map_err(|error| error.to_string())?;
    // The RSA floor this build keeps (the T2 review hand-off): below 2048 bits
    // the key is not imported at all, and the reason names the size.
    if let Some(bits) = key.key_data().rsa().map(|rsa| rsa.key_size())
        && (bits as usize) < RSA_IMPORT_FLOOR_BITS
    {
        return Err(copy::fill(
            strings.import_rsa_weak,
            &[("bits", &bits.to_string())],
        ));
    }
    let public = keys_api::public_data(&key).map_err(|error| error.to_string())?;
    // The same public key twice is the same key twice, whatever file it came
    // in: the existing record is named instead of a second one being made (R1).
    if let Some(existing) = content
        .keys()
        .find(|record| record.meta().is_live() && record.meta().fingerprint() == public.fingerprint)
    {
        return Err(copy::fill(
            strings.import_duplicate,
            &[("name", existing.meta().name())],
        ));
    }
    // The vault keeps the key unencrypted inside its own sealed body; the file
    // it came from is never read again.
    let body = keys_api::export_private_key(&key, None).map_err(|error| error.to_string())?;
    let id = KeyId::new();
    let meta = ManagedKeyMeta::new(
        id,
        name,
        public.algorithm,
        public.authorized_key,
        public.fingerprint,
        None,
        VaultRecordVersion::new(1, device.to_owned()),
    );
    content
        .insert_key(VaultKeyRecord::new(meta, body))
        .map_err(|error| error.to_string())?;
    // An RSA key between the floor and what this build generates is accepted
    // with a warning, so the reader knows a replacement is worth planning.
    let warning = key.key_data().rsa().and_then(|rsa| {
        let bits = rsa.key_size() as usize;
        // The message is composed here because the job is where the size is
        // known; it carries no secret.
        (bits < RSA_GENERATED_BITS)
            .then(|| copy::fill(strings.import_rsa_small, &[("bits", &bits.to_string())]))
    });
    Ok(match warning {
        Some(warning) => SecurityChange::Save {
            report: SecurityReport::ImportedWithWarning { id, warning },
            records: Vec::new(),
        },
        None => SecurityChange::Save {
            report: SecurityReport::KeySaved(id),
            records: Vec::new(),
        },
    })
}

/// Renders text with accent search highlights when `query` is non-empty.
fn security_highlighted(text: &str, query: &str) -> gpui::AnyElement {
    if query.is_empty() {
        SharedString::from(text.to_owned()).into_any_element()
    } else {
        components::highlighted_text(
            text.to_owned(),
            crate::app::palette::highlights(text, query),
        )
        .into_any_element()
    }
}

/// Whether a host signs in with a key file of this device that the vault can
/// take over: a key-file method, or the automatic one with a key named.
pub(crate) fn host_uses_key_file(host: &HostConfig) -> bool {
    use shellune_core::AuthMethodKind;
    host.identity_file()
        .is_some_and(|path| !path.trim().is_empty())
        && matches!(
            host.auth(),
            None | Some(
                AuthMethodKind::Auto | AuthMethodKind::KeyFile | AuthMethodKind::EncryptedKeyFile
            )
        )
}

/// Moves the key files the connections of this device sign in with into the
/// vault, and points those connections at the vault's keys (one save).
///
/// Each distinct file is read once. An encrypted one is opened with a
/// passphrase the vault already remembers for one of the connections that use
/// it; none is ever asked for here. A key the vault already holds (same
/// fingerprint) is reused rather than stored twice. A file that cannot be
/// read, opened or accepted is named in the report and its connections keep
/// their file - nothing is half moved.
fn security_adopt_key_files(
    content: &mut VaultContent,
    hosts: &[HostConfig],
    device: &str,
    strings: &SecurityStrings,
) -> Result<SecurityChange, String> {
    let mut by_path: BTreeMap<String, Vec<&HostConfig>> = BTreeMap::new();
    for host in hosts.iter().filter(|host| host_uses_key_file(host)) {
        if let Some(path) = host.identity_file() {
            by_path
                .entry(path.trim().to_owned())
                .or_default()
                .push(host);
        }
    }
    let mut moved = Vec::new();
    let mut keys = BTreeSet::new();
    let mut skipped = Vec::new();
    for (path, users) in by_path {
        let file = shellune_ssh::auth::expand_home(&path);
        let Ok(pem) = std::fs::read_to_string(&file) else {
            skipped.push(copy::fill(strings.key_file_unreadable, &[("path", &path)]));
            continue;
        };
        let mut parsed = keys_api::parse_private_key(&pem, None);
        if parsed == Err(keys_api::ManagedKeyError::EncryptedWithoutPassphrase) {
            for host in &users {
                if let Some(passphrase) = content.host_secret(host.id()).cloned()
                    && let Ok(key) = keys_api::parse_private_key(&pem, Some(&passphrase))
                {
                    parsed = Ok(key);
                    break;
                }
            }
        }
        let key = match parsed {
            Ok(key) => key,
            Err(keys_api::ManagedKeyError::EncryptedWithoutPassphrase)
            | Err(keys_api::ManagedKeyError::PassphraseRejected) => {
                skipped.push(copy::fill(strings.key_file_locked, &[("path", &path)]));
                continue;
            }
            Err(error) => {
                skipped.push(copy::fill(
                    strings.key_file_refused,
                    &[("path", &path), ("reason", &error.to_string())],
                ));
                continue;
            }
        };
        if let Some(bits) = key.key_data().rsa().map(|rsa| rsa.key_size())
            && (bits as usize) < RSA_IMPORT_FLOOR_BITS
        {
            skipped.push(copy::fill(
                strings.key_file_refused,
                &[
                    ("path", &path),
                    (
                        "reason",
                        &copy::fill(strings.import_rsa_weak, &[("bits", &bits.to_string())]),
                    ),
                ],
            ));
            continue;
        }
        let public = keys_api::public_data(&key).map_err(|error| error.to_string())?;
        let existing = content
            .keys()
            .find(|record| {
                record.meta().is_live() && record.meta().fingerprint() == public.fingerprint
            })
            .map(|record| record.meta().id());
        let id = match existing {
            Some(id) => id,
            None => {
                let body =
                    keys_api::export_private_key(&key, None).map_err(|error| error.to_string())?;
                let id = KeyId::new();
                let name = std::path::Path::new(&path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or(path.as_str())
                    .to_owned();
                let meta = ManagedKeyMeta::new(
                    id,
                    &name,
                    public.algorithm,
                    public.authorized_key,
                    public.fingerprint,
                    None,
                    VaultRecordVersion::new(1, device.to_owned()),
                );
                content
                    .insert_key(VaultKeyRecord::new(meta, body))
                    .map_err(|error| error.to_string())?;
                id
            }
        };
        keys.insert(id);
        for host in users {
            let mut host = host.clone();
            host.set_auth(Some(shellune_core::AuthMethodKind::ManagedKey));
            host.set_managed_key_id(Some(id));
            host.set_identity_file(None::<String>);
            // The passphrase a key file needed is not needed any more: the
            // vault holds the key itself.
            if content.host_secret(host.id()).is_some() {
                content.remove_host_secret(host.id());
            }
            moved.push(ConnectionRecord::Ssh(host));
        }
    }
    Ok(SecurityChange::Save {
        report: SecurityReport::KeyFilesAdopted {
            keys: u32::try_from(keys.len()).unwrap_or(u32::MAX),
            hosts: u32::try_from(moved.len()).unwrap_or(u32::MAX),
            skipped,
        },
        records: moved,
    })
}

/// Rotates one key: the whole transaction is checked on a catalog of the
/// content against the full host list first (the T3 contract), and only a
/// rotation that passed as a whole is written into the content and the hosts.
#[allow(clippy::too_many_arguments)]
fn security_rotate(
    content: &mut VaultContent,
    hosts: &[HostConfig],
    previous: KeyId,
    kind: keys_api::ManagedKeyKind,
    name: &str,
    moving: Vec<HostId>,
    retire: bool,
    device: String,
) -> Result<SecurityChange, String> {
    let previous_name = content
        .key(previous)
        .map(|record| record.meta().name().to_owned())
        .unwrap_or_default();
    let key = keys_api::generate_with_comment(kind, name).map_err(|error| error.to_string())?;
    let public = keys_api::public_data(&key).map_err(|error| error.to_string())?;
    let body = keys_api::export_private_key(&key, None).map_err(|error| error.to_string())?;
    let new_key_id = KeyId::new();
    let new_meta = ManagedKeyMeta::new(
        new_key_id,
        name,
        public.algorithm.clone(),
        public.authorized_key.clone(),
        public.fingerprint.clone(),
        (!name.trim().is_empty()).then(|| name.trim().to_owned()),
        VaultRecordVersion::new(1, device),
    );
    // The catalog holds the metadata of every record; the rotation is checked
    // and applied there as one transaction, with the whole host book.
    let mut catalog = content.catalog().map_err(|error| error.to_string())?;
    let mut moved = hosts.to_vec();
    catalog
        .rotate_key(
            shellune_core::KeyRotation {
                new_key: new_meta.clone(),
                previous_key: previous,
                hosts: moving.clone(),
                retire_previous: retire,
            },
            &mut moved,
        )
        .map_err(|error| error.to_string())?;
    // The transaction was accepted as a whole; the same steps are written into
    // the content the vault saves.
    content
        .insert_key(VaultKeyRecord::new(new_meta, body))
        .map_err(|error| error.to_string())?;
    if retire {
        content
            .remove_key(previous)
            .map_err(|error| error.to_string())?;
    }
    // Only the moved records travel back: the finish replays their new
    // reference on the book as it stands then, keeping edits made meanwhile.
    let moved_records: Vec<ConnectionRecord> = moved
        .iter()
        .filter(|host| moving.contains(&host.id()))
        .cloned()
        .map(ConnectionRecord::Ssh)
        .collect();
    Ok(SecurityChange::Save {
        report: SecurityReport::Rotated {
            previous_key: previous,
            previous_name,
            new_key: new_key_id,
            count: moving.len(),
            public_key: public.authorized_key,
            retired: retire,
        },
        records: moved_records,
    })
}

/// Deletes one record. Every connection it signed in with loses that choice,
/// so no binding is left that looks usable and points at nothing (R1).
fn security_delete(
    content: &mut VaultContent,
    hosts: &[HostConfig],
    connections: &[ConnectionRecord],
    record: SecurityRecord,
) -> Result<SecurityChange, String> {
    let mut changed: Vec<ConnectionRecord> = Vec::new();
    let report = match record {
        SecurityRecord::Key(id) => {
            if !content.remove_key(id).map_err(|error| error.to_string())? {
                return Err("the vault holds no such key".to_owned());
            }
            for host in hosts {
                if host.managed_key_id() == Some(id) {
                    let mut unbound = host.clone();
                    unbound.set_auth(None);
                    changed.push(ConnectionRecord::Ssh(unbound));
                }
            }
            SecurityReport::KeyDeleted
        }
        SecurityRecord::Credential(id) => {
            if !content
                .remove_credential(id)
                .map_err(|error| error.to_string())?
            {
                return Err("the vault holds no such password".to_owned());
            }
            for host in hosts {
                if host.credential_id() == Some(id) {
                    let mut unbound = host.clone();
                    unbound.set_auth(None);
                    changed.push(ConnectionRecord::Ssh(unbound));
                }
            }
            // A desktop record that names the password loses the reference the
            // same way; its protocol has no method to clear, so the reference
            // itself goes, and the vault's save would refuse the delete if the
            // binding stayed.
            for connection in connections {
                if connection.credential_id() == Some(id) {
                    match connection.clone() {
                        ConnectionRecord::Rdp(mut config) => {
                            config.set_credential_id(None);
                            changed.push(ConnectionRecord::Rdp(config));
                        }
                        ConnectionRecord::Vnc(mut config) => {
                            config.set_credential_id(None);
                            changed.push(ConnectionRecord::Vnc(config));
                        }
                        _ => {}
                    }
                }
            }
            SecurityReport::CredentialDeleted
        }
    };
    Ok(SecurityChange::Save {
        report,
        records: changed,
    })
}

// ---------------------------------------------------------------------------
// Metadata editing: new metadata under the same identity
// ---------------------------------------------------------------------------

/// A key's metadata with its name, comment, and optional refreshed `authorized_keys`
/// line replaced while preserving `created_at` and updating `device_id` (R1, R4).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn renamed_key_meta(
    meta: &ManagedKeyMeta,
    name: String,
    comment: Option<String>,
    device_id: &str,
) -> ManagedKeyMeta {
    renamed_key_meta_with_public(meta, name, meta.public_key().to_owned(), comment, device_id)
}

/// Same as [`renamed_key_meta`], also updating the embedded-comment `authorized_keys` line.
pub(crate) fn renamed_key_meta_with_public(
    meta: &ManagedKeyMeta,
    name: String,
    public_key: String,
    comment: Option<String>,
    device_id: &str,
) -> ManagedKeyMeta {
    meta.revised(name, public_key, comment, device_id)
}

/// A credential's metadata with its name and user replaced while preserving
/// `created_at` and updating `device_id` (R4).
pub(crate) fn renamed_credential_meta(
    meta: &CredentialMeta,
    name: String,
    user: Option<String>,
    device_id: &str,
) -> CredentialMeta {
    meta.revised(name, user, device_id)
}

/// Replaces one key record's metadata while preserving EVERY other vault record
/// (keys, credentials, remembered `host_secrets`, `ai_secrets`, references, trust) (R4).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn replace_key_meta(
    content: &mut VaultContent,
    id: KeyId,
    meta: ManagedKeyMeta,
) -> Result<(), String> {
    replace_key_record(content, id, meta, None)
}

/// Replaces one key record's metadata and optionally its comment-updated private PEM,
/// preserving all `host_secrets`, `ai_secrets`, keys, credentials, references, and trust (R1, R4).
pub(crate) fn replace_key_record(
    content: &mut VaultContent,
    id: KeyId,
    meta: ManagedKeyMeta,
    updated_body: Option<SecretString>,
) -> Result<(), String> {
    let mut rebuilt = VaultContent::new();
    rebuilt.set_references(content.references());
    rebuilt.set_trust(content.trust().clone());
    for record in content.keys() {
        if record.meta().id() == id {
            let body = updated_body
                .clone()
                .or_else(|| record.private_key().cloned())
                .ok_or_else(|| "the vault holds no such key".to_owned())?;
            rebuilt
                .insert_key(VaultKeyRecord::new(meta.clone(), body))
                .map_err(|error| error.to_string())?;
        } else {
            let body = record
                .private_key()
                .cloned()
                .unwrap_or_else(|| SecretString::new(""));
            rebuilt
                .insert_key(VaultKeyRecord::new(record.meta().clone(), body))
                .map_err(|error| error.to_string())?;
        }
    }
    for record in content.credentials() {
        let secret = record
            .secret()
            .cloned()
            .unwrap_or_else(|| SecretString::new(""));
        rebuilt
            .insert_credential(VaultCredentialRecord::new(record.meta().clone(), secret))
            .map_err(|error| error.to_string())?;
    }
    for record in content.host_secret_records() {
        rebuilt
            .insert_host_secret(record.clone())
            .map_err(|error| error.to_string())?;
    }
    for record in content.ai_secret_records() {
        rebuilt
            .insert_ai_secret(record.clone())
            .map_err(|error| error.to_string())?;
    }
    for (server_id, record) in content.mcp_client_secret_records() {
        rebuilt
            .insert_mcp_client_secret(server_id, record.clone())
            .map_err(|error| error.to_string())?;
    }
    *content = rebuilt;
    Ok(())
}

/// Replaces one credential record with the same record under edited metadata
/// and password, preserving all `host_secrets`, `ai_secrets`, and `mcp_client_secrets` (R4, R7).
pub(crate) fn replace_credential(
    content: &mut VaultContent,
    id: CredentialId,
    meta: CredentialMeta,
    secret: SecretString,
) -> Result<(), String> {
    let mut rebuilt = VaultContent::new();
    rebuilt.set_references(content.references());
    rebuilt.set_trust(content.trust().clone());
    for record in content.keys() {
        let body = record
            .private_key()
            .cloned()
            .unwrap_or_else(|| SecretString::new(""));
        rebuilt
            .insert_key(VaultKeyRecord::new(record.meta().clone(), body))
            .map_err(|error| error.to_string())?;
    }
    for record in content.credentials() {
        if record.meta().id() == id {
            rebuilt
                .insert_credential(VaultCredentialRecord::new(meta.clone(), secret.clone()))
                .map_err(|error| error.to_string())?;
        } else {
            let body = record
                .secret()
                .cloned()
                .unwrap_or_else(|| SecretString::new(""));
            rebuilt
                .insert_credential(VaultCredentialRecord::new(record.meta().clone(), body))
                .map_err(|error| error.to_string())?;
        }
    }
    for record in content.host_secret_records() {
        rebuilt
            .insert_host_secret(record.clone())
            .map_err(|error| error.to_string())?;
    }
    for record in content.ai_secret_records() {
        rebuilt
            .insert_ai_secret(record.clone())
            .map_err(|error| error.to_string())?;
    }
    for (server_id, record) in content.mcp_client_secret_records() {
        rebuilt
            .insert_mcp_client_secret(server_id, record.clone())
            .map_err(|error| error.to_string())?;
    }
    *content = rebuilt;
    Ok(())
}

// ---------------------------------------------------------------------------
// The capture fixture
// ---------------------------------------------------------------------------

#[cfg(feature = "ui-capture")]
impl ShelluneView {
    /// Puts fixture records into the page's in-memory vault, so a capture
    /// draws a populated page without a vault file, a system credential store
    /// or a secret.
    ///
    /// The fixture holds public metadata only - names, algorithms,
    /// fingerprints - and nothing here is written anywhere: the shot shows the
    /// lists this build draws, not a vault that exists.
    pub fn capture_security_records(&mut self, keys: usize, credentials: usize) {
        // The fixture is the completed read. Ignore late replies from the
        // empty temporary profile so the actual dialog can be opened now.
        self.security.vault_epoch = self.security.vault_epoch.wrapping_add(1);
        self.security.warming = false;
        let mut vault = VaultContent::new();
        for index in 0..keys {
            let name = format!("Deploy key {index}");
            let suffix = capture_suffix(index);
            let _ = vault.insert_key(VaultKeyRecord::new(
                ManagedKeyMeta::new(
                    KeyId::new(),
                    name,
                    "ssh-ed25519",
                    format!("ssh-ed25519 AAAA{suffix} deploy@laptop"),
                    format!("SHA256:{suffix}"),
                    Some("deploy@laptop".to_owned()),
                    VaultRecordVersion::new(1, "capture"),
                ),
                SecretString::new(""),
            ));
        }
        for index in 0..credentials {
            let _ = vault.insert_credential(VaultCredentialRecord::new(
                CredentialMeta::new(
                    CredentialId::new(),
                    format!("Prod login {index}"),
                    Some("deploy".to_owned()),
                    VaultRecordVersion::new(1, "capture"),
                ),
                SecretString::new(""),
            ));
        }
        self.security.replace_content(Some(vault));
    }

    /// Bind fixture records in memory so rotation and removal show impact.
    pub(crate) fn capture_vault_bindings(&mut self) {
        let Some(vault) = self.security.content.as_ref() else {
            return;
        };
        let key = vault
            .keys()
            .min_by_key(|r| r.meta().name())
            .map(|r| r.meta().id());
        let login = vault
            .credentials()
            .min_by_key(|r| r.meta().name())
            .map(|r| r.meta().id());
        let hosts: Vec<_> = self.book.hosts().iter().take(5).cloned().collect();
        for (i, mut host) in hosts.into_iter().enumerate() {
            if i < 3 && key.is_some() {
                host.set_auth(Some(shellune_core::AuthMethodKind::ManagedKey));
                host.set_managed_key_id(key);
            } else if login.is_some() {
                host.set_auth(Some(shellune_core::AuthMethodKind::Password));
                host.set_credential_id(login);
            } else {
                continue;
            }
            self.book
                .apply(&shellune_storage::HostEdit::replace(host))
                .expect("fixture binding");
        }
    }

    pub(crate) fn capture_vault_detail(
        &mut self,
        password: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let record = self
            .security_visible_records(cx)
            .into_iter()
            .find(|record| matches!(record, SecurityRecord::Credential(_)) == password)
            .ok_or_else(|| "missing vault fixture".to_owned())?;
        self.security_pick(record, cx);
        Ok(())
    }

    /// Puts fixture accepted identities into the page's in-memory vault, so a
    /// capture of the host-trust page shows rows, not an empty list: nothing
    /// is written to disk and no server was ever asked about (R7).
    pub fn capture_trust_entries(&mut self, count: usize) {
        self.capture_security_records(0, 0);
        let mut vault = self.security.content.take().unwrap_or_default();
        let mut trust = vault.trust().clone();
        for index in 0..count {
            let suffix = capture_suffix(index);
            let key = shellune_storage::HostKey::new(
                "ssh-ed25519".to_owned(),
                format!("SHA256:{suffix}"),
                format!("AAAA{suffix}"),
            )
            .expect("a fixture identity is well formed");
            trust
                .accept(
                    &format!("web-{index:02}.example.com"),
                    22,
                    &key,
                    1_794_816_000,
                )
                .expect("a fixture identity is accepted");
        }
        vault.set_trust(trust);
        self.security.replace_content(Some(vault));
    }

    /// How many rows the host-trust page lists, for a shot's ready check.
    pub fn security_trust_count_for_capture(&self) -> usize {
        self.security
            .content
            .as_ref()
            .map(|vault| vault.trust().entries().len())
            .unwrap_or(0)
    }

    /// Turns the device's biometric protection on for a capture of the lock
    /// page, without a vault to lock: the shot shows the switch, the policy
    /// and the idle setting, and no system prompt is ever raised (R3).
    pub fn capture_lock_engaged(&mut self) {
        self.security.lock.settings.biometric_unlock = Some(true);
        self.security.lock.settings.policy = LockPolicy::UnlockVault;
        self.security.lock.settings.idle_lock_minutes = Some(15);
    }

    /// How many keys the fixture page lists, so a shot's ready check can say
    /// the lists really drew them.
    pub fn security_keys_count_for_capture(&self) -> usize {
        self.security
            .content
            .as_ref()
            .map(|vault| {
                vault
                    .keys()
                    .filter(|record| record.meta().is_live())
                    .count()
            })
            .unwrap_or_default()
    }
}

/// Distinct, stable fingerprint material for one fixture key.
#[cfg(feature = "ui-capture")]
fn capture_suffix(index: usize) -> String {
    // Same displayed length as an unpadded, base64 SHA-256 fingerprint.
    let alphabet = b"abcdefghijklmnopqrstuvwxyz";
    (0..43)
        .map(|step| alphabet[(index * 7 + step * 3) % alphabet.len()] as char)
        .collect()
}

// ---------------------------------------------------------------------------
// The password generator
// ---------------------------------------------------------------------------

/// Writes one private key export: to a fresh file beside the target, then an
/// atomic rename over it.
///
/// Two properties the plain `fs::write` cannot give. A fresh file is created
/// with the owner's permissions alone (0600), so an export never inherits a
/// looser mode a file already at that path - or the process umask - would
/// leave open; and the rename replaces the target in one step, so a write that
/// fails halfway leaves the previous file exactly as it was instead of a
/// truncated key.
/// Default directory for SSH key and `known_hosts` export/import: `~/.ssh` when it
/// exists, otherwise the user's home directory, falling back to `.` (R1, R3).
pub(crate) fn default_ssh_directory() -> PathBuf {
    let Some(home) = shellune_storage::home_directory() else {
        return PathBuf::from(".");
    };
    let dot_ssh = home.join(".ssh");
    if dot_ssh.is_dir() { dot_ssh } else { home }
}

/// Companion `.pub` file path for a private key export (e.g. `id_ed25519` -> `id_ed25519.pub`).
pub(crate) fn companion_pub_path(private_path: &std::path::Path) -> PathBuf {
    let mut os = private_path.as_os_str().to_os_string();
    os.push(".pub");
    PathBuf::from(os)
}

/// Generates 16 random hex bytes from `getrandom` for collision-free temporary filenames (R1).
fn random_temp_suffix() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("OS random source failed: {error}"))?;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Hardened atomic private key export: `getrandom` temp filename, `sync_all()`,
/// Unix `0600` / Windows current-user protected DACL, and non-destructive replacement (R1).
pub(crate) fn write_private_export(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let suffix = random_temp_suffix()?;
    let temp = directory.join(format!(
        ".{}.part-{suffix}",
        path.file_name()
            .map(std::ffi::OsStr::to_string_lossy)
            .unwrap_or_default(),
    ));
    let write = || -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    };
    write().map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        error.to_string()
    })?;
    #[cfg(windows)]
    if let Err(error) = restrict_windows_private_dacl(&temp) {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    replace_file_safely(&temp, path)
}

/// Writes a public export (`.pub` or `known_hosts`) atomically with `getrandom` temp file + `sync_all`.
fn write_public_export(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let suffix = random_temp_suffix()?;
    let temp = directory.join(format!(
        ".{}.part-{suffix}",
        path.file_name()
            .map(std::ffi::OsStr::to_string_lossy)
            .unwrap_or_default(),
    ));
    let write = || -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o644);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    };
    write().map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        error.to_string()
    })?;
    replace_file_safely(&temp, path)
}

/// Replaces `target` with `temp` without ever deleting `target` before a backup exists.
fn replace_file_safely(temp: &std::path::Path, target: &std::path::Path) -> Result<(), String> {
    if std::fs::rename(temp, target).is_ok() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        let err = std::fs::rename(temp, target).err();
        let _ = std::fs::remove_file(temp);
        Err(err.map_or_else(|| "rename failed".to_owned(), |e| e.to_string()))
    }
    #[cfg(not(unix))]
    {
        let suffix = random_temp_suffix()?;
        let backup = target.with_file_name(format!(
            ".{}.bak-{suffix}",
            target
                .file_name()
                .map(std::ffi::OsStr::to_string_lossy)
                .unwrap_or_default(),
        ));
        let had_existing = target.exists();
        if had_existing && let Err(error) = std::fs::rename(target, &backup) {
            let _ = std::fs::remove_file(temp);
            return Err(error.to_string());
        }
        match std::fs::rename(temp, target) {
            Ok(()) => {
                if had_existing {
                    let _ = std::fs::remove_file(&backup);
                }
                Ok(())
            }
            Err(error) => {
                let _ = std::fs::remove_file(temp);
                if had_existing {
                    let _ = std::fs::rename(&backup, target);
                }
                Err(error.to_string())
            }
        }
    }
}

/// Tightens `path` on Windows to a protected current-user-only DACL (granting FILE_ALL_ACCESS
/// solely to the current process token user SID, stripping inherited ACEs) (R1).
#[cfg(windows)]
fn restrict_windows_private_dacl(path: &std::path::Path) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt as _;
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        EXPLICIT_ACCESS_W, GRANT_ACCESS, SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW,
        TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetTokenInformation, NO_INHERITANCE,
        PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // Win32 FILE_ALL_ACCESS (STANDARD_RIGHTS_REQUIRED | SYNCHRONIZE | 0x1FF).
    const FILE_ALL_ACCESS: u32 = 2_032_127;

    let mut wide_path: Vec<u16> = OsStr::new(path).encode_wide().collect();
    wide_path.push(0);

    unsafe {
        let mut token: HANDLE = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err("could not open current process token to set file ACL".to_owned());
        }
        let mut needed: u32 = 0;
        let _ = GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            CloseHandle(token);
            return Err("could not query current user SID length".to_owned());
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        );
        CloseHandle(token);
        if ok == 0 {
            return Err("could not read current user SID".to_owned());
        }
        let user_sid = (*(buf.as_ptr().cast::<TOKEN_USER>())).User.Sid;
        let ea = EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_ALL_ACCESS,
            grfAccessMode: GRANT_ACCESS,
            grfInheritance: NO_INHERITANCE,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: ptr::null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: user_sid.cast(),
            },
        };
        let mut new_dacl: *mut ACL = ptr::null_mut();
        let acl_status = SetEntriesInAclW(1, &ea, ptr::null_mut(), &mut new_dacl);
        if acl_status != ERROR_SUCCESS || new_dacl.is_null() {
            return Err(format!("could not build private DACL (error {acl_status})"));
        }
        let sec_status = SetNamedSecurityInfoW(
            wide_path.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            new_dacl,
            ptr::null_mut(),
        );
        LocalFree(new_dacl.cast());
        if sec_status != ERROR_SUCCESS {
            return Err(format!("could not apply private DACL (error {sec_status})"));
        }
    }
    Ok(())
}

/// How strong a password looks to someone guessing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Strength {
    /// Short, common or patterned: guessed quickly offline.
    Weak,
    /// Holds against a casual attempt, not a determined one.
    Fair,
    /// Enough for a login a server rate-limits.
    Strong,
    /// What the generator produces at its default length.
    VeryStrong,
}

/// A strength estimate: the level, the rough entropy behind it, and whether a
/// repeated or sequential run lowered it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StrengthEstimate {
    pub(crate) level: Strength,
    pub(crate) bits: u32,
    pub(crate) pattern: bool,
}

/// Passwords and stems that guessing lists try first; one of them with a few
/// digits or symbols around it is still weak.
const COMMON_PASSWORDS: &[&str] = &[
    "password",
    "passw0rd",
    "qwerty",
    "qwertyuiop",
    "asdfgh",
    "admin",
    "administrator",
    "root",
    "toor",
    "letmein",
    "welcome",
    "changeme",
    "default",
    "iloveyou",
    "monkey",
    "dragon",
    "master",
    "shadow",
    "login",
    "guest",
    "test",
    "secret",
    "abc123",
    "123456",
    "12345678",
    "123456789",
    "1234567890",
    "111111",
    "000000",
    "ubuntu",
    "raspberry",
    "server",
];

/// Estimates the strength of a password from its length, the character
/// classes it draws on, and the runs that make it guessable.
///
/// It is a deliberately simple estimate - the size of the pool the classes
/// span, raised to the length that is not a repeat or a +1/-1 run - with a
/// floor for the common passwords guessing lists try first. It errs on the
/// side of "weak": it is a nudge in a dialog, not a guarantee. `None` for an
/// empty password, which has no strength to show.
pub(crate) fn password_strength(password: &str) -> Option<StrengthEstimate> {
    if password.is_empty() {
        return None;
    }
    let chars: Vec<char> = password.chars().collect();
    let (mut lower, mut upper, mut digit, mut symbol, mut other) =
        (false, false, false, false, false);
    for c in &chars {
        match c {
            'a'..='z' => lower = true,
            'A'..='Z' => upper = true,
            '0'..='9' => digit = true,
            c if c.is_ascii() => symbol = true,
            _ => other = true,
        }
    }
    let pool = 26 * u32::from(lower)
        + 26 * u32::from(upper)
        + 10 * u32::from(digit)
        + 33 * u32::from(symbol)
        + 100 * u32::from(other);
    // A character that repeats the one before it, or continues a +1/-1 step,
    // adds little: "aaaa" and "abcd" are one guess each, not four.
    let mut effective = 0.0_f64;
    for (index, c) in chars.iter().enumerate() {
        let step = |a: char, b: char| i64::from(u32::from(b)) - i64::from(u32::from(a));
        let patterned = index > 0
            && (chars[index - 1] == *c
                || (index > 1
                    && step(chars[index - 1], *c).abs() == 1
                    && step(chars[index - 2], chars[index - 1]) == step(chars[index - 1], *c)));
        effective += if patterned { 0.25 } else { 1.0 };
    }
    let pattern = effective < chars.len() as f64 * 0.75;
    let bits = (effective * f64::from(pool.max(1)).log2()).round() as u32;
    let stem: String = password
        .to_lowercase()
        .trim_matches(|c: char| !c.is_ascii_alphabetic())
        .to_owned();
    let common = COMMON_PASSWORDS.contains(&password.to_lowercase().as_str())
        || (!stem.is_empty() && COMMON_PASSWORDS.contains(&stem.as_str()));
    let level = if common || chars.len() < PASSWORD_LENGTH_MIN || bits < 45 {
        Strength::Weak
    } else if bits < 64 {
        Strength::Fair
    } else if bits < 90 {
        Strength::Strong
    } else {
        Strength::VeryStrong
    };
    Some(StrengthEstimate {
        level,
        bits,
        pattern: pattern || common,
    })
}

/// Whether the vault's password of one record is weak: the lists flag it and
/// the needs-attention filter keeps it. Only an unlocked vault holds the
/// value, and only its length and shape are looked at.
fn credential_is_weak(record: &VaultCredentialRecord) -> bool {
    record
        .secret()
        .and_then(|secret| password_strength(secret.expose()))
        .is_some_and(|estimate| estimate.level == Strength::Weak)
}

/// The generator, under the name the tests reach it by.
#[cfg(test)]
pub(crate) fn generate_password_for_test(
    length: usize,
    letters: bool,
    digits: bool,
    symbols: bool,
) -> String {
    generate_password(length, letters, digits, symbols)
}

/// Generates a password of `length` characters from the chosen classes, with
/// uniform character choice over the operating system's random source.
///
/// The entropy comes directly from `getrandom::fill`, and each character is
/// chosen by rejection sampling over byte pairs, so every character of the set
/// is equally likely - no modulo bias, no predictable positions (R1).
pub(crate) fn generate_password(
    length: usize,
    letters: bool,
    digits: bool,
    symbols: bool,
) -> String {
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const DIGITS: &[u8] = b"0123456789";
    const SYMBOLS: &[u8] = b"!@#$%^&*()-_=+[]{};:,.?/";
    let mut set: Vec<u8> = Vec::new();
    if letters {
        set.extend_from_slice(LETTERS);
    }
    if digits {
        set.extend_from_slice(DIGITS);
    }
    if symbols {
        set.extend_from_slice(SYMBOLS);
    }
    if set.is_empty() {
        // No class chosen is the caller's gap to fix in the dialog; the
        // generator itself refuses to invent a class the user turned off.
        set.extend_from_slice(LETTERS);
    }
    let count = set.len();
    // The largest multiple of the set size a uniform byte pair (a value in
    // 0..65536) can hold: values above it are drawn again, which is what makes
    // each choice uniform over the whole set.
    let limit = (65_536 / count) * count;
    let mut stream = Entropy::new();
    // A password that leaves out a class the user chose fails the servers whose
    // policy asks for one of each, so such a draw is thrown away and drawn
    // again. Rejection keeps every accepted password equally likely; at the
    // shortest length and with all three classes it is redrawn a few percent
    // of the time.
    let wanted: Vec<&[u8]> = [(letters, LETTERS), (digits, DIGITS), (symbols, SYMBOLS)]
        .into_iter()
        .filter_map(|(on, class)| on.then_some(class))
        .collect();
    loop {
        let mut password = String::with_capacity(length);
        while password.len() < length {
            let value = stream.next_uniform(limit);
            password.push(set[value % count] as char);
        }
        let complete = length < wanted.len()
            || wanted
                .iter()
                .all(|class| password.bytes().any(|byte| class.contains(&byte)));
        if complete {
            return password;
        }
    }
}

/// A stream of uniform cryptographically secure bytes directly from OS `getrandom` (R1).
struct Entropy {
    bytes: [u8; 64],
    at: usize,
}

impl Entropy {
    fn new() -> Self {
        Self {
            bytes: [0u8; 64],
            at: 64,
        }
    }

    /// Refills the buffer directly from the operating system's CSPRNG via `getrandom`.
    fn refill(&mut self) {
        getrandom::fill(&mut self.bytes).expect("OS CSPRNG unavailable for password generation");
        self.at = 0;
    }

    /// One uniform value below `limit`, by rejection sampling on byte pairs.
    fn next_uniform(&mut self, limit: usize) -> usize {
        loop {
            if self.at + 2 > self.bytes.len() {
                self.refill();
            }
            let high = self.bytes[self.at] as usize;
            let low = self.bytes[self.at + 1] as usize;
            self.at += 2;
            let value = high * 256 + low;
            if value < limit {
                return value;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// Seconds since the Unix epoch, for the record times the lists show.
fn remote_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// One record time as seconds since the epoch, never negative.
fn unix_of(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod strength_tests {
    use super::{Strength, generate_password, password_strength};

    #[test]
    fn an_empty_password_has_no_strength() {
        assert_eq!(password_strength(""), None);
    }

    #[test]
    fn short_common_and_patterned_passwords_are_weak() {
        for password in [
            "abc",
            "password",
            "Password1!",
            "admin123",
            "aaaaaaaaaaaa",
            "abcdefghijkl",
        ] {
            let estimate = password_strength(password).expect("a non-empty password");
            assert_eq!(estimate.level, Strength::Weak, "{password} is weak");
        }
        assert!(password_strength("Password1!").expect("measured").pattern);
        assert!(password_strength("abcdefghijkl").expect("measured").pattern);
    }

    #[test]
    fn longer_and_more_varied_passwords_rank_higher() {
        let fair = password_strength("hunter-gatherer").expect("measured");
        let generated =
            password_strength(&generate_password(20, true, true, true)).expect("measured");
        assert!(fair.level >= Strength::Fair, "{fair:?}");
        assert_eq!(generated.level, Strength::VeryStrong, "{generated:?}");
        assert!(generated.bits > fair.bits);
    }

    #[test]
    fn a_generated_password_holds_every_chosen_class() {
        for _ in 0..200 {
            let password = generate_password(8, true, true, true);
            assert_eq!(password.len(), 8);
            assert!(
                password.bytes().any(|b| b.is_ascii_alphabetic()),
                "{password}"
            );
            assert!(password.bytes().any(|b| b.is_ascii_digit()), "{password}");
            assert!(
                password.bytes().any(|b| !b.is_ascii_alphanumeric()),
                "{password}"
            );
        }
        let digits = generate_password(12, false, true, false);
        assert!(digits.bytes().all(|b| b.is_ascii_digit()), "{digits}");
    }
}

#[cfg(test)]
mod t4_regression_tests {
    use std::sync::Arc;

    use shellune_core::{
        AiProviderId, CredentialId, CredentialMeta, HostConfig, HostId, KeyId, ManagedKeyMeta,
        SecretString, VaultRecordVersion,
    };
    use shellune_storage::{
        AiSecretState, BiometricCapability, HostKey, HostReference, HostSecretState, HostTrust,
        LockPolicy, ScriptedAuthenticator, SecuritySettings, VaultContent, VaultCredentialRecord,
        VaultKeyRecord,
    };

    use super::{
        VaultLock, renamed_credential_meta, renamed_key_meta, replace_credential, replace_key_meta,
        write_private_export, write_public_export,
    };

    #[test]
    fn replace_key_meta_and_replace_credential_preserve_host_and_ai_secrets_and_created_at() {
        let key_id = KeyId::new();
        let cred_id = CredentialId::new();
        let mut live_host_cfg = HostConfig::new("live", "10.0.0.1", 22, "ops").expect("host");
        live_host_cfg.set_managed_key_id(Some(key_id));
        let host_live = live_host_cfg.id();
        let host_tomb = HostId::new();
        let ai_live = AiProviderId::new();
        let ai_tomb = AiProviderId::new();
        let mcp_server = shellune_core::ExternalMcpServerId::new();

        let key_meta = ManagedKeyMeta::new(
            key_id,
            "prod-key".to_owned(),
            "ssh-mldsa44-ed25519".to_owned(),
            "SHA256:testfp".to_owned(),
            "ssh-mldsa44-ed25519 AAAAtest".to_owned(),
            Some("ops@prod".to_owned()),
            VaultRecordVersion::new(1, "device-a"),
        );
        let original_key_created = key_meta.created_at();

        let cred_meta = CredentialMeta::new(
            cred_id,
            "shared-db".to_owned(),
            Some("admin".to_owned()),
            VaultRecordVersion::new(1, "device-a"),
        );
        let original_cred_created = cred_meta.created_at();

        let mut content = VaultContent::new();
        content
            .insert_key(VaultKeyRecord::new(
                key_meta.clone(),
                SecretString::new("PRIVATE-PEM-BODY".to_owned()),
            ))
            .expect("insert key");
        content
            .insert_credential(VaultCredentialRecord::new(
                cred_meta.clone(),
                SecretString::new("shared-pw".to_owned()),
            ))
            .expect("insert credential");
        content.set_host_secret(
            host_live,
            SecretString::new("remembered-host-pw".to_owned()),
            "device-a",
        );
        content.set_host_secret(
            host_tomb,
            SecretString::new("old-host-pw".to_owned()),
            "device-a",
        );
        content.remove_host_secret(host_tomb);
        content.set_ai_secret(
            ai_live,
            SecretString::new("sk-live-secret".to_owned()),
            "device-a",
        );
        content.set_ai_secret(
            ai_tomb,
            SecretString::new("sk-old-secret".to_owned()),
            "device-a",
        );
        content.remove_ai_secret(ai_tomb);
        let mut mcp_rec = shellune_storage::VaultMcpClientSecretRecord::default();
        mcp_rec.set_env("GITHUB_TOKEN", SecretString::new("ghp_preserve_me"));
        mcp_rec.set_header("Authorization", SecretString::new("Bearer preserve-hdr"));
        content.set_mcp_client_secret(mcp_server, mcp_rec);
        content.set_references(&[HostReference::of(&live_host_cfg)]);

        let host_key = HostKey::new(
            "ssh-ed25519".to_owned(),
            "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
            "AAAAhost".to_owned(),
        )
        .expect("valid host key");
        let mut trust = HostTrust::new();
        trust
            .accept("db.internal", 22, &host_key, 1_700_000_000)
            .expect("accept trust");
        content.set_trust(trust);

        let edited_key = renamed_key_meta(
            &key_meta,
            "prod-key-renamed".to_owned(),
            Some("ops2@prod".to_owned()),
            "device-b",
        );
        assert_eq!(edited_key.created_at(), original_key_created);
        assert_eq!(edited_key.version().device_id(), "device-b");
        replace_key_meta(&mut content, key_id, edited_key).expect("replace_key_meta succeeds");

        assert_eq!(
            content.host_secret(host_live).map(SecretString::expose),
            Some("remembered-host-pw"),
            "replace_key_meta must preserve live host secrets"
        );
        assert_eq!(
            content.host_secret_state(host_tomb),
            HostSecretState::Tombstoned,
            "replace_key_meta must preserve host secret tombstones"
        );
        assert_eq!(
            content.ai_secret(ai_live).map(SecretString::expose),
            Some("sk-live-secret"),
            "replace_key_meta must preserve live AI secrets"
        );
        assert_eq!(
            content.ai_secret_state(ai_tomb),
            AiSecretState::Tombstoned,
            "replace_key_meta must preserve AI secret tombstones"
        );
        let mcp_after_key = content
            .mcp_client_secret(mcp_server)
            .expect("replace_key_meta must preserve mcp_client_secrets");
        assert_eq!(
            mcp_after_key
                .env_value("GITHUB_TOKEN")
                .map(SecretString::expose),
            Some("ghp_preserve_me")
        );
        assert_eq!(
            mcp_after_key
                .header_value("Authorization")
                .map(SecretString::expose),
            Some("Bearer preserve-hdr")
        );
        assert!(
            content
                .trust()
                .entry_for("db.internal", 22, "ssh-ed25519")
                .is_some()
        );

        let edited_cred = renamed_credential_meta(
            &cred_meta,
            "shared-db-v2".to_owned(),
            Some("dba".to_owned()),
            "device-c",
        );
        assert_eq!(edited_cred.created_at(), original_cred_created);
        assert_eq!(edited_cred.version().device_id(), "device-c");
        replace_credential(
            &mut content,
            cred_id,
            edited_cred,
            SecretString::new("shared-pw-v2".to_owned()),
        )
        .expect("replace_credential succeeds");

        assert_eq!(
            content.host_secret(host_live).map(SecretString::expose),
            Some("remembered-host-pw"),
            "replace_credential must preserve live host secrets"
        );
        assert_eq!(
            content.host_secret_state(host_tomb),
            HostSecretState::Tombstoned,
            "replace_credential must preserve host secret tombstones"
        );
        assert_eq!(
            content.ai_secret(ai_live).map(SecretString::expose),
            Some("sk-live-secret"),
            "replace_credential must preserve live AI secrets"
        );
        assert_eq!(
            content.ai_secret_state(ai_tomb),
            AiSecretState::Tombstoned,
            "replace_credential must preserve AI secret tombstones"
        );
        let mcp_after_cred = content
            .mcp_client_secret(mcp_server)
            .expect("replace_credential must preserve mcp_client_secrets");
        assert_eq!(
            mcp_after_cred
                .env_value("GITHUB_TOKEN")
                .map(SecretString::expose),
            Some("ghp_preserve_me")
        );
        assert_eq!(
            mcp_after_cred
                .header_value("Authorization")
                .map(SecretString::expose),
            Some("Bearer preserve-hdr")
        );
        assert_eq!(
            content
                .credential(cred_id)
                .and_then(|rec| rec.secret())
                .map(SecretString::expose),
            Some("shared-pw-v2"),
            "replace_credential updates credential secret cleanly"
        );
    }

    #[test]
    fn write_private_export_sets_strict_permissions_and_writes_companion_pub() {
        let dir = std::env::temp_dir().join(format!("shellune-t4-export-{}", KeyId::new()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let priv_path = dir.join("id_mldsa44_ed25519");
        let pub_path = dir.join("id_mldsa44_ed25519.pub");

        write_private_export(&priv_path, b"PRIVATE-V1").expect("first private export");
        assert_eq!(std::fs::read(&priv_path).expect("read v1"), b"PRIVATE-V1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&priv_path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "private key export must be mode 0600");
        }

        // Atomic overwrite replaces cleanly without leaving part files behind.
        write_private_export(&priv_path, b"PRIVATE-V2").expect("overwrite private export");
        assert_eq!(std::fs::read(&priv_path).expect("read v2"), b"PRIVATE-V2");

        write_public_export(&pub_path, b"ssh-mldsa44-ed25519 AAAA\n").expect("write .pub");
        assert_eq!(
            std::fs::read(&pub_path).expect("read .pub"),
            b"ssh-mldsa44-ed25519 AAAA\n"
        );

        let entries: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 2, "no leftover temp files: {entries:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_lock_engages_without_biometrics_when_local_master_is_configured() {
        let auth = Arc::new(ScriptedAuthenticator::new(BiometricCapability::Unavailable));
        let mut lock = VaultLock {
            settings: SecuritySettings {
                biometric_unlock: Some(false),
                policy: LockPolicy::EverySensitiveOperation,
                idle_lock_minutes: None,
            },
            problem: None,
            authenticator: auth,
            local_master_configured: false,
            locked: false,
            verifying: false,
            pending: Vec::new(),
            idle_deadline: None,
            idle_generation: 0,
        };
        assert!(!lock.engaged());
        assert!(!lock.has_protection());

        lock.local_master_configured = true;
        assert!(lock.engaged());
        assert!(lock.verifies_every_operation());
        assert!(lock.has_protection());

        lock.settings.policy = LockPolicy::Disabled;
        assert!(!lock.engaged());
    }
}
