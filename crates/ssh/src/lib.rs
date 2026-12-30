//! SSH transport for Shellune: host trust, authentication and a remote PTY (R3, R4, R6, R8).
//!
//! The crate is render-independent and storage-independent on purpose. It executes
//! one connection attempt, reports what happened as events a window can poll, and
//! takes its trust decision from the caller, so the same code runs inside the
//! application, inside an integration test against a real OpenSSH server and inside
//! the unit tests of this crate.
//!
//! * [hostkey] turns a presented key into the algorithm and SHA-256 fingerprint the
//!   user compares;
//! * [keys] imports, generates and exports the OpenSSH keys the application vault
//!   keeps, and reports the public material and fingerprint a duplicate check or an
//!   `authorized_keys` line needs;
//! * [deploy] safely and idempotently installs a validated public key into a remote
//!   account's `~/.ssh/authorized_keys` over SFTP (`ssh-copy-id`);
//! * [auth] reads a private key file, decrypting it when a passphrase was given;
//! * [agent] reaches SSH_AUTH_SOCK, the Windows OpenSSH pipe or Pageant;
//! * [session] runs one direct attempt and the remote shell;
//! * [chain] runs an ordered jump chain, one trust decision and one confirmed
//!   ProxyCommand per hop, and cleans up from the far end when a hop fails;
//! * [proxy] dials a first hop through a SOCKS5 or HTTP CONNECT proxy and hands back
//!   the tunnel as the same kind of byte pipe;
//! * [transport] is the byte pipe a direct socket, a jump channel and a
//!   ProxyCommand all become after the chain has decided to open them;
//! * [sftp] browses directories over the connection the shell already authenticated;
//! * [transfer] moves file contents over that same connection, under a temporary name;
//! * [scp] copies a file or one chosen directory with the traditional SCP protocol, for
//!   a server that offers no SFTP subsystem;
//! * [forwarding] binds local and dynamic listeners and asks the server for remote
//!   ones, on the connection that is already authenticated;
//! * [direct] opens one `direct-tcpip` channel of that connection as a byte stream,
//!   for a protocol that rides on it, without a listener on this computer;
//! * [x11] bridges the X11 channels a server opens for a session to the local display,
//!   with a cookie of its own so the real one never leaves this machine;
//! * [error] keeps every failure free of credentials.

pub mod agent;
pub mod auth;
pub mod batch;
mod chain;
pub mod deploy;
pub mod direct;
pub mod error;
pub mod forwarding;
pub mod hostkey;
mod input;
pub mod keys;
pub mod monitor;
mod output;
pub mod platform;
pub mod pqc;
pub mod proxy;
mod scp;
pub mod security;
pub mod session;
pub mod sftp;
pub mod transfer;
mod transport;
pub mod x11;

#[cfg(test)]
mod stability_tests;

/// A disposable OpenSSH server, for the tests that need a real one.
#[cfg(any(test, feature = "test-support"))]
pub mod testserver;

/// An in-process SSH jump host, for the tests that need only a hop to go through.
#[cfg(any(test, feature = "test-support"))]
pub mod jumpserver;

/// A session whose events come from a test rather than from a server.
#[cfg(feature = "test-support")]
pub use session::ScriptedSession;

pub use agent::AgentForwardStatus;
pub use chain::{
    ChainEvent, ChainRequest, ChainSession, ConnectionProxy, HopAuth, connection_proxy,
};
pub use deploy::{
    AUTHORIZED_KEYS_MODE, DeployKeyError, DeployKeyOutcome, MAX_AUTHORIZED_KEYS_BYTES,
    SSH_DIR_MODE, deploy_public_key, verify_deployed_key_chain, verify_deployed_key_direct,
};
pub use direct::DirectTcpOpening;
pub use error::{ChainFailure, ConnectError, HopLocation, ProxyStage};
pub use forwarding::{ForwardCommand, ForwardEvent, ForwardFailure, ForwardLink, ForwardSpec};
pub use hostkey::{
    HostKeyPrompt, HostKeyVerdict, KnownHostEntry, KnownHostKey, KnownHostKeys, PresentedKey,
    ssh_randomart, ssh_randomart_from_fingerprint,
};
pub use keys::{
    DEFAULT_BCRYPT_ROUNDS, HIGH_BCRYPT_ROUNDS, KeyExportBundle, KeyExportOptions, ManagedKeyError,
    ManagedKeyKind, ManagedKeyPublic, ParsedAuthorizedKey, STANDARD_BCRYPT_ROUNDS,
    extract_authorized_key_identity, parse_authorized_key,
};
pub use monitor::{
    ContainerAction, ContainerEngine, ContainerEnginePreference, ContainerImage, ContainerInfo,
    ContainerNetwork, ContainerOverview, ContainerPrivilege, ContainerVolume, CpuCounter,
    DEFAULT_ACTION_MAX_BYTES, DEFAULT_CONTAINER_MAX_BYTES, DEFAULT_HISTORY_CAPACITY,
    DEFAULT_MONITOR_TIMEOUT, DEFAULT_PROCESS_MAX_BYTES, DEFAULT_RESOURCE_MAX_BYTES, DiskMountUsage,
    HostSystemInfo, MemoryUsage, MonitorError, NetInterfaceCounter, NetInterfaceRate,
    PROCESS_PROBE_COMMAND, ProcessEntry, ProcessSignal, RESOURCE_PROBE_COMMAND, RawResourceSample,
    ResourceSampler, ResourceSnapshot, ResourceTrendPoint, SwapUsage, compute_resource_snapshot,
    container_action_command, container_logs_command, container_overview_command,
    container_shell_command, image_remove_command, parse_container_overview,
    parse_container_overview_with_stderr, parse_processes, parse_resource_sample, probe_containers,
    probe_processes, probe_resources, process_signal_command, remove_container_image,
    run_container_action, send_process_signal, validate_container_ref,
};
pub use output::OutputReady;
pub use pqc::{
    ALG_MLDSA44_ED25519, ALG_MLDSA87_P384, CompositeAlgorithm, CompositeKeyError, CompositeSigner,
};
pub use security::{NegotiatedSecurity, client_config_with_profile, preferred_for_profile};
pub use session::{
    AUTH_CHALLENGE_TIMEOUT, AuthChallenge, AuthChallengePrompt, CONNECT_TIMEOUT, ConnectRequest,
    ExecError, ExecOutput, PtySize, RemoteEvent, RemoteSession, SharedSshTransport, ShellSession,
    TERM_VALUE, TrustAnswer,
};
pub use sftp::{
    DEFAULT_LIST_DIR_LIMIT, DEFAULT_PREVIEW_IMAGE_MAX_BYTES, DEFAULT_PREVIEW_TEXT_MAX_BYTES,
    DEFAULT_READ_TEXT_MAX_BYTES, FileLink, FileOpRequest, FileOpResponse, RemoteFileMeta,
    SftpBytesRead, SftpClient, SftpDeleteResult, SftpDirListing, SftpRenameResult, SftpTextRead,
    SftpTransferResult, SftpWriteResult, remote_file_changed,
};
pub use transfer::{TransferCommand, TransferLink, TransferRequest};
pub use transport::Cancel;
/// What a session's X11 forwarding is doing, and why it is not (R11).
pub use x11::{X11Failure, X11Status};
