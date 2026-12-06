//! Standard IETF composite post-quantum SSH signatures (R1, R13).
//!
//! Implements the two standard composite algorithms specified by
//! `draft-ietf-sshm-composite-sigs` (OpenSSH 10.6+):
//!
//! * `ssh-mldsa44-ed25519`: ML-DSA-44 + Ed25519
//! * `ssh-mldsa87-p384`: ML-DSA-87 + ECDSA NIST P-384
//!
//! Experimental `@openssh.com` post-quantum suffixes and SLH-DSA are explicitly
//! excluded (R13). Private seeds and scalars are held in zeroizing buffers and
//! never appear in error messages or `Debug` output.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use ed25519_dalek::{
    Signature as Ed25519Signature, SigningKey as Ed25519SigningKey,
    VerifyingKey as Ed25519VerifyingKey,
};
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, MlDsa44, MlDsa87, Seed, Signature as MlDsaSignature,
    SigningKey as MlDsaSigningKey, VerifyingKey as MlDsaVerifyingKey,
};
use p384::ecdsa::{
    Signature as P384Signature, SigningKey as P384SigningKey, VerifyingKey as P384VerifyingKey,
};
use russh::Signer as RusshSigner;
use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_key::private::{KeypairData, OpaqueKeypair};
use russh::keys::ssh_key::public::{KeyData, OpaquePublicKey};
use russh::keys::ssh_key::{self, Algorithm, HashAlg, PrivateKey, PublicKey};
use sha2::{Digest, Sha512};
use signature::{Keypair as _, Signer as _, Verifier as _};
use ssh_encoding::{Decode as _, Encode as _, Reader as _};
use zeroize::Zeroizing;

/// Standard IETF algorithm identifier for ML-DSA-44 + Ed25519 composite signatures.
pub const ALG_MLDSA44_ED25519: &str = "ssh-mldsa44-ed25519";

/// Standard IETF algorithm identifier for ML-DSA-87 + ECDSA P-384 composite signatures.
pub const ALG_MLDSA87_P384: &str = "ssh-mldsa87-p384";

/// Domain-separation prefix for composite signatures (`draft-ietf-sshm-composite-sigs`).
const COMPOSITE_PREHASH_PREFIX: &[u8] = b"CompositeAlgorithmSignatures2025";

/// Size of an ML-DSA-44 seed in bytes.
const MLDSA_SEED_LEN: usize = 32;
/// Size of an Ed25519 seed in bytes.
const ED25519_SEED_LEN: usize = 32;
/// Size of an encoded ML-DSA-44 public key in bytes.
pub const MLDSA44_PUBLIC_KEY_LEN: usize = 1312;
/// Size of an encoded Ed25519 public key in bytes.
pub const ED25519_PUBLIC_KEY_LEN: usize = 32;
/// Combined public key payload size for `ssh-mldsa44-ed25519`.
pub const MLDSA44_ED25519_PUBLIC_LEN: usize = MLDSA44_PUBLIC_KEY_LEN + ED25519_PUBLIC_KEY_LEN;
/// Combined private key payload size for `ssh-mldsa44-ed25519`.
pub const MLDSA44_ED25519_PRIVATE_LEN: usize = MLDSA_SEED_LEN + ED25519_SEED_LEN;
/// Size of an encoded ML-DSA-44 signature in bytes.
pub const MLDSA44_SIGNATURE_LEN: usize = 2420;
/// Size of an encoded Ed25519 signature in bytes.
pub const ED25519_SIGNATURE_LEN: usize = 64;
/// Combined raw signature payload size for `ssh-mldsa44-ed25519`.
pub const MLDSA44_ED25519_SIGNATURE_LEN: usize = MLDSA44_SIGNATURE_LEN + ED25519_SIGNATURE_LEN;

/// Size of an encoded ML-DSA-87 public key in bytes.
pub const MLDSA87_PUBLIC_KEY_LEN: usize = 2592;
/// Size of an encoded ML-DSA-87 signature in bytes.
pub const MLDSA87_SIGNATURE_LEN: usize = 4627;
/// Size of an uncompressed SEC1 NIST P-384 public key point (`0x04 || X[48] || Y[48]`).
pub const P384_UNCOMPRESSED_POINT_LEN: usize = 97;
/// Field element byte length for NIST P-384.
const P384_SCALAR_LEN: usize = 48;

/// Supported standard composite post-quantum SSH signature algorithms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompositeAlgorithm {
    /// `ssh-mldsa44-ed25519` (ML-DSA-44 + Ed25519).
    MlDsa44Ed25519,
    /// `ssh-mldsa87-p384` (ML-DSA-87 + ECDSA NIST P-384).
    MlDsa87P384,
}

impl CompositeAlgorithm {
    /// All supported standard composite algorithms.
    pub const ALL: [Self; 2] = [Self::MlDsa44Ed25519, Self::MlDsa87P384];

    /// Standard SSH wire/config algorithm identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MlDsa44Ed25519 => ALG_MLDSA44_ED25519,
            Self::MlDsa87P384 => ALG_MLDSA87_P384,
        }
    }

    /// Short human-readable label for key lists and profiles.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MlDsa44Ed25519 => "ML-DSA-44 + Ed25519",
            Self::MlDsa87P384 => "ML-DSA-87 + ECDSA P-384",
        }
    }

    /// Parses a standard composite algorithm identifier.
    ///
    /// Rejects SLH-DSA, legacy `@openssh.com` experimental names, and unknown names.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            ALG_MLDSA44_ED25519 => Some(Self::MlDsa44Ed25519),
            ALG_MLDSA87_P384 => Some(Self::MlDsa87P384),
            _ => None,
        }
    }

    /// Detects whether an `ssh_key::Algorithm` is one of the supported standard
    /// composite post-quantum algorithms.
    #[must_use]
    pub fn from_algorithm(algorithm: &Algorithm) -> Option<Self> {
        Self::parse(algorithm.as_str())
    }

    /// Returns the `ssh_key::Algorithm` value for this composite algorithm.
    pub fn to_algorithm(self) -> Result<Algorithm, CompositeKeyError> {
        Algorithm::new(self.as_str())
            .map_err(|error| CompositeKeyError::Encoding(error.to_string()))
    }
}

impl fmt::Display for CompositeAlgorithm {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Errors produced while generating, parsing, signing, or verifying composite PQ keys.
///
/// Never includes secret seeds, private scalars, or passphrases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompositeKeyError {
    /// The key is not one of the supported standard composite post-quantum algorithms.
    UnsupportedAlgorithm(String),
    /// The encoded key material has invalid lengths or fails structural validation.
    InvalidKey(String),
    /// The public key stored alongside a private key does not match the derived public key.
    PublicKeyMismatch,
    /// Signing failed due to RNG or encoding failure.
    SigningFailed(String),
    /// The signature encoding is malformed or cryptographic verification failed.
    VerificationFailed(String),
    /// SSH wire or OpenSSH format encoding failed.
    Encoding(String),
}

impl fmt::Display for CompositeKeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedAlgorithm(alg) => {
                write!(formatter, "unsupported composite algorithm: {alg}")
            }
            Self::InvalidKey(reason) => {
                write!(formatter, "invalid composite key encoding: {reason}")
            }
            Self::PublicKeyMismatch => {
                formatter.write_str("composite private key does not match its embedded public key")
            }
            Self::SigningFailed(reason) => {
                write!(formatter, "composite signature generation failed: {reason}")
            }
            Self::VerificationFailed(reason) => {
                write!(
                    formatter,
                    "composite signature verification failed: {reason}"
                )
            }
            Self::Encoding(reason) => write!(formatter, "SSH encoding error: {reason}"),
        }
    }
}

impl std::error::Error for CompositeKeyError {}

impl From<russh::SendError> for CompositeKeyError {
    fn from(error: russh::SendError) -> Self {
        Self::SigningFailed(error.to_string())
    }
}

/// Builds the domain-separated composite pre-hash message:
/// `M' = "CompositeAlgorithmSignatures2025" || Label || 0u8 || SHA512(M)`.
#[must_use]
pub fn build_prehash(algorithm: CompositeAlgorithm, message: &[u8]) -> Vec<u8> {
    let label = algorithm.as_str().as_bytes();
    let digest = Sha512::digest(message);
    let mut out =
        Vec::with_capacity(COMPOSITE_PREHASH_PREFIX.len() + label.len() + 1 + digest.len());
    out.extend_from_slice(COMPOSITE_PREHASH_PREFIX);
    out.extend_from_slice(label);
    out.push(0u8);
    out.extend_from_slice(&digest);
    out
}

/// Returns the composite algorithm of `key` if it is a supported standard PQ hybrid key.
#[must_use]
pub fn composite_algorithm_of_private(key: &PrivateKey) -> Option<CompositeAlgorithm> {
    CompositeAlgorithm::from_algorithm(&key.algorithm())
}

/// Returns the composite algorithm of `key` if it is a supported standard PQ hybrid public key.
#[must_use]
pub fn composite_algorithm_of_public(key: &PublicKey) -> Option<CompositeAlgorithm> {
    CompositeAlgorithm::from_algorithm(&key.algorithm())
}

/// Generates a new standard composite post-quantum [`PrivateKey`] with `comment`.
///
/// # Errors
///
/// Returns [`CompositeKeyError`] if OS randomness or OpenSSH key encoding fails.
pub fn generate_composite(
    algorithm: CompositeAlgorithm,
    comment: &str,
) -> Result<PrivateKey, CompositeKeyError> {
    let mut rng = ssh_key::getrandom::SysRng;
    let keypair = match algorithm {
        CompositeAlgorithm::MlDsa44Ed25519 => generate_mldsa44_ed25519(&mut rng)?,
        CompositeAlgorithm::MlDsa87P384 => generate_mldsa87_p384(&mut rng)?,
    };
    PrivateKey::new(KeypairData::Other(keypair), comment.trim())
        .map_err(|error| CompositeKeyError::Encoding(error.to_string()))
}

fn fill_random_bytes(
    rng: &mut ssh_key::getrandom::SysRng,
    buf: &mut [u8],
) -> Result<(), CompositeKeyError> {
    use ssh_key::rand_core::TryRng as _;
    rng.try_fill_bytes(buf)
        .map_err(|error| CompositeKeyError::SigningFailed(format!("OS RNG failed: {error}")))
}

fn generate_mldsa44_ed25519(
    rng: &mut ssh_key::getrandom::SysRng,
) -> Result<OpaqueKeypair, CompositeKeyError> {
    let mut mldsa_seed = Zeroizing::new([0u8; MLDSA_SEED_LEN]);
    let mut ed_seed = Zeroizing::new([0u8; ED25519_SEED_LEN]);
    fill_random_bytes(rng, mldsa_seed.as_mut())?;
    fill_random_bytes(rng, ed_seed.as_mut())?;

    let mldsa_sk = MlDsaSigningKey::<MlDsa44>::from_seed(&Seed::from(*mldsa_seed));
    let mldsa_pk = mldsa_sk.verifying_key().encode();

    let ed_sk = Ed25519SigningKey::from_bytes(&ed_seed);
    let ed_pk = ed_sk.verifying_key().to_bytes();

    let mut pub_bytes = Vec::with_capacity(MLDSA44_ED25519_PUBLIC_LEN);
    pub_bytes.extend_from_slice(mldsa_pk.as_slice());
    pub_bytes.extend_from_slice(&ed_pk);

    let mut priv_bytes = Vec::with_capacity(MLDSA44_ED25519_PRIVATE_LEN);
    priv_bytes.extend_from_slice(mldsa_seed.as_slice());
    priv_bytes.extend_from_slice(ed_seed.as_slice());

    let public = OpaquePublicKey::new(
        pub_bytes,
        CompositeAlgorithm::MlDsa44Ed25519.to_algorithm()?,
    );
    Ok(OpaqueKeypair::new(priv_bytes, public))
}

fn generate_mldsa87_p384(
    rng: &mut ssh_key::getrandom::SysRng,
) -> Result<OpaqueKeypair, CompositeKeyError> {
    let mut mldsa_seed = Zeroizing::new([0u8; MLDSA_SEED_LEN]);
    fill_random_bytes(rng, mldsa_seed.as_mut())?;

    let mldsa_sk = MlDsaSigningKey::<MlDsa87>::from_seed(&Seed::from(*mldsa_seed));
    let mldsa_pk = mldsa_sk.verifying_key().encode();

    // Generate P-384 keypair using ssh-key's verified random generator.
    let mut unwrap_rng = ssh_key::rand_core::UnwrapErr(*rng);
    let ecdsa =
        ssh_key::private::EcdsaKeypair::random(&mut unwrap_rng, ssh_key::EcdsaCurve::NistP384)
            .map_err(|error| CompositeKeyError::SigningFailed(error.to_string()))?;
    let q_uncompressed = ecdsa.public_key_bytes();
    if q_uncompressed.len() != P384_UNCOMPRESSED_POINT_LEN || q_uncompressed[0] != 0x04 {
        return Err(CompositeKeyError::InvalidKey(
            "generated P-384 public key is not an uncompressed SEC1 point".to_owned(),
        ));
    }
    let scalar_bytes = Zeroizing::new(ecdsa.private_key_bytes().to_vec());

    // Public payload: mldsa87_pk[2592] || string(Q_uncompressed[97])
    let mut pub_bytes = Vec::with_capacity(MLDSA87_PUBLIC_KEY_LEN + 4 + q_uncompressed.len());
    pub_bytes.extend_from_slice(mldsa_pk.as_slice());
    encode_ssh_string(&mut pub_bytes, q_uncompressed)?;

    // Private payload: mldsa87_seed[32] || mpint(d)
    let mut priv_bytes = Vec::with_capacity(MLDSA_SEED_LEN + 4 + P384_SCALAR_LEN + 1);
    priv_bytes.extend_from_slice(mldsa_seed.as_slice());
    encode_ssh_mpint(&mut priv_bytes, &scalar_bytes)?;

    let public = OpaquePublicKey::new(pub_bytes, CompositeAlgorithm::MlDsa87P384.to_algorithm()?);
    Ok(OpaqueKeypair::new(priv_bytes, public))
}

/// Validates a composite public key's algorithm and structural/cryptographic encoding.
pub fn validate_composite_public_key(
    public: &PublicKey,
) -> Result<CompositeAlgorithm, CompositeKeyError> {
    let alg = CompositeAlgorithm::from_algorithm(&public.algorithm())
        .ok_or_else(|| CompositeKeyError::UnsupportedAlgorithm(public.algorithm().to_string()))?;
    let KeyData::Other(opaque) = public.key_data() else {
        return Err(CompositeKeyError::InvalidKey(
            "expected opaque key data for composite algorithm".to_owned(),
        ));
    };
    let bytes = opaque.as_ref();
    match alg {
        CompositeAlgorithm::MlDsa44Ed25519 => {
            let _ = decode_mldsa44_ed25519_public(bytes)?;
        }
        CompositeAlgorithm::MlDsa87P384 => {
            let _ = decode_mldsa87_p384_public(bytes)?;
        }
    }
    Ok(alg)
}

/// Validates a composite private key's algorithm, encoding, and derived public key consistency.
pub fn validate_composite_private_key(
    private: &PrivateKey,
) -> Result<CompositeAlgorithm, CompositeKeyError> {
    let alg = CompositeAlgorithm::from_algorithm(&private.algorithm())
        .ok_or_else(|| CompositeKeyError::UnsupportedAlgorithm(private.algorithm().to_string()))?;
    let KeypairData::Other(opaque) = private.key_data() else {
        return Err(CompositeKeyError::InvalidKey(
            "expected opaque keypair data for composite algorithm".to_owned(),
        ));
    };
    match alg {
        CompositeAlgorithm::MlDsa44Ed25519 => {
            let (mldsa_sk, ed_sk) = decode_mldsa44_ed25519_private(opaque.private.as_ref())?;
            let (mldsa_pk_bytes, ed_vk) = decode_mldsa44_ed25519_public(opaque.public.as_ref())?;
            if mldsa_sk.verifying_key().encode().as_slice() != mldsa_pk_bytes
                || ed_sk.verifying_key().as_bytes() != ed_vk.as_bytes()
            {
                return Err(CompositeKeyError::PublicKeyMismatch);
            }
        }
        CompositeAlgorithm::MlDsa87P384 => {
            let (mldsa_sk, p384_sk) = decode_mldsa87_p384_private(opaque.private.as_ref())?;
            let (mldsa_pk_bytes, p384_vk) = decode_mldsa87_p384_public(opaque.public.as_ref())?;
            let derived_vk = P384VerifyingKey::from(&p384_sk);
            if mldsa_sk.verifying_key().encode().as_slice() != mldsa_pk_bytes
                || derived_vk != p384_vk
            {
                return Err(CompositeKeyError::PublicKeyMismatch);
            }
        }
    }
    Ok(alg)
}

/// Produces the raw composite signature blob (without the outer SSH algorithm name framing)
/// for `message`.
pub fn sign_composite_raw(
    private: &PrivateKey,
    message: &[u8],
) -> Result<(CompositeAlgorithm, Vec<u8>), CompositeKeyError> {
    let alg = validate_composite_private_key(private)?;
    let KeypairData::Other(opaque) = private.key_data() else {
        return Err(CompositeKeyError::InvalidKey(
            "expected opaque keypair data".to_owned(),
        ));
    };
    let m_prime = build_prehash(alg, message);
    let context = alg.as_str().as_bytes();
    let mut rng = ssh_key::getrandom::SysRng;
    let mut rnd = Zeroizing::new([0u8; 32]);
    fill_random_bytes(&mut rng, rnd.as_mut())?;
    let mut unwrap_rng = ssh_key::rand_core::UnwrapErr(rng);

    match alg {
        CompositeAlgorithm::MlDsa44Ed25519 => {
            let (mldsa_sk, ed_sk) = decode_mldsa44_ed25519_private(opaque.private.as_ref())?;
            let mldsa_sig = mldsa_sk
                .expanded_key()
                .sign_randomized(&m_prime, context, &mut unwrap_rng)
                .map_err(|_| {
                    CompositeKeyError::SigningFailed("ML-DSA-44 signing failed".to_owned())
                })?;
            let ed_sig = ed_sk.sign(&m_prime);
            let mut sig = Vec::with_capacity(MLDSA44_ED25519_SIGNATURE_LEN);
            sig.extend_from_slice(mldsa_sig.encode().as_slice());
            sig.extend_from_slice(&ed_sig.to_bytes());
            Ok((alg, sig))
        }
        CompositeAlgorithm::MlDsa87P384 => {
            let (mldsa_sk, p384_sk) = decode_mldsa87_p384_private(opaque.private.as_ref())?;
            let mldsa_sig = mldsa_sk
                .expanded_key()
                .sign_randomized(&m_prime, context, &mut unwrap_rng)
                .map_err(|_| {
                    CompositeKeyError::SigningFailed("ML-DSA-87 signing failed".to_owned())
                })?;
            let ecdsa_sig: P384Signature = p384_sk.sign(&m_prime);
            let raw_rs = ecdsa_sig.to_bytes();
            let (r_bytes, s_bytes) = raw_rs.split_at(P384_SCALAR_LEN);
            let mut ecdsa_blob = Vec::with_capacity((4 + P384_SCALAR_LEN + 1) * 2);
            encode_ssh_mpint(&mut ecdsa_blob, r_bytes)?;
            encode_ssh_mpint(&mut ecdsa_blob, s_bytes)?;

            let mut sig = Vec::with_capacity(MLDSA87_SIGNATURE_LEN + 4 + ecdsa_blob.len());
            sig.extend_from_slice(mldsa_sig.encode().as_slice());
            encode_ssh_string(&mut sig, &ecdsa_blob)?;
            Ok((alg, sig))
        }
    }
}

/// Verifies a raw composite signature blob against `public` and `message`.
///
/// Both component signatures (post-quantum ML-DSA and classical Ed25519/P-384)
/// MUST verify for this function to return `Ok(())`.
pub fn verify_composite_raw(
    public: &PublicKey,
    message: &[u8],
    raw_signature: &[u8],
) -> Result<(), CompositeKeyError> {
    let alg = validate_composite_public_key(public)?;
    let KeyData::Other(opaque) = public.key_data() else {
        return Err(CompositeKeyError::InvalidKey(
            "expected opaque public key data".to_owned(),
        ));
    };
    let m_prime = build_prehash(alg, message);
    let context = alg.as_str().as_bytes();

    match alg {
        CompositeAlgorithm::MlDsa44Ed25519 => {
            if raw_signature.len() != MLDSA44_ED25519_SIGNATURE_LEN {
                return Err(CompositeKeyError::VerificationFailed(format!(
                    "expected {} signature bytes for {ALG_MLDSA44_ED25519}, got {}",
                    MLDSA44_ED25519_SIGNATURE_LEN,
                    raw_signature.len()
                )));
            }
            let (mldsa_pk_bytes, ed_vk) = decode_mldsa44_ed25519_public(opaque.as_ref())?;
            let (mldsa_sig_bytes, ed_sig_bytes) = raw_signature.split_at(MLDSA44_SIGNATURE_LEN);

            let mldsa_enc =
                EncodedVerifyingKey::<MlDsa44>::try_from(mldsa_pk_bytes).map_err(|_| {
                    CompositeKeyError::InvalidKey("invalid ML-DSA-44 public key".to_owned())
                })?;
            let mldsa_vk = MlDsaVerifyingKey::<MlDsa44>::decode(&mldsa_enc);
            let mldsa_sig_enc =
                EncodedSignature::<MlDsa44>::try_from(mldsa_sig_bytes).map_err(|_| {
                    CompositeKeyError::VerificationFailed(
                        "invalid ML-DSA-44 signature length".to_owned(),
                    )
                })?;
            let mldsa_sig = MlDsaSignature::<MlDsa44>::decode(&mldsa_sig_enc).ok_or_else(|| {
                CompositeKeyError::VerificationFailed("malformed ML-DSA-44 signature".to_owned())
            })?;

            let ed_sig = Ed25519Signature::from_slice(ed_sig_bytes).map_err(|_| {
                CompositeKeyError::VerificationFailed("malformed Ed25519 signature".to_owned())
            })?;

            let mldsa_ok = mldsa_vk.verify_with_context(&m_prime, context, &mldsa_sig);
            let ed_ok = ed_vk.verify_strict(&m_prime, &ed_sig).is_ok();
            if mldsa_ok && ed_ok {
                Ok(())
            } else {
                Err(CompositeKeyError::VerificationFailed(
                    "component signature check failed".to_owned(),
                ))
            }
        }
        CompositeAlgorithm::MlDsa87P384 => {
            if raw_signature.len() <= MLDSA87_SIGNATURE_LEN {
                return Err(CompositeKeyError::VerificationFailed(
                    "truncated ssh-mldsa87-p384 signature".to_owned(),
                ));
            }
            let (mldsa_pk_bytes, p384_vk) = decode_mldsa87_p384_public(opaque.as_ref())?;
            let (mldsa_sig_bytes, mut rest) = raw_signature.split_at(MLDSA87_SIGNATURE_LEN);

            let mldsa_enc =
                EncodedVerifyingKey::<MlDsa87>::try_from(mldsa_pk_bytes).map_err(|_| {
                    CompositeKeyError::InvalidKey("invalid ML-DSA-87 public key".to_owned())
                })?;
            let mldsa_vk = MlDsaVerifyingKey::<MlDsa87>::decode(&mldsa_enc);
            let mldsa_sig_enc =
                EncodedSignature::<MlDsa87>::try_from(mldsa_sig_bytes).map_err(|_| {
                    CompositeKeyError::VerificationFailed(
                        "invalid ML-DSA-87 signature length".to_owned(),
                    )
                })?;
            let mldsa_sig = MlDsaSignature::<MlDsa87>::decode(&mldsa_sig_enc).ok_or_else(|| {
                CompositeKeyError::VerificationFailed("malformed ML-DSA-87 signature".to_owned())
            })?;

            let ecdsa_blob = Vec::<u8>::decode(&mut rest).map_err(|error| {
                CompositeKeyError::VerificationFailed(format!(
                    "invalid ECDSA signature blob: {error}"
                ))
            })?;
            if !rest.is_empty() {
                return Err(CompositeKeyError::VerificationFailed(
                    "trailing bytes in ssh-mldsa87-p384 signature".to_owned(),
                ));
            }
            let ecdsa_sig = decode_ssh_p384_signature(&ecdsa_blob)?;

            let mldsa_ok = mldsa_vk.verify_with_context(&m_prime, context, &mldsa_sig);
            let ecdsa_ok = p384_vk.verify(&m_prime, &ecdsa_sig).is_ok();
            if mldsa_ok && ecdsa_ok {
                Ok(())
            } else {
                Err(CompositeKeyError::VerificationFailed(
                    "component signature check failed".to_owned(),
                ))
            }
        }
    }
}

/// Encodes an SSH wire signature (`string(alg_name) || string(raw_sig_blob)`).
pub fn sign_wire_signature(
    private: &PrivateKey,
    message: &[u8],
) -> Result<Vec<u8>, CompositeKeyError> {
    let (alg, raw) = sign_composite_raw(private, message)?;
    let alg_name = alg.as_str();
    let mut out = Vec::with_capacity(4 + alg_name.len() + 4 + raw.len());
    alg_name
        .encode(&mut out)
        .map_err(|error| CompositeKeyError::Encoding(error.to_string()))?;
    raw.encode(&mut out)
        .map_err(|error| CompositeKeyError::Encoding(error.to_string()))?;
    Ok(out)
}

/// Verifies an SSH wire signature (`string(alg_name) || string(raw_sig_blob)`).
pub fn verify_wire_signature(
    public: &PublicKey,
    message: &[u8],
    wire_signature: &[u8],
) -> Result<(), CompositeKeyError> {
    let expected_alg = validate_composite_public_key(public)?;
    let mut reader = wire_signature;
    let alg_name = String::decode(&mut reader).map_err(|error| {
        CompositeKeyError::VerificationFailed(format!(
            "invalid signature algorithm header: {error}"
        ))
    })?;
    if alg_name != expected_alg.as_str() {
        return Err(CompositeKeyError::VerificationFailed(format!(
            "signature algorithm mismatch: expected {expected_alg}, got {alg_name}"
        )));
    }
    let raw = Vec::<u8>::decode(&mut reader).map_err(|error| {
        CompositeKeyError::VerificationFailed(format!("invalid signature payload: {error}"))
    })?;
    if !reader.is_empty() {
        return Err(CompositeKeyError::VerificationFailed(
            "trailing bytes after SSH wire signature".to_owned(),
        ));
    }
    verify_composite_raw(public, message, &raw)
}

/// `russh::auth::Signer` implementation for in-memory composite post-quantum SSH keys.
///
/// Used with `russh::client::Handle::authenticate_publickey_with` to authenticate
/// `ssh-mldsa44-ed25519` and `ssh-mldsa87-p384` keys end-to-end without patching `russh`.
pub struct CompositeSigner {
    key: Arc<PrivateKey>,
    algorithm: CompositeAlgorithm,
}

impl CompositeSigner {
    /// Creates a new signer after validating that `key` is a well-formed standard
    /// composite post-quantum private key.
    ///
    /// # Errors
    ///
    /// Returns [`CompositeKeyError`] when `key` is not a valid composite PQ key.
    pub fn new(key: Arc<PrivateKey>) -> Result<Self, CompositeKeyError> {
        let algorithm = validate_composite_private_key(&key)?;
        Ok(Self { key, algorithm })
    }

    /// Which composite algorithm this signer signs with.
    #[must_use]
    pub const fn algorithm(&self) -> CompositeAlgorithm {
        self.algorithm
    }

    /// Cloned SSH public key offered to the server during `SSH_MSG_USERAUTH_REQUEST`.
    #[must_use]
    pub fn public_key(&self) -> PublicKey {
        self.key.public_key().clone()
    }
}

impl fmt::Debug for CompositeSigner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompositeSigner")
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

impl RusshSigner for CompositeSigner {
    type Error = CompositeKeyError;

    fn auth_sign(
        &mut self,
        _key: &AgentIdentity,
        _hash_alg: Option<HashAlg>,
        mut to_sign: Vec<u8>,
    ) -> impl Future<Output = Result<Vec<u8>, Self::Error>> + Send {
        let key = Arc::clone(&self.key);
        async move {
            let wire_sig = sign_wire_signature(&key, &to_sign)?;
            // `authenticate_publickey_with` expects the signer to append the SSH
            // `string(signature_packet)` directly to `to_sign`.
            wire_sig
                .encode(&mut to_sign)
                .map_err(|error| CompositeKeyError::Encoding(error.to_string()))?;
            Ok(to_sign)
        }
    }
}

fn decode_mldsa44_ed25519_public(
    bytes: &[u8],
) -> Result<(&[u8], Ed25519VerifyingKey), CompositeKeyError> {
    if bytes.len() != MLDSA44_ED25519_PUBLIC_LEN {
        return Err(CompositeKeyError::InvalidKey(format!(
            "expected {} public key bytes for {ALG_MLDSA44_ED25519}, got {}",
            MLDSA44_ED25519_PUBLIC_LEN,
            bytes.len()
        )));
    }
    let (mldsa_pk, ed_pk) = bytes.split_at(MLDSA44_PUBLIC_KEY_LEN);
    let ed_arr: [u8; ED25519_PUBLIC_KEY_LEN] = ed_pk.try_into().map_err(|_| {
        CompositeKeyError::InvalidKey("invalid Ed25519 public key length".to_owned())
    })?;
    let ed_vk = Ed25519VerifyingKey::from_bytes(&ed_arr).map_err(|_| {
        CompositeKeyError::InvalidKey("invalid Ed25519 public key point".to_owned())
    })?;
    Ok((mldsa_pk, ed_vk))
}

fn decode_mldsa44_ed25519_private(
    bytes: &[u8],
) -> Result<(MlDsaSigningKey<MlDsa44>, Ed25519SigningKey), CompositeKeyError> {
    if bytes.len() != MLDSA44_ED25519_PRIVATE_LEN {
        return Err(CompositeKeyError::InvalidKey(format!(
            "expected {} private key bytes for {ALG_MLDSA44_ED25519}, got {}",
            MLDSA44_ED25519_PRIVATE_LEN,
            bytes.len()
        )));
    }
    let (mldsa_slice, ed_slice) = bytes.split_at(MLDSA_SEED_LEN);
    let mut mldsa_seed = Zeroizing::new([0u8; MLDSA_SEED_LEN]);
    mldsa_seed.copy_from_slice(mldsa_slice);
    let mut ed_seed = Zeroizing::new([0u8; ED25519_SEED_LEN]);
    ed_seed.copy_from_slice(ed_slice);

    let mldsa_sk = MlDsaSigningKey::<MlDsa44>::from_seed(&Seed::from(*mldsa_seed));
    let ed_sk = Ed25519SigningKey::from_bytes(&ed_seed);
    Ok((mldsa_sk, ed_sk))
}

fn decode_mldsa87_p384_public(
    bytes: &[u8],
) -> Result<(&[u8], P384VerifyingKey), CompositeKeyError> {
    if bytes.len() <= MLDSA87_PUBLIC_KEY_LEN {
        return Err(CompositeKeyError::InvalidKey(format!(
            "truncated {ALG_MLDSA87_P384} public key"
        )));
    }
    let (mldsa_pk, mut rest) = bytes.split_at(MLDSA87_PUBLIC_KEY_LEN);
    let q_bytes = Vec::<u8>::decode(&mut rest).map_err(|error| {
        CompositeKeyError::InvalidKey(format!("invalid P-384 public key string: {error}"))
    })?;
    if !rest.is_empty() {
        return Err(CompositeKeyError::InvalidKey(
            "trailing bytes in ssh-mldsa87-p384 public key".to_owned(),
        ));
    }
    if q_bytes.len() != P384_UNCOMPRESSED_POINT_LEN || q_bytes[0] != 0x04 {
        return Err(CompositeKeyError::InvalidKey(
            "P-384 public key must be a 97-byte uncompressed SEC1 point".to_owned(),
        ));
    }
    let vk = P384VerifyingKey::from_sec1_bytes(&q_bytes)
        .map_err(|_| CompositeKeyError::InvalidKey("invalid P-384 public key point".to_owned()))?;
    Ok((mldsa_pk, vk))
}

fn decode_mldsa87_p384_private(
    bytes: &[u8],
) -> Result<(MlDsaSigningKey<MlDsa87>, P384SigningKey), CompositeKeyError> {
    if bytes.len() <= MLDSA_SEED_LEN {
        return Err(CompositeKeyError::InvalidKey(format!(
            "truncated {ALG_MLDSA87_P384} private key"
        )));
    }
    let (mldsa_slice, mut rest) = bytes.split_at(MLDSA_SEED_LEN);
    let mut mldsa_seed = Zeroizing::new([0u8; MLDSA_SEED_LEN]);
    mldsa_seed.copy_from_slice(mldsa_slice);
    let scalar = decode_ssh_mpint_fixed::<P384_SCALAR_LEN>(&mut rest)?;
    if !rest.is_empty() {
        return Err(CompositeKeyError::InvalidKey(
            "trailing bytes in ssh-mldsa87-p384 private key".to_owned(),
        ));
    }
    let p384_sk = P384SigningKey::from_slice(scalar.as_ref())
        .map_err(|_| CompositeKeyError::InvalidKey("invalid P-384 private scalar".to_owned()))?;
    let mldsa_sk = MlDsaSigningKey::<MlDsa87>::from_seed(&Seed::from(*mldsa_seed));
    Ok((mldsa_sk, p384_sk))
}

fn decode_ssh_p384_signature(blob: &[u8]) -> Result<P384Signature, CompositeKeyError> {
    let mut reader = blob;
    let r = decode_ssh_mpint_fixed::<P384_SCALAR_LEN>(&mut reader)
        .map_err(|e| CompositeKeyError::VerificationFailed(e.to_string()))?;
    let s = decode_ssh_mpint_fixed::<P384_SCALAR_LEN>(&mut reader)
        .map_err(|e| CompositeKeyError::VerificationFailed(e.to_string()))?;
    if !reader.is_empty() {
        return Err(CompositeKeyError::VerificationFailed(
            "trailing bytes in P-384 ECDSA signature".to_owned(),
        ));
    }
    let mut rs = [0u8; P384_SCALAR_LEN * 2];
    rs[..P384_SCALAR_LEN].copy_from_slice(r.as_ref());
    rs[P384_SCALAR_LEN..].copy_from_slice(s.as_ref());
    P384Signature::from_slice(&rs)
        .map_err(|_| CompositeKeyError::VerificationFailed("invalid P-384 ECDSA (r, s)".to_owned()))
}

fn encode_ssh_string(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), CompositeKeyError> {
    let len = u32::try_from(bytes.len())
        .map_err(|_| CompositeKeyError::Encoding("SSH string length overflow".to_owned()))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

/// Encodes an unsigned big-endian integer as an RFC 4251 §5 SSH `mpint`.
fn encode_ssh_mpint(out: &mut Vec<u8>, big_endian: &[u8]) -> Result<(), CompositeKeyError> {
    let first_nonzero = big_endian.iter().position(|&b| b != 0);
    let Some(start) = first_nonzero else {
        out.extend_from_slice(&0u32.to_be_bytes());
        return Ok(());
    };
    let trimmed = &big_endian[start..];
    let needs_zero = (trimmed[0] & 0x80) != 0;
    let total_len = trimmed.len() + usize::from(needs_zero);
    let len = u32::try_from(total_len)
        .map_err(|_| CompositeKeyError::Encoding("SSH mpint length overflow".to_owned()))?;
    out.extend_from_slice(&len.to_be_bytes());
    if needs_zero {
        out.push(0x00);
    }
    out.extend_from_slice(trimmed);
    Ok(())
}

/// Decodes a non-negative RFC 4251 §5 SSH `mpint` into a fixed-size big-endian array.
fn decode_ssh_mpint_fixed<const N: usize>(
    reader: &mut &[u8],
) -> Result<Zeroizing<[u8; N]>, CompositeKeyError> {
    let raw = reader
        .read_prefixed(|r| {
            let len = r.remaining_len();
            if len > N + 1 {
                return Err(ssh_encoding::Error::Length);
            }
            let mut buf = vec![0u8; len];
            r.read(&mut buf)?;
            Ok(buf)
        })
        .map_err(|error| CompositeKeyError::InvalidKey(format!("invalid SSH mpint: {error}")))?;
    let raw = Zeroizing::new(raw);
    if raw.is_empty() {
        return Ok(Zeroizing::new([0u8; N]));
    }
    if (raw[0] & 0x80) != 0 {
        return Err(CompositeKeyError::InvalidKey(
            "negative SSH mpint is not allowed".to_owned(),
        ));
    }
    let slice = if raw[0] == 0 {
        // RFC 4251: leading zero byte is only valid when the next byte has MSB set.
        if raw.len() < 2 || (raw[1] & 0x80) == 0 {
            return Err(CompositeKeyError::InvalidKey(
                "non-minimal SSH mpint leading zero".to_owned(),
            ));
        }
        &raw[1..]
    } else {
        raw.as_slice()
    };
    if slice.len() > N {
        return Err(CompositeKeyError::InvalidKey(
            "SSH mpint exceeds fixed field width".to_owned(),
        ));
    }
    let mut out = Zeroizing::new([0u8; N]);
    out[N - slice.len()..].copy_from_slice(slice);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::ssh_key::LineEnding;

    #[test]
    fn standard_composite_algorithms_exclude_experimental_and_slh_dsa() {
        assert_eq!(
            CompositeAlgorithm::parse("ssh-mldsa44-ed25519"),
            Some(CompositeAlgorithm::MlDsa44Ed25519)
        );
        assert_eq!(
            CompositeAlgorithm::parse("ssh-mldsa87-p384"),
            Some(CompositeAlgorithm::MlDsa87P384)
        );
        // R13: reject SLH-DSA, legacy @openssh.com experimental suffixes, and unknown names.
        for rejected in [
            "ssh-mldsa44-ed25519@openssh.com",
            "ssh-mldsa87-p384@openssh.com",
            "ssh-slh-dsa-sha2-128s",
            "ssh-slh-dsa-shake-256f",
            "ssh-future9",
            "ssh-ed25519",
        ] {
            assert_eq!(CompositeAlgorithm::parse(rejected), None, "{rejected}");
        }
        // vendor/ssh-key still rejects unknown unnamespaced algorithms like ssh-future9.
        assert!(Algorithm::new("ssh-future9").is_err());
        assert!(Algorithm::new("ssh-slh-dsa-sha2-128s").is_err());
        assert!(Algorithm::new(ALG_MLDSA44_ED25519).is_ok());
        assert!(Algorithm::new(ALG_MLDSA87_P384).is_ok());
    }

    #[test]
    fn mldsa44_ed25519_generate_encode_sign_and_verify() {
        let key = generate_composite(CompositeAlgorithm::MlDsa44Ed25519, "ops@prod")
            .expect("generate ssh-mldsa44-ed25519");
        assert_eq!(key.algorithm().as_str(), ALG_MLDSA44_ED25519);
        assert_eq!(key.comment().as_str(), Ok("ops@prod"));

        // Verify exact public & private payload lengths per draft-ietf-sshm-composite-sigs.
        let KeypairData::Other(opaque) = key.key_data() else {
            panic!("expected opaque keypair");
        };
        assert_eq!(opaque.public.as_ref().len(), MLDSA44_ED25519_PUBLIC_LEN);
        assert_eq!(opaque.private.as_ref().len(), MLDSA44_ED25519_PRIVATE_LEN);

        // OpenSSH PEM + authorized_keys round-trip.
        let pem = key.to_openssh(LineEnding::LF).expect("encode PEM");
        let parsed = PrivateKey::from_openssh(pem.as_str()).expect("decode PEM");
        assert_eq!(parsed.comment().as_str(), Ok("ops@prod"));
        validate_composite_private_key(&parsed).expect("validated after round-trip");

        let pub_line = parsed.public_key().to_openssh().expect("authorized_keys");
        assert!(pub_line.starts_with("ssh-mldsa44-ed25519 "));
        assert!(pub_line.ends_with(" ops@prod"));
        let parsed_pub = PublicKey::from_openssh(&pub_line).expect("parse public key");

        let message = b"session-id-and-userauth-request-payload";
        let (alg, raw_sig) = sign_composite_raw(&parsed, message).expect("sign raw");
        assert_eq!(alg, CompositeAlgorithm::MlDsa44Ed25519);
        assert_eq!(raw_sig.len(), MLDSA44_ED25519_SIGNATURE_LEN);
        verify_composite_raw(&parsed_pub, message, &raw_sig).expect("verify raw");

        // Tampering either ML-DSA or Ed25519 component must fail verification.
        let mut tampered_mldsa = raw_sig.clone();
        tampered_mldsa[10] ^= 0x01;
        assert!(verify_composite_raw(&parsed_pub, message, &tampered_mldsa).is_err());

        let mut tampered_ed = raw_sig.clone();
        let last = tampered_ed.len() - 1;
        tampered_ed[last] ^= 0x01;
        assert!(verify_composite_raw(&parsed_pub, message, &tampered_ed).is_err());

        assert!(verify_composite_raw(&parsed_pub, b"wrong-message", &raw_sig).is_err());

        // Wire-format signature round-trip.
        let wire_sig = sign_wire_signature(&parsed, message).expect("wire sign");
        verify_wire_signature(&parsed_pub, message, &wire_sig).expect("wire verify");
    }

    #[test]
    fn mldsa87_p384_generate_encode_sign_and_verify() {
        let key = generate_composite(CompositeAlgorithm::MlDsa87P384, "sec@vault")
            .expect("generate ssh-mldsa87-p384");
        assert_eq!(key.algorithm().as_str(), ALG_MLDSA87_P384);
        assert_eq!(key.comment().as_str(), Ok("sec@vault"));

        let KeypairData::Other(opaque) = key.key_data() else {
            panic!("expected opaque keypair");
        };
        // mldsa87_pk[2592] || string(Q_uncompressed[97]) = 2693 bytes.
        assert_eq!(
            opaque.public.as_ref().len(),
            MLDSA87_PUBLIC_KEY_LEN + 4 + P384_UNCOMPRESSED_POINT_LEN
        );

        let pem = key.to_openssh(LineEnding::LF).expect("encode PEM");
        let parsed = PrivateKey::from_openssh(pem.as_str()).expect("decode PEM");
        validate_composite_private_key(&parsed).expect("validated after round-trip");

        let pub_line = parsed.public_key().to_openssh().expect("authorized_keys");
        assert!(pub_line.starts_with("ssh-mldsa87-p384 "));
        assert!(pub_line.ends_with(" sec@vault"));
        let parsed_pub = PublicKey::from_openssh(&pub_line).expect("parse public key");

        let message = b"high-security-ssh-userauth-message";
        let (alg, raw_sig) = sign_composite_raw(&parsed, message).expect("sign raw");
        assert_eq!(alg, CompositeAlgorithm::MlDsa87P384);
        verify_composite_raw(&parsed_pub, message, &raw_sig).expect("verify raw");

        // Tampering either ML-DSA-87 or ECDSA P-384 component must fail verification.
        let mut tampered_mldsa = raw_sig.clone();
        tampered_mldsa[42] ^= 0x80;
        assert!(verify_composite_raw(&parsed_pub, message, &tampered_mldsa).is_err());

        let mut tampered_ecdsa = raw_sig.clone();
        let last = tampered_ecdsa.len() - 1;
        tampered_ecdsa[last] ^= 0x01;
        assert!(verify_composite_raw(&parsed_pub, message, &tampered_ecdsa).is_err());

        // Wire-format signature round-trip.
        let wire_sig = sign_wire_signature(&parsed, message).expect("wire sign");
        verify_wire_signature(&parsed_pub, message, &wire_sig).expect("wire verify");
    }

    #[tokio::test]
    async fn composite_signer_appends_valid_ssh_userauth_signature() {
        let key = Arc::new(
            generate_composite(CompositeAlgorithm::MlDsa44Ed25519, "signer-test")
                .expect("generate"),
        );
        let public = key.public_key().clone();
        let mut signer = CompositeSigner::new(key).expect("composite signer");
        let payload = b"synthetic-session-id-and-userauth-buffer".to_vec();
        let prefix_len = payload.len();
        let identity = AgentIdentity::PublicKey {
            key: public.clone(),
            comment: String::new(),
        };
        let signed = signer
            .auth_sign(&identity, None, payload.clone())
            .await
            .expect("auth_sign succeeds");
        assert_eq!(&signed[..prefix_len], payload.as_slice());

        let mut suffix = &signed[prefix_len..];
        let wire_sig = Vec::<u8>::decode(&mut suffix).expect("outer SSH string");
        assert!(suffix.is_empty());
        verify_wire_signature(&public, &payload, &wire_sig).expect("wire signature verifies");
    }

    #[test]
    fn mismatched_composite_public_and_private_keys_are_rejected() {
        let first = generate_composite(CompositeAlgorithm::MlDsa44Ed25519, "").expect("first");
        let second = generate_composite(CompositeAlgorithm::MlDsa44Ed25519, "").expect("second");
        let (KeypairData::Other(first_kp), KeypairData::Other(second_kp)) =
            (first.key_data(), second.key_data())
        else {
            panic!("expected opaque keypairs");
        };
        let mismatched = PrivateKey::new(
            KeypairData::Other(OpaqueKeypair::new(
                first_kp.private.as_ref().to_vec(),
                second_kp.public.clone(),
            )),
            "",
        )
        .expect("construct mismatched");
        assert_eq!(
            validate_composite_private_key(&mismatched),
            Err(CompositeKeyError::PublicKeyMismatch)
        );
    }
}
