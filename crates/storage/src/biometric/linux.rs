//! Linux: no standalone desktop user verification prompt is available.
//!
//! Reading a locked Secret Service collection may trigger the desktop's own
//! keyring unlock prompt inside [`crate::SecretStore`], but Linux offers no
//! standalone, repeatable user-verification dialog that this module can raise
//! on demand. Reporting [`BiometricCapability::Unavailable`] here matches
//! [`verify`](SystemAuthenticator::verify) honestly so callers take the
//! explicit fallback path instead of entering a verification gate that can
//! only fail. This build reads no fprintd device, stores no fingerprint, and
//! does not present the three platforms as having the same strength.

use super::{BiometricAuthenticator, BiometricCapability, BiometricError, VerificationPrompt};

/// Linux system verifier: honestly reports no standalone verification prompt.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemAuthenticator;

impl SystemAuthenticator {
    /// No-op on Linux where capability is a constant with no system IPC.
    pub fn warm_capability() {}
}

impl BiometricAuthenticator for SystemAuthenticator {
    fn capability(&self) -> BiometricCapability {
        // Because `verify()` cannot raise a standalone desktop verification
        // prompt on Linux, `capability()` must report `Unavailable` so callers
        // never advertise or enter a verification path that always fails.
        BiometricCapability::Unavailable
    }

    fn verify(&self, _prompt: &VerificationPrompt) -> Result<(), BiometricError> {
        Err(BiometricError::Unavailable {
            reason: "the Secret Service asks for the user itself when a locked collection \
                     is read; there is no separate prompt to raise"
                .to_owned(),
        })
    }
}
