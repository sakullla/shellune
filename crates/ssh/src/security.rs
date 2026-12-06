//! SSH transport security profiles and per-hop negotiated-security telemetry (R2).
//!
//! Maps [`SshSecurityProfile`] (`Modern`, `StrictPostQuantum`, `LegacyCompat`) to
//! explicit `russh::Preferred` algorithm lists and turns `Handler::kex_done`
//! negotiation names into redacted [`NegotiatedSecurity`] records with
//! post-quantum KEX status and weak-crypto warnings.

use std::borrow::Cow;

use russh::keys::ssh_key::{Algorithm, EcdsaCurve, HashAlg};
use russh::{Names, Preferred, cipher, client, compression, kex, mac};
use shellune_core::{ConnectionPolicy, SshSecurityProfile};

const MODERN_KEX: &[kex::Name] = &[
    kex::MLKEM768X25519_SHA256,
    kex::CURVE25519,
    kex::CURVE25519_PRE_RFC_8731,
    kex::ECDH_SHA2_NISTP256,
    kex::ECDH_SHA2_NISTP384,
    kex::ECDH_SHA2_NISTP521,
    kex::DH_G18_SHA512,
    kex::DH_G17_SHA512,
    kex::DH_G16_SHA512,
    kex::DH_GEX_SHA256,
    kex::DH_G14_SHA256,
    kex::EXTENSION_SUPPORT_AS_CLIENT,
    kex::EXTENSION_SUPPORT_AS_SERVER,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
];

const STRICT_PQ_KEX: &[kex::Name] = &[
    kex::MLKEM768X25519_SHA256,
    kex::EXTENSION_SUPPORT_AS_CLIENT,
    kex::EXTENSION_SUPPORT_AS_SERVER,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
];

const LEGACY_COMPAT_KEX: &[kex::Name] = &[
    kex::MLKEM768X25519_SHA256,
    kex::CURVE25519,
    kex::CURVE25519_PRE_RFC_8731,
    kex::ECDH_SHA2_NISTP256,
    kex::ECDH_SHA2_NISTP384,
    kex::ECDH_SHA2_NISTP521,
    kex::DH_G18_SHA512,
    kex::DH_G17_SHA512,
    kex::DH_G16_SHA512,
    kex::DH_G15_SHA512,
    kex::DH_GEX_SHA256,
    kex::DH_G14_SHA256,
    kex::DH_G14_SHA1,
    kex::DH_GEX_SHA1,
    kex::DH_G1_SHA1,
    kex::EXTENSION_SUPPORT_AS_CLIENT,
    kex::EXTENSION_SUPPORT_AS_SERVER,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
];

const MODERN_HOST_KEYS: &[Algorithm] = &[
    Algorithm::Ed25519,
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    },
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP384,
    },
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP521,
    },
    Algorithm::Rsa {
        hash: Some(HashAlg::Sha512),
    },
    Algorithm::Rsa {
        hash: Some(HashAlg::Sha256),
    },
    Algorithm::Rsa { hash: None },
];

const STRICT_PQ_HOST_KEYS: &[Algorithm] = &[
    Algorithm::Ed25519,
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    },
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP384,
    },
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP521,
    },
    Algorithm::Rsa {
        hash: Some(HashAlg::Sha512),
    },
    Algorithm::Rsa {
        hash: Some(HashAlg::Sha256),
    },
];

const MODERN_CIPHERS: &[cipher::Name] = &[
    cipher::CHACHA20_POLY1305,
    cipher::AES_256_GCM,
    cipher::AES_128_GCM,
    cipher::AES_256_CTR,
    cipher::AES_192_CTR,
    cipher::AES_128_CTR,
];

const STRICT_PQ_CIPHERS: &[cipher::Name] = &[
    cipher::CHACHA20_POLY1305,
    cipher::AES_256_GCM,
    cipher::AES_128_GCM,
];

const LEGACY_COMPAT_CIPHERS: &[cipher::Name] = &[
    cipher::CHACHA20_POLY1305,
    cipher::AES_256_GCM,
    cipher::AES_128_GCM,
    cipher::AES_256_CTR,
    cipher::AES_192_CTR,
    cipher::AES_128_CTR,
    cipher::AES_256_CBC,
    cipher::AES_192_CBC,
    cipher::AES_128_CBC,
];

const MODERN_MACS: &[mac::Name] = &[
    mac::HMAC_SHA512_ETM,
    mac::HMAC_SHA256_ETM,
    mac::HMAC_SHA512,
    mac::HMAC_SHA256,
];

const STRICT_PQ_MACS: &[mac::Name] = &[mac::HMAC_SHA512_ETM, mac::HMAC_SHA256_ETM];

const LEGACY_COMPAT_MACS: &[mac::Name] = &[
    mac::HMAC_SHA512_ETM,
    mac::HMAC_SHA256_ETM,
    mac::HMAC_SHA512,
    mac::HMAC_SHA256,
    mac::HMAC_SHA1_ETM,
    mac::HMAC_SHA1,
];

const COMPRESSION_NONE_ONLY: &[compression::Name] = &[compression::NONE];

/// Builds `russh::Preferred` algorithm lists for a given [`SshSecurityProfile`] (R2).
#[must_use]
pub fn preferred_for_profile(profile: SshSecurityProfile) -> Preferred {
    match profile {
        SshSecurityProfile::Modern => Preferred {
            kex: Cow::Borrowed(MODERN_KEX),
            key: Cow::Borrowed(MODERN_HOST_KEYS),
            host_key_certificates: Cow::Borrowed(&[]),
            cipher: Cow::Borrowed(MODERN_CIPHERS),
            mac: Cow::Borrowed(MODERN_MACS),
            compression: Cow::Borrowed(COMPRESSION_NONE_ONLY),
        },
        SshSecurityProfile::StrictPostQuantum => Preferred {
            kex: Cow::Borrowed(STRICT_PQ_KEX),
            key: Cow::Borrowed(STRICT_PQ_HOST_KEYS),
            host_key_certificates: Cow::Borrowed(&[]),
            cipher: Cow::Borrowed(STRICT_PQ_CIPHERS),
            mac: Cow::Borrowed(STRICT_PQ_MACS),
            compression: Cow::Borrowed(COMPRESSION_NONE_ONLY),
        },
        SshSecurityProfile::LegacyCompat => Preferred {
            kex: Cow::Borrowed(LEGACY_COMPAT_KEX),
            key: Cow::Borrowed(MODERN_HOST_KEYS),
            host_key_certificates: Cow::Borrowed(&[]),
            cipher: Cow::Borrowed(LEGACY_COMPAT_CIPHERS),
            mac: Cow::Borrowed(LEGACY_COMPAT_MACS),
            compression: Cow::Borrowed(COMPRESSION_NONE_ONLY),
        },
    }
}

/// Builds a `russh::client::Config` applying both [`ConnectionPolicy`] and [`SshSecurityProfile`].
#[must_use]
pub fn client_config_with_profile(
    policy: &ConnectionPolicy,
    profile: SshSecurityProfile,
) -> client::Config {
    client::Config {
        nodelay: true,
        keepalive_interval: policy.keepalive_interval(),
        keepalive_max: policy.keepalive_max(),
        inactivity_timeout: policy.inactivity_timeout(),
        preferred: preferred_for_profile(profile),
        ..Default::default()
    }
}

/// Cryptographic parameters actually negotiated for one SSH hop (R2).
///
/// Built from `russh::client::Handler::kex_done` (never retaining any KEX shared
/// secret or credentials) and enriched with the authentication method once login
/// succeeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NegotiatedSecurity {
    /// Display label of this hop (e.g. `user@host:22` or `hop 1 "bastion" (user@host:22)`).
    pub hop_label: String,
    /// Negotiated key exchange algorithm name.
    pub kex: String,
    /// Negotiated server host key algorithm name.
    pub host_key_algorithm: String,
    /// Negotiated symmetric cipher name.
    pub cipher: String,
    /// Negotiated MAC algorithm name (`"implicit (AEAD)"` when AEAD cipher implies no separate MAC).
    pub mac: String,
    /// Authentication method that succeeded for this hop, when known.
    pub auth_method: Option<String>,
    /// Whether the negotiated KEX provides post-quantum confidentiality.
    pub post_quantum_kex: bool,
    /// Redacted security risk notices (e.g. classical-only KEX, SHA-1, CBC).
    pub warnings: Vec<String>,
}

impl NegotiatedSecurity {
    /// Constructs telemetry from raw algorithm names.
    #[must_use]
    pub fn from_algorithms(
        hop_label: impl Into<String>,
        kex: impl Into<String>,
        host_key_algorithm: impl Into<String>,
        cipher: impl Into<String>,
        mac: impl Into<String>,
    ) -> Self {
        let hop_label = hop_label.into();
        let kex = kex.into();
        let host_key_algorithm = host_key_algorithm.into();
        let cipher = cipher.into();
        let raw_mac = mac.into();
        let is_aead = is_aead_cipher(&cipher);
        let mac = if is_aead && (raw_mac.is_empty() || raw_mac == "none") {
            "implicit (AEAD)".to_owned()
        } else {
            raw_mac
        };
        let post_quantum_kex = is_post_quantum_kex_name(&kex);
        let warnings = collect_warnings(&kex, &host_key_algorithm, &cipher, &mac, post_quantum_kex);
        Self {
            hop_label,
            kex,
            host_key_algorithm,
            cipher,
            mac,
            auth_method: None,
            post_quantum_kex,
            warnings,
        }
    }

    /// Constructs telemetry from `russh::Names` delivered to `Handler::kex_done`.
    #[must_use]
    pub fn from_kex_names(hop_label: impl Into<String>, names: &Names) -> Self {
        Self::from_algorithms(
            hop_label,
            names.kex.as_ref().to_owned(),
            names.key.as_str().to_owned(),
            names.cipher.as_ref().to_owned(),
            names.client_mac.as_ref().to_owned(),
        )
    }

    /// Attaches the authentication method label (redacted, never containing secrets).
    #[must_use]
    pub fn with_auth_method(mut self, auth_method: impl Into<String>) -> Self {
        self.auth_method = Some(auth_method.into());
        self
    }

    /// Whether any weak-crypto or non-PQ warning was recorded.
    #[must_use]
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }

    /// Whether any legacy/weak classical primitive (SHA-1, CBC, 3DES, DSA) was negotiated.
    #[must_use]
    pub fn has_weak_crypto(&self) -> bool {
        is_weak_kex(&self.kex)
            || is_weak_host_key(&self.host_key_algorithm)
            || is_weak_cipher(&self.cipher)
            || is_weak_mac(&self.mac)
    }
}

/// Returns whether a KEX algorithm name provides hybrid post-quantum key exchange.
#[must_use]
pub fn is_post_quantum_kex_name(kex: &str) -> bool {
    let lower = kex.to_ascii_lowercase();
    lower.starts_with("mlkem") || lower.starts_with("sntrup")
}

fn is_aead_cipher(cipher: &str) -> bool {
    let lower = cipher.to_ascii_lowercase();
    lower.contains("gcm") || lower.contains("chacha20-poly1305")
}

fn is_weak_kex(kex: &str) -> bool {
    let lower = kex.to_ascii_lowercase();
    lower.contains("sha1") || lower.contains("group1-")
}

fn is_weak_host_key(host_key: &str) -> bool {
    matches!(host_key, "ssh-rsa" | "ssh-dss")
}

fn is_weak_cipher(cipher: &str) -> bool {
    let lower = cipher.to_ascii_lowercase();
    lower.contains("cbc") || lower.contains("3des") || lower == "none"
}

fn is_weak_mac(mac: &str) -> bool {
    let lower = mac.to_ascii_lowercase();
    lower.contains("sha1") || lower.contains("md5")
}

fn collect_warnings(
    kex: &str,
    host_key: &str,
    cipher: &str,
    mac: &str,
    post_quantum_kex: bool,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if !post_quantum_kex {
        warnings.push(
            "Classical-only key exchange negotiated; upgrade the server to OpenSSH 9.9+ for mlkem768x25519-sha256."
                .to_owned(),
        );
    }
    if is_weak_kex(kex) {
        warnings.push(format!(
            "Weak SHA-1 key exchange ({kex}) was negotiated; prefer curve25519-sha256 or mlkem768x25519-sha256."
        ));
    }
    if is_weak_host_key(host_key) {
        warnings.push(format!(
            "Weak host key algorithm ({host_key}) uses legacy signatures; prefer ssh-ed25519 or rsa-sha2-256/512."
        ));
    }
    if is_weak_cipher(cipher) {
        warnings.push(format!(
            "Legacy cipher ({cipher}) was negotiated; prefer chacha20-poly1305@openssh.com or aes256-gcm@openssh.com."
        ));
    }
    if is_weak_mac(mac) {
        warnings.push(format!(
            "Weak MAC ({mac}) was negotiated; prefer AEAD ciphers or hmac-sha2-256/512-etm@openssh.com."
        ));
    }
    warnings
}

/// Checks whether a transport error during handshake indicates algorithm negotiation
/// failure (used to produce clear diagnostics under [`SshSecurityProfile::StrictPostQuantum`]).
pub(crate) fn is_strict_pq_negotiation_failure(error: &crate::error::ConnectError) -> bool {
    match error {
        crate::error::ConnectError::Unreachable { reason } => {
            let lower = reason.to_ascii_lowercase();
            lower.contains("kex")
                || lower.contains("no common")
                || lower.contains("cipher")
                || lower.contains("mac")
                || lower.contains("key algorithm")
                || lower.contains("algorithm")
                || lower.contains("disconnect")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modern_profile_prefers_mlkem_first_and_excludes_sha1_cbc() {
        let pref = preferred_for_profile(SshSecurityProfile::Modern);
        assert_eq!(pref.kex[0], kex::MLKEM768X25519_SHA256);
        assert!(pref.kex.contains(&kex::CURVE25519));
        assert!(pref.kex.contains(&kex::ECDH_SHA2_NISTP256));
        assert!(!pref.kex.contains(&kex::DH_G14_SHA1));
        assert!(!pref.cipher.contains(&cipher::AES_256_CBC));
        assert!(!pref.mac.contains(&mac::HMAC_SHA1));
    }

    #[test]
    fn strict_post_quantum_profile_allows_only_mlkem_and_aead_and_no_sha1_rsa() {
        let pref = preferred_for_profile(SshSecurityProfile::StrictPostQuantum);
        let non_ext_kex: Vec<&kex::Name> = pref
            .kex
            .iter()
            .filter(|name| {
                !matches!(
                    **name,
                    kex::EXTENSION_SUPPORT_AS_CLIENT
                        | kex::EXTENSION_SUPPORT_AS_SERVER
                        | kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT
                        | kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER
                )
            })
            .collect();
        assert_eq!(non_ext_kex, vec![&kex::MLKEM768X25519_SHA256]);
        assert!(pref.cipher.iter().all(|c| is_aead_cipher(c.as_ref())));
        assert!(!pref.key.contains(&Algorithm::Rsa { hash: None }));
        assert!(pref.key.contains(&Algorithm::Rsa {
            hash: Some(HashAlg::Sha256)
        }));
    }

    #[test]
    fn legacy_compat_profile_appends_cbc_and_sha1_fallbacks_after_modern() {
        let pref = preferred_for_profile(SshSecurityProfile::LegacyCompat);
        assert_eq!(pref.kex[0], kex::MLKEM768X25519_SHA256);
        assert!(pref.kex.contains(&kex::DH_G14_SHA1));
        assert!(pref.cipher.contains(&cipher::AES_256_CBC));
        assert!(pref.mac.contains(&mac::HMAC_SHA1));
    }

    #[test]
    fn negotiated_security_classifies_pq_and_weak_crypto() {
        let strong = NegotiatedSecurity::from_algorithms(
            "deploy@prod:22",
            "mlkem768x25519-sha256",
            "ssh-ed25519",
            "chacha20-poly1305@openssh.com",
            "none",
        )
        .with_auth_method("publickey (ssh-mldsa44-ed25519)");
        assert!(strong.post_quantum_kex);
        assert!(!strong.has_warnings());
        assert!(!strong.has_weak_crypto());
        assert_eq!(strong.mac, "implicit (AEAD)");

        let weak = NegotiatedSecurity::from_algorithms(
            "admin@legacy:22",
            "diffie-hellman-group14-sha1",
            "ssh-rsa",
            "aes128-cbc",
            "hmac-sha1",
        );
        assert!(!weak.post_quantum_kex);
        assert!(weak.has_warnings());
        assert!(weak.has_weak_crypto());
        assert!(weak.warnings.len() >= 4, "{:?}", weak.warnings);
    }
}
