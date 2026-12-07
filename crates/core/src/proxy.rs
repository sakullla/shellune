//! The per-connection proxy a first hop is dialled through (R5).
//!
//! A [`ProxyConfig`] is configuration, not a connection: it names the kind of proxy,
//! where it listens and, when it asks for one, the user and the shared vault
//! credential that signs in to it. The proxy password itself never enters this record
//! or its file; only the vault identifier does, exactly as a host names its shared
//! credential. Nothing in this module dials, resolves a name or opens a socket.

use serde::{Deserialize, Serialize};

use crate::host::Port;
use crate::ids::CredentialId;

/// Which protocol the proxy speaks.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ProxyKind {
    /// A SOCKS5 proxy. The target name is handed to the proxy to resolve, so a name
    /// only the proxy's network knows still reaches its host.
    #[default]
    Socks5,
    /// An HTTP proxy that tunnels with `CONNECT`, optionally with Basic sign-in.
    HttpConnect,
}

impl ProxyKind {
    /// Every kind, in the order a chooser shows them.
    pub const ALL: [Self; 2] = [Self::Socks5, Self::HttpConnect];

    /// Short label used in the form and in diagnostics.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Socks5 => "SOCKS5",
            Self::HttpConnect => "HTTP CONNECT",
        }
    }

    /// The port a proxy of this kind usually listens on.
    #[must_use]
    pub fn default_port(self) -> u16 {
        match self {
            Self::Socks5 => 1080,
            Self::HttpConnect => 8080,
        }
    }
}

impl std::fmt::Display for ProxyKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Why a proxy configuration was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProxyProblem {
    /// The proxy address is empty or only whitespace.
    #[error("the proxy address cannot be empty")]
    EmptyHost,
    /// The proxy address contains whitespace and cannot be resolved.
    #[error("the proxy address cannot contain whitespace")]
    HostContainsWhitespace,
    /// The proxy port falls outside `1..=65535`.
    #[error("proxy port {value} is outside the valid range 1-65535")]
    PortOutOfRange {
        /// The rejected value, kept as an integer so the message is exact.
        value: u32,
    },
    /// The proxy user contains whitespace or a control character.
    #[error("the proxy user cannot contain whitespace")]
    UserContainsWhitespace,
}

/// Where a connection's first hop goes before it reaches its own address (R5).
///
/// Fields are private so every value went through [`ProxyConfig::new`] or the same
/// checks on the way in from storage.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "ProxyConfigWire")]
pub struct ProxyConfig {
    kind: ProxyKind,
    host: String,
    port: Port,
    /// The user the proxy signs in as, when it asks for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    /// The shared vault credential whose password signs in to the proxy.
    ///
    /// An identifier, never the password: the secret stays in the encrypted vault
    /// and is read only at the moment the proxy asks for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credential_id: Option<CredentialId>,
}

/// The stored shape of a proxy.
///
/// Unknown fields are refused: a proxy record carrying a password field is not one
/// this build wrote.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProxyConfigWire {
    kind: ProxyKind,
    host: String,
    port: Port,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    credential_id: Option<CredentialId>,
}

impl TryFrom<ProxyConfigWire> for ProxyConfig {
    type Error = ProxyProblem;

    fn try_from(wire: ProxyConfigWire) -> Result<Self, Self::Error> {
        let mut config = Self::new(wire.kind, wire.host, u32::from(wire.port.get()))?;
        config.set_user(wire.user)?;
        config.credential_id = wire.credential_id;
        Ok(config)
    }
}

impl ProxyConfig {
    /// A proxy without sign-in.
    ///
    /// # Errors
    ///
    /// Returns [`ProxyProblem`] for a blank or whitespace-containing address and for a
    /// port outside `1..=65535`.
    pub fn new(kind: ProxyKind, host: impl Into<String>, port: u32) -> Result<Self, ProxyProblem> {
        let host = host.into();
        let host = host.trim();
        if host.is_empty() {
            return Err(ProxyProblem::EmptyHost);
        }
        if host.chars().any(char::is_whitespace) {
            return Err(ProxyProblem::HostContainsWhitespace);
        }
        let port = Port::new(port).map_err(|_| ProxyProblem::PortOutOfRange { value: port })?;
        Ok(Self {
            kind,
            host: host.to_owned(),
            port,
            user: None,
            credential_id: None,
        })
    }

    /// Which protocol the proxy speaks.
    #[must_use]
    pub fn kind(&self) -> ProxyKind {
        self.kind
    }

    /// The proxy's host name or address.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The proxy's port.
    #[must_use]
    pub fn port(&self) -> Port {
        self.port
    }

    /// The user the proxy signs in as, when one was chosen.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// The shared vault credential that holds the proxy password, when one is named.
    #[must_use]
    pub fn credential_id(&self) -> Option<CredentialId> {
        self.credential_id
    }

    /// Whether connecting through this proxy reads a secret from the vault.
    #[must_use]
    pub fn reads_vault(&self) -> bool {
        self.credential_id.is_some()
    }

    /// `host:port` of the proxy, as one line for the form and diagnostics.
    #[must_use]
    pub fn endpoint(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Sets or clears the proxy user. A blank user clears it.
    ///
    /// # Errors
    ///
    /// Returns [`ProxyProblem::UserContainsWhitespace`] for a user with whitespace or a
    /// control character, which no proxy sign-in accepts.
    pub fn set_user(&mut self, user: Option<impl Into<String>>) -> Result<(), ProxyProblem> {
        let user = user
            .map(Into::into)
            .map(|user: String| user.trim().to_owned())
            .filter(|user| !user.is_empty());
        if user
            .as_deref()
            .is_some_and(|user| user.chars().any(|c| c.is_whitespace() || c.is_control()))
        {
            return Err(ProxyProblem::UserContainsWhitespace);
        }
        self.user = user;
        Ok(())
    }

    /// Names or clears the vault credential that signs in to the proxy.
    pub fn set_credential_id(&mut self, id: Option<CredentialId>) {
        self.credential_id = id;
    }

    /// The same proxy with a user and a credential, for builders and tests.
    ///
    /// # Errors
    ///
    /// See [`Self::set_user`].
    pub fn with_sign_in(
        mut self,
        user: impl Into<String>,
        credential_id: Option<CredentialId>,
    ) -> Result<Self, ProxyProblem> {
        self.set_user(Some(user))?;
        self.credential_id = credential_id;
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_keeps_its_kind_address_port_and_sign_in() {
        let credential = CredentialId::new();
        let proxy = ProxyConfig::new(ProxyKind::HttpConnect, "  proxy.corp  ", 3128)
            .expect("valid")
            .with_sign_in(" alice ", Some(credential))
            .expect("valid user");
        assert_eq!(proxy.kind(), ProxyKind::HttpConnect);
        assert_eq!(proxy.host(), "proxy.corp");
        assert_eq!(proxy.port().get(), 3128);
        assert_eq!(proxy.user(), Some("alice"));
        assert_eq!(proxy.credential_id(), Some(credential));
        assert!(proxy.reads_vault());
        assert_eq!(proxy.endpoint(), "proxy.corp:3128");
    }

    #[test]
    fn an_unusable_proxy_is_refused_with_its_reason() {
        assert_eq!(
            ProxyConfig::new(ProxyKind::Socks5, "  ", 1080),
            Err(ProxyProblem::EmptyHost)
        );
        assert_eq!(
            ProxyConfig::new(ProxyKind::Socks5, "a b", 1080),
            Err(ProxyProblem::HostContainsWhitespace)
        );
        assert_eq!(
            ProxyConfig::new(ProxyKind::Socks5, "proxy", 0),
            Err(ProxyProblem::PortOutOfRange { value: 0 })
        );
        let mut proxy = ProxyConfig::new(ProxyKind::Socks5, "proxy", 1080).expect("valid");
        assert_eq!(
            proxy.set_user(Some("a b")),
            Err(ProxyProblem::UserContainsWhitespace)
        );
    }

    #[test]
    fn a_stored_proxy_round_trips_without_a_credential_shaped_key() {
        let proxy = ProxyConfig::new(ProxyKind::Socks5, "10.0.0.1", 1080)
            .expect("valid")
            .with_sign_in("bob", Some(CredentialId::new()))
            .expect("valid");
        let text = serde_json::to_string(&proxy).expect("encodes");
        assert!(text.contains("\"kind\":\"socks5\""), "{text}");
        assert!(!text.contains("password"), "{text}");
        let back: ProxyConfig = serde_json::from_str(&text).expect("decodes");
        assert_eq!(back, proxy);
        let plain = ProxyConfig::new(ProxyKind::HttpConnect, "p", 8080).expect("valid");
        assert_eq!(
            serde_json::to_string(&plain).expect("encodes"),
            r#"{"kind":"http_connect","host":"p","port":8080}"#
        );
    }

    #[test]
    fn a_stored_proxy_with_a_password_or_a_bad_port_is_refused() {
        assert!(
            serde_json::from_str::<ProxyConfig>(
                r#"{"kind":"socks5","host":"p","port":1080,"password":"x"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<ProxyConfig>(r#"{"kind":"socks5","host":"p","port":0}"#)
                .is_err()
        );
    }
}
