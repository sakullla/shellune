//! Server identity: the algorithm, the SHA-256 fingerprint and the decision (R6).
//!
//! The fingerprint is computed here, from the key's own wire encoding, in the form
//! "ssh-keygen -lf" prints. That matters: the user compares the value on screen with
//! the one the server's administrator can run the same command for, so a fingerprint
//! this build made up, truncated or padded differently would be useless.
//!
//! The module also carries the three answers a trust store can give, so the decision
//! is made once in the domain and the transport only executes it.

use russh::keys::PublicKeyOrCertificate;
use russh::keys::ssh_key::PublicKey;
use sha2::{Digest, Sha256};

/// A server identity as it was presented during the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresentedKey {
    /// Algorithm the server named, for example ssh-ed25519.
    pub algorithm: String,
    /// The SHA256 fingerprint, in the form ssh-keygen prints it.
    pub fingerprint: String,
    /// Base64 of the key's wire encoding, which is what the fingerprint covers.
    pub public_key: String,
}

impl PresentedKey {
    /// Reads a public key into the form the user can compare.
    ///
    /// Returns None when the key has no wire encoding or the digest is not a
    /// SHA-256, because a value that cannot be compared must not be shown as if it
    /// were verifiable.
    #[must_use]
    pub fn from_public_key(key: &PublicKey) -> Option<Self> {
        let bytes = key.to_bytes().ok()?;
        let digest = Sha256::digest(&bytes);
        let fingerprint = shellune_core::sha256_fingerprint(&digest)?;
        Some(Self {
            algorithm: key.algorithm().to_string(),
            fingerprint,
            public_key: base64(&bytes),
        })
    }

    /// Reads the key the server presented, whether it is a plain key or a
    /// certificate.
    #[must_use]
    pub fn from_server_key(key: &PublicKeyOrCertificate) -> Option<Self> {
        match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => Self::from_public_key(key),
            PublicKeyOrCertificate::Certificate(certificate) => {
                // A certificate answers on behalf of the key it certifies, and that
                // key is what the user compares.
                let key = PublicKey::new(certificate.public_key().clone(), "");
                Self::from_public_key(&key)
            }
        }
    }

    /// Renders an OpenSSH-style Drunken Bishop SHA-256 randomart diagram for this key (R3).
    #[must_use]
    pub fn randomart(&self) -> Option<String> {
        ssh_randomart_from_fingerprint(&self.algorithm, &self.fingerprint)
    }
}

/// One trusted server identity entry `(algorithm, fingerprint)` for a host and port (R3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHostEntry {
    /// SSH host key algorithm (for example `ssh-ed25519` or `ecdsa-sha2-nistp256`).
    pub algorithm: String,
    /// OpenSSH SHA-256 fingerprint (`SHA256:...`).
    pub fingerprint: String,
}

impl KnownHostEntry {
    /// Builds a trusted `(algorithm, fingerprint)` pair.
    #[must_use]
    pub fn new(algorithm: impl Into<String>, fingerprint: impl Into<String>) -> Self {
        Self {
            algorithm: algorithm.into(),
            fingerprint: fingerprint.into(),
        }
    }
}

/// Verdict produced by comparing a server's presented key against [`KnownHostKeys`] (R3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyVerdict {
    /// The exact `(algorithm, fingerprint)` (or legacy single fingerprint) is trusted.
    Trusted,
    /// No key is trusted for this host and port yet.
    Unknown,
    /// Other algorithms are trusted for this host and port, but this algorithm is new.
    AdditionalAlgorithm {
        /// Existing trusted identities for this host and port.
        existing: Vec<KnownHostEntry>,
    },
    /// Same algorithm (or legacy single-key record) already has a different trusted fingerprint.
    Changed {
        /// The trusted fingerprint that contradicts the presented key.
        stored_fingerprint: String,
        /// The stored algorithm, when known.
        stored_algorithm: Option<String>,
    },
}

/// Multi-algorithm host trust set passed into an SSH handshake (R3).
///
/// Supports both modern multi-algorithm trust entries `(algorithm, fingerprint)`
/// and legacy single-fingerprint [`KnownHostKey`] values so callers can migrate
/// cleanly without losing strict mismatch blocking.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct KnownHostKeys {
    entries: Vec<KnownHostEntry>,
    legacy: Option<KnownHostKey>,
}

impl KnownHostKeys {
    /// An empty trust set (no identity accepted yet).
    #[must_use]
    pub fn unknown() -> Self {
        Self::default()
    }

    /// Builds a multi-algorithm trust set from all trusted entries for one `(host, port)`.
    #[must_use]
    pub fn from_entries(entries: Vec<KnownHostEntry>) -> Self {
        Self {
            entries,
            legacy: None,
        }
    }

    /// All explicitly recorded `(algorithm, fingerprint)` entries, if any.
    #[must_use]
    pub fn entries(&self) -> &[KnownHostEntry] {
        &self.entries
    }

    /// Evaluates a presented server key against the stored trust set.
    ///
    /// Rules:
    /// * Same `(algorithm, fingerprint)` -> [`HostKeyVerdict::Trusted`].
    /// * Same `algorithm` with a different fingerprint -> [`HostKeyVerdict::Changed`] (strict block).
    /// * Different `algorithm` when other algorithms exist -> [`HostKeyVerdict::AdditionalAlgorithm`].
    /// * No records -> [`HostKeyVerdict::Unknown`].
    #[must_use]
    pub fn verdict(&self, presented: &PresentedKey) -> HostKeyVerdict {
        if let Some(legacy) = &self.legacy {
            return match legacy {
                KnownHostKey::Trusted { fingerprint } if *fingerprint == presented.fingerprint => {
                    HostKeyVerdict::Trusted
                }
                KnownHostKey::Trusted { fingerprint } => HostKeyVerdict::Changed {
                    stored_fingerprint: fingerprint.clone(),
                    stored_algorithm: None,
                },
                KnownHostKey::Changed {
                    algorithm,
                    fingerprint,
                } => HostKeyVerdict::Changed {
                    stored_fingerprint: fingerprint.clone(),
                    stored_algorithm: Some(algorithm.clone()),
                },
                KnownHostKey::Unknown => HostKeyVerdict::Unknown,
            };
        }

        if self.entries.is_empty() {
            return HostKeyVerdict::Unknown;
        }
        if let Some(existing) = self
            .entries
            .iter()
            .find(|entry| entry.algorithm == presented.algorithm)
        {
            if existing.fingerprint == presented.fingerprint {
                HostKeyVerdict::Trusted
            } else {
                HostKeyVerdict::Changed {
                    stored_fingerprint: existing.fingerprint.clone(),
                    stored_algorithm: Some(existing.algorithm.clone()),
                }
            }
        } else {
            HostKeyVerdict::AdditionalAlgorithm {
                existing: self.entries.clone(),
            }
        }
    }
}

impl From<KnownHostKey> for KnownHostKeys {
    fn from(legacy: KnownHostKey) -> Self {
        Self {
            entries: Vec::new(),
            legacy: Some(legacy),
        }
    }
}

/// Renders an OpenSSH-compatible Drunken Bishop randomart diagram from a 32-byte
/// SHA-256 public key digest (R3).
#[must_use]
pub fn ssh_randomart(algorithm: &str, sha256_digest: &[u8; 32]) -> String {
    const WIDTH: usize = 17;
    const HEIGHT: usize = 9;
    const AUGMENTATION: &[u8; 17] = b" .o+=*BOX@%&#/^SE";

    let mut field = [[0u8; WIDTH]; HEIGHT];
    let mut x: usize = WIDTH / 2;
    let mut y: usize = HEIGHT / 2;

    for &byte in sha256_digest {
        let mut input = byte;
        for _ in 0..4 {
            if (input & 0x01) != 0 {
                x = (x + 1).min(WIDTH - 1);
            } else {
                x = x.saturating_sub(1);
            }
            if (input & 0x02) != 0 {
                y = (y + 1).min(HEIGHT - 1);
            } else {
                y = y.saturating_sub(1);
            }
            if field[y][x] < 14 {
                field[y][x] += 1;
            }
            input >>= 2;
        }
    }

    field[HEIGHT / 2][WIDTH / 2] = 15; // 'S'
    field[y][x] = 16; // 'E'

    let header = randomart_header_label(algorithm);
    let mut out = String::with_capacity((WIDTH + 3) * (HEIGHT + 2));
    push_randomart_border(&mut out, &header, WIDTH);
    out.push('\n');
    for row in &field {
        out.push('|');
        for &cell in row {
            let idx = usize::from(cell).min(AUGMENTATION.len() - 1);
            out.push(AUGMENTATION[idx] as char);
        }
        out.push('|');
        out.push('\n');
    }
    push_randomart_border(&mut out, "SHA256", WIDTH);
    out
}

/// Renders an OpenSSH Drunken Bishop randomart diagram from an OpenSSH `SHA256:...`
/// fingerprint string (R3).
#[must_use]
pub fn ssh_randomart_from_fingerprint(algorithm: &str, fingerprint: &str) -> Option<String> {
    let body = fingerprint.strip_prefix("SHA256:")?;
    let bytes = decode_unpadded_base64(body)?;
    let digest: [u8; 32] = bytes.try_into().ok()?;
    Some(ssh_randomart(algorithm, &digest))
}

fn randomart_header_label(algorithm: &str) -> String {
    match algorithm {
        "ssh-ed25519" => "ED25519 256".to_owned(),
        "ecdsa-sha2-nistp256" => "ECDSA 256".to_owned(),
        "ecdsa-sha2-nistp384" => "ECDSA 384".to_owned(),
        "ecdsa-sha2-nistp521" => "ECDSA 521".to_owned(),
        "ssh-rsa" | "rsa-sha2-256" | "rsa-sha2-512" => "RSA".to_owned(),
        "ssh-mldsa44-ed25519" => "MLDSA44+ED".to_owned(),
        "ssh-mldsa87-p384" => "MLDSA87+P384".to_owned(),
        other => other.chars().take(13).collect(),
    }
}

fn push_randomart_border(out: &mut String, label: &str, width: usize) {
    let bracketed = format!("[{label}]");
    let label_len = bracketed.chars().count();
    out.push('+');
    if label_len >= width {
        for ch in bracketed.chars().take(width) {
            out.push(ch);
        }
    } else {
        let dashes = width - label_len;
        let left = dashes / 2;
        let right = dashes - left;
        for _ in 0..left {
            out.push('-');
        }
        out.push_str(&bracketed);
        for _ in 0..right {
            out.push('-');
        }
    }
    out.push('+');
}

fn decode_unpadded_base64(input: &str) -> Option<Vec<u8>> {
    fn val(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let rem = bytes.len() % 4;
    if rem == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    for chunk in bytes.chunks(4) {
        match chunk.len() {
            4 => {
                let a = u32::from(val(chunk[0])?);
                let b = u32::from(val(chunk[1])?);
                let c = u32::from(val(chunk[2])?);
                let d = u32::from(val(chunk[3])?);
                let n = (a << 18) | (b << 12) | (c << 6) | d;
                out.push(((n >> 16) & 0xff) as u8);
                out.push(((n >> 8) & 0xff) as u8);
                out.push((n & 0xff) as u8);
            }
            3 => {
                let a = u32::from(val(chunk[0])?);
                let b = u32::from(val(chunk[1])?);
                let c = u32::from(val(chunk[2])?);
                let n = (a << 18) | (b << 12) | (c << 6);
                out.push(((n >> 16) & 0xff) as u8);
                out.push(((n >> 8) & 0xff) as u8);
            }
            2 => {
                let a = u32::from(val(chunk[0])?);
                let b = u32::from(val(chunk[1])?);
                let n = (a << 18) | (b << 12);
                out.push(((n >> 16) & 0xff) as u8);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// What the stored trust records say about a host, before the connection is made.
///
/// The SSH layer only executes this decision: it never decides that a new identity
/// may replace a trusted one, which is why there is no "replace" variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KnownHostKey {
    /// The identity below was accepted earlier.
    Trusted {
        /// The fingerprint that was accepted.
        fingerprint: String,
    },
    /// Nothing was accepted for this host and port yet.
    Unknown,
    /// Another identity is trusted, and it is not the one that will be presented.
    Changed {
        /// Algorithm of the identity that was accepted earlier.
        algorithm: String,
        /// Fingerprint of the identity that was accepted earlier.
        fingerprint: String,
    },
}

impl KnownHostKey {
    /// The fingerprint that was trusted before, when there is one.
    #[must_use]
    pub fn trusted_fingerprint(&self) -> Option<&str> {
        match self {
            Self::Trusted { fingerprint } | Self::Changed { fingerprint, .. } => {
                Some(fingerprint.as_str())
            }
            Self::Unknown => None,
        }
    }

    /// Whether a connection may go ahead without asking the user.
    #[must_use]
    pub fn is_trusted(&self) -> bool {
        matches!(self, Self::Trusted { .. })
    }
}

/// The question the shell has to ask before an unknown identity is used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKeyPrompt {
    /// Host the identity belongs to.
    pub host: String,
    /// Port the identity belongs to.
    pub port: u16,
    /// The identity the server presented.
    pub presented: PresentedKey,
}

impl HostKeyPrompt {
    /// The key algorithm, for the dialog.
    #[must_use]
    pub fn algorithm(&self) -> &str {
        &self.presented.algorithm
    }

    /// The SHA-256 fingerprint, for the dialog.
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.presented.fingerprint
    }
}

/// Base64 with the standard alphabet, unpadded like OpenSSH's own output.
fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut encoded = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = chunk.get(1).copied().map(u32::from);
        let third = chunk.get(2).copied().map(u32::from);

        encoded.push(ALPHABET[(first >> 2) as usize] as char);
        encoded
            .push(ALPHABET[(((first & 0b11) << 4) | (second.unwrap_or(0) >> 4)) as usize] as char);
        if let Some(second) = second {
            encoded.push(
                ALPHABET[(((second & 0b1111) << 2) | (third.unwrap_or(0) >> 6)) as usize] as char,
            );
        }
        if let Some(third) = third {
            encoded.push(ALPHABET[(third & 0b11_1111) as usize] as char);
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPENSSH_FINGERPRINT: &str = "SHA256:8+HA+E5YsqRWqqxmpffeTaHgqhRIo5IyTrPplzBBMeY";

    #[test]
    fn known_host_keys_handles_multi_algorithm_verdicts() {
        let ed_fp = OPENSSH_FINGERPRINT.to_owned();
        let ecdsa_fp = shellune_core::sha256_fingerprint(&[9u8; 32]).expect("fp");
        let other_ed_fp = shellune_core::sha256_fingerprint(&[7u8; 32]).expect("fp");

        let presented_ed = PresentedKey {
            algorithm: "ssh-ed25519".to_owned(),
            fingerprint: ed_fp.clone(),
            public_key: "AAAAC3NzaC1lZDI1NTE5".to_owned(),
        };
        let presented_ecdsa = PresentedKey {
            algorithm: "ecdsa-sha2-nistp256".to_owned(),
            fingerprint: ecdsa_fp.clone(),
            public_key: "AAAAE2VjZHNh".to_owned(),
        };
        let presented_ed_changed = PresentedKey {
            algorithm: "ssh-ed25519".to_owned(),
            fingerprint: other_ed_fp,
            public_key: "AAAAC3NzaC1lZDI1NTE5diff".to_owned(),
        };

        assert_eq!(
            KnownHostKeys::unknown().verdict(&presented_ed),
            HostKeyVerdict::Unknown
        );

        let keys = KnownHostKeys::from_entries(vec![KnownHostEntry::new("ssh-ed25519", &ed_fp)]);
        assert_eq!(keys.verdict(&presented_ed), HostKeyVerdict::Trusted);
        assert_eq!(
            keys.verdict(&presented_ecdsa),
            HostKeyVerdict::AdditionalAlgorithm {
                existing: vec![KnownHostEntry::new("ssh-ed25519", &ed_fp)],
            }
        );
        assert_eq!(
            keys.verdict(&presented_ed_changed),
            HostKeyVerdict::Changed {
                stored_fingerprint: ed_fp.clone(),
                stored_algorithm: Some("ssh-ed25519".to_owned()),
            }
        );
    }
}
