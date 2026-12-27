//! How one connection attempt proves who the user is (R4).
//!
//! A method is created for a single attempt and dropped with it: the password and
//! the key passphrase live in [`SecretString`] and never become part of a host
//! record, and the key file is only ever named by its path. That is what keeps the
//! authentication path from being a way for a secret to reach storage, a log line or
//! an error message.

use crate::error::{AgentKind, SecretString};

/// Which kind of authentication an attempt uses.
///
/// The kind is what the shell can show, log and remember as a preference; it holds
/// no secret, which is why it is safe to put in a message or a test assertion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethodKind {
    /// Try what this computer already has - the system agent, then the usual key
    /// files - and a password when one was given, in that order.
    Auto,
    /// A password typed for this attempt.
    Password,
    /// A private key file that needs no passphrase.
    KeyFile,
    /// A private key file protected by a passphrase.
    EncryptedKeyFile,
    /// A key held by the system's SSH agent.
    Agent,
    /// A private key held by the application vault.
    ManagedKey,
}

impl AuthMethodKind {
    /// Every kind, in the order a chooser shows them.
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Password,
        Self::KeyFile,
        Self::EncryptedKeyFile,
        Self::Agent,
        Self::ManagedKey,
    ];

    /// Label used in the chooser and in log lines.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::Password => "Password",
            Self::KeyFile => "Key file",
            Self::EncryptedKeyFile => "Key file with passphrase",
            Self::Agent => "System agent",
            Self::ManagedKey => "Application key",
        }
    }

    /// Whether the kind needs a key file path.
    #[must_use]
    pub fn needs_key_path(self) -> bool {
        matches!(self, Self::KeyFile | Self::EncryptedKeyFile)
    }

    /// Whether the kind needs a passphrase next to the key path.
    #[must_use]
    pub fn needs_passphrase(self) -> bool {
        matches!(self, Self::EncryptedKeyFile)
    }

    /// Whether the kind needs a password.
    #[must_use]
    pub fn needs_password(self) -> bool {
        matches!(self, Self::Password)
    }

    /// Whether the kind can save and reuse a remembered password or passphrase.
    ///
    /// Automatic sign-in tries keys and agent first and falls back to a remembered
    /// password when one was saved, so it supports remembering a secret alongside
    /// password and encrypted-key sign-in.
    #[must_use]
    pub fn supports_remembered_secret(self) -> bool {
        matches!(self, Self::Password | Self::EncryptedKeyFile | Self::Auto)
    }

    /// Whether the kind can reference a vault-managed private key.
    ///
    /// Automatic sign-in probes a host's configured managed key before falling
    /// back to local files, agent, and password.
    #[must_use]
    pub fn supports_managed_key(self) -> bool {
        matches!(self, Self::ManagedKey | Self::Auto)
    }
}

/// The credentials of one connection attempt.
///
/// Deliberately not `Clone`: passing an attempt on moves it, so a secret is not
/// copied into a second place that would outlive the attempt.
#[derive(Debug)]
pub enum AuthMethod {
    /// A password, used once and zeroed when the attempt ends.
    Password {
        /// The typed password.
        password: SecretString,
    },
    /// A private key file, optionally protected by a passphrase.
    KeyFile {
        /// Path of the key file. Only the path is kept anywhere.
        path: String,
        /// The passphrase, when the file is encrypted.
        passphrase: Option<SecretString>,
    },
    /// A key the system agent holds.
    Agent {
        /// Which agent is used, so an unavailable one can be named.
        kind: AgentKind,
    },
    /// A managed private key decrypted in memory for this attempt only.
    ManagedKey {
        /// OpenSSH private key contents. They are never persisted in this model.
        private_key: SecretString,
    },
    /// Everything this computer can offer, tried in order until one is accepted:
    /// host-configured managed keys, host-configured key file paths, the agent's
    /// keys, then each default key file that opens without a passphrase, then the
    /// password when one was given. Nothing missing is an error by itself; only a
    /// server that refuses all of it is.
    Auto {
        /// Managed private key contents to try first (in memory only).
        managed_keys: Vec<SecretString>,
        /// Host-configured key file paths to try before the agent and default keys.
        preferred_keys: Vec<String>,
        /// The agent to ask, when there is one.
        agent: Option<AgentKind>,
        /// Default key file paths to try, in order. Only paths are kept.
        keys: Vec<String>,
        /// A password to fall back on.
        password: Option<SecretString>,
    },
}

impl AuthMethod {
    /// An automatic attempt using the agent, default key files, and an optional fallback password.
    #[must_use]
    pub fn auto(
        agent: Option<AgentKind>,
        keys: Vec<String>,
        password: Option<SecretString>,
    ) -> Self {
        Self::Auto {
            managed_keys: Vec::new(),
            preferred_keys: Vec::new(),
            agent,
            keys,
            password,
        }
    }

    /// Attaches host-configured managed private keys to an [`Self::Auto`] attempt.
    #[must_use]
    pub fn with_managed_keys(mut self, keys: Vec<SecretString>) -> Self {
        if let Self::Auto { managed_keys, .. } = &mut self {
            *managed_keys = keys;
        }
        self
    }

    /// Attaches host-configured key file paths to an [`Self::Auto`] attempt.
    #[must_use]
    pub fn with_preferred_keys(mut self, keys: Vec<String>) -> Self {
        if let Self::Auto { preferred_keys, .. } = &mut self {
            *preferred_keys = keys;
        }
        self
    }
    /// A password attempt.
    #[must_use]
    pub fn password(password: impl Into<String>) -> Self {
        Self::Password {
            password: SecretString::new(password),
        }
    }

    /// A key file attempt, encrypted when a passphrase is given.
    #[must_use]
    pub fn key_file(path: impl Into<String>, passphrase: Option<SecretString>) -> Self {
        Self::KeyFile {
            path: path.into(),
            passphrase,
        }
    }

    /// An agent attempt.
    #[must_use]
    pub fn agent(kind: AgentKind) -> Self {
        Self::Agent { kind }
    }

    /// A managed key attempt using private key contents already held in memory.
    #[must_use]
    pub fn managed_key(private_key: SecretString) -> Self {
        Self::ManagedKey { private_key }
    }

    /// Which kind of method this is.
    #[must_use]
    pub fn kind(&self) -> AuthMethodKind {
        match self {
            Self::Password { .. } => AuthMethodKind::Password,
            Self::KeyFile { passphrase, .. } => match passphrase {
                Some(_) => AuthMethodKind::EncryptedKeyFile,
                None => AuthMethodKind::KeyFile,
            },
            Self::Agent { .. } => AuthMethodKind::Agent,
            Self::ManagedKey { .. } => AuthMethodKind::ManagedKey,
            Self::Auto { .. } => AuthMethodKind::Auto,
        }
    }

    /// The key path, when the method uses one.
    #[must_use]
    pub fn key_path(&self) -> Option<&str> {
        match self {
            Self::KeyFile { path, .. } => Some(path),
            Self::Password { .. }
            | Self::Agent { .. }
            | Self::ManagedKey { .. }
            | Self::Auto { .. } => None,
        }
    }

    /// The agent kind, when the method uses one.
    #[must_use]
    pub fn agent_kind(&self) -> Option<AgentKind> {
        match self {
            Self::Agent { kind } => Some(*kind),
            Self::Auto { agent, .. } => *agent,
            Self::Password { .. } | Self::KeyFile { .. } | Self::ManagedKey { .. } => None,
        }
    }

    /// The managed private key contents, when this attempt uses one.
    #[must_use]
    pub fn private_key(&self) -> Option<&SecretString> {
        match self {
            Self::ManagedKey { private_key } => Some(private_key),
            Self::Password { .. }
            | Self::KeyFile { .. }
            | Self::Agent { .. }
            | Self::Auto { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_sign_in_method_prints_the_secret_it_carries() {
        const SECRET: &str = "hunter2-correct-horse";
        let secret = || SecretString::new(SECRET);
        let cases = [
            ("a bare secret", format!("{:?}", secret())),
            ("password", format!("{:?}", AuthMethod::password(SECRET))),
            (
                "encrypted key file",
                format!("{:?}", AuthMethod::key_file("/keys/id", Some(secret()))),
            ),
            (
                "application key",
                format!("{:?}", AuthMethod::managed_key(secret())),
            ),
            (
                "automatic with every fallback",
                format!(
                    "{:?}",
                    AuthMethod::auto(None, vec!["/keys/id".to_owned()], Some(secret()))
                        .with_managed_keys(vec![secret()])
                ),
            ),
        ];
        let leaks: Vec<_> = cases
            .iter()
            .filter(|(_, text)| text.contains(SECRET) || !text.contains("redacted"))
            .collect();
        assert!(leaks.is_empty(), "{leaks:#?}");
    }
}
