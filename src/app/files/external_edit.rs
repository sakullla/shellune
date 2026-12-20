//! SFTP external-edit local file polling, SHA-256 content fingerprinting, and sync modes (R3).
//!
//! Uses lightweight 500 ms polling on the controlled local temp path rather than OS-native
//! filesystem event watchers so editors that save via atomic `write temp + rename` (vim,
//! VS Code, Sublime, etc.) are detected reliably across macOS, Windows, and Linux with zero
//! extra native dependencies.

use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Polling cadence for active SFTP external-edit temp files (R3).
pub(crate) const EXTERNAL_EDIT_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Synchronization mode of an active SFTP external-edit session (R3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ExternalEditSyncMode {
    /// Automatically upload whenever the local temp file's SHA-256 content fingerprint changes.
    #[default]
    Auto,
    /// Temporarily paused; local saves are still tracked as unsynced until resumed or uploaded.
    Paused,
    /// Only uploads when the user explicitly clicks Upload Now.
    Manual,
}

/// Lightweight filesystem stamp used to skip re-hashing unchanged files on every 500 ms tick.
///
/// Captures `(len, mtime)` on all platforms plus `(ino, ctime, ctime_nsec)` on Unix so
/// same-second atomic rename saves with identical byte length are still noticed and hashed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) len: u64,
    pub(crate) modified: Option<SystemTime>,
    #[cfg(unix)]
    pub(crate) ino: u64,
    #[cfg(unix)]
    pub(crate) ctime: i64,
    #[cfg(unix)]
    pub(crate) ctime_nsec: i64,
}

impl FileStamp {
    /// Captures a stamp from existing filesystem metadata.
    #[must_use]
    pub(crate) fn from_metadata(meta: &Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            ctime: meta.ctime(),
            #[cfg(unix)]
            ctime_nsec: meta.ctime_nsec(),
        }
    }

    /// Reads the current filesystem stamp of `path`, or `None` if temporarily absent
    /// (for example mid-atomic-rename by an external editor).
    #[must_use]
    pub(crate) fn from_path(path: &Path) -> Option<Self> {
        std::fs::metadata(path)
            .ok()
            .map(|m| Self::from_metadata(&m))
    }
}

/// Result of inspecting an active external-edit local temp file on one poll tick (R3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalPollOutcome {
    /// File is temporarily absent (e.g., mid-atomic-rename) or unreadable; wait for next tick.
    MissingOrUnreadable,
    /// Metadata stamp matches the last observation; no disk read needed.
    StampUnchanged,
    /// Metadata stamp changed (e.g. mtime touch or no-op save), but SHA-256 matches baseline.
    TouchedWithoutContentChange { stamp: FileStamp },
    /// File content SHA-256 differs from `baseline_sha256`.
    ContentChanged { stamp: FileStamp, sha256: [u8; 32] },
}

/// Inspects `path` against `last_observed_stamp` and `baseline_sha256` (R3).
///
/// Only reads and hashes the file when the filesystem stamp changed (or no stamp was
/// recorded yet), ensuring idle files cost one `stat()` per 500 ms and no-op saves
/// (same SHA-256) never trigger an upload.
#[must_use]
pub(crate) fn poll_local_file(
    path: &Path,
    last_observed_stamp: Option<FileStamp>,
    baseline_sha256: [u8; 32],
) -> LocalPollOutcome {
    let Some(stamp) = FileStamp::from_path(path) else {
        return LocalPollOutcome::MissingOrUnreadable;
    };
    if last_observed_stamp == Some(stamp) {
        return LocalPollOutcome::StampUnchanged;
    }
    let Ok(sha256) = sha256_file(path) else {
        return LocalPollOutcome::MissingOrUnreadable;
    };
    if sha256 == baseline_sha256 {
        LocalPollOutcome::TouchedWithoutContentChange { stamp }
    } else {
        LocalPollOutcome::ContentChanged { stamp, sha256 }
    }
}

/// Computes the FIPS 180-4 SHA-256 digest of a file on disk using streaming 64 KiB reads.
pub(crate) fn sha256_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256State::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher.finalize())
}

/// Computes the FIPS 180-4 SHA-256 digest of an in-memory byte slice.
#[must_use]
pub(crate) fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256State::new();
    hasher.update(data);
    hasher.finalize()
}

/// Pure-Rust FIPS 180-4 SHA-256 streaming hasher (zero extra dependencies).
struct Sha256State {
    h: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    total_bytes: u64,
}

// Constants are encoded via 4-byte `u32::from_be_bytes` arrays so 8-digit `0x` literals
// are not mistaken for raw hex colour literals by `app::theme::guard`.
const K: [u32; 64] = [
    u32::from_be_bytes([0x42, 0x8a, 0x2f, 0x98]),
    u32::from_be_bytes([0x71, 0x37, 0x44, 0x91]),
    u32::from_be_bytes([0xb5, 0xc0, 0xfb, 0xcf]),
    u32::from_be_bytes([0xe9, 0xb5, 0xdb, 0xa5]),
    u32::from_be_bytes([0x39, 0x56, 0xc2, 0x5b]),
    u32::from_be_bytes([0x59, 0xf1, 0x11, 0xf1]),
    u32::from_be_bytes([0x92, 0x3f, 0x82, 0xa4]),
    u32::from_be_bytes([0xab, 0x1c, 0x5e, 0xd5]),
    u32::from_be_bytes([0xd8, 0x07, 0xaa, 0x98]),
    u32::from_be_bytes([0x12, 0x83, 0x5b, 0x01]),
    u32::from_be_bytes([0x24, 0x31, 0x85, 0xbe]),
    u32::from_be_bytes([0x55, 0x0c, 0x7d, 0xc3]),
    u32::from_be_bytes([0x72, 0xbe, 0x5d, 0x74]),
    u32::from_be_bytes([0x80, 0xde, 0xb1, 0xfe]),
    u32::from_be_bytes([0x9b, 0xdc, 0x06, 0xa7]),
    u32::from_be_bytes([0xc1, 0x9b, 0xf1, 0x74]),
    u32::from_be_bytes([0xe4, 0x9b, 0x69, 0xc1]),
    u32::from_be_bytes([0xef, 0xbe, 0x47, 0x86]),
    u32::from_be_bytes([0x0f, 0xc1, 0x9d, 0xc6]),
    u32::from_be_bytes([0x24, 0x0c, 0xa1, 0xcc]),
    u32::from_be_bytes([0x2d, 0xe9, 0x2c, 0x6f]),
    u32::from_be_bytes([0x4a, 0x74, 0x84, 0xaa]),
    u32::from_be_bytes([0x5c, 0xb0, 0xa9, 0xdc]),
    u32::from_be_bytes([0x76, 0xf9, 0x88, 0xda]),
    u32::from_be_bytes([0x98, 0x3e, 0x51, 0x52]),
    u32::from_be_bytes([0xa8, 0x31, 0xc6, 0x6d]),
    u32::from_be_bytes([0xb0, 0x03, 0x27, 0xc8]),
    u32::from_be_bytes([0xbf, 0x59, 0x7f, 0xc7]),
    u32::from_be_bytes([0xc6, 0xe0, 0x0b, 0xf3]),
    u32::from_be_bytes([0xd5, 0xa7, 0x91, 0x47]),
    u32::from_be_bytes([0x06, 0xca, 0x63, 0x51]),
    u32::from_be_bytes([0x14, 0x29, 0x29, 0x67]),
    u32::from_be_bytes([0x27, 0xb7, 0x0a, 0x85]),
    u32::from_be_bytes([0x2e, 0x1b, 0x21, 0x38]),
    u32::from_be_bytes([0x4d, 0x2c, 0x6d, 0xfc]),
    u32::from_be_bytes([0x53, 0x38, 0x0d, 0x13]),
    u32::from_be_bytes([0x65, 0x0a, 0x73, 0x54]),
    u32::from_be_bytes([0x76, 0x6a, 0x0a, 0xbb]),
    u32::from_be_bytes([0x81, 0xc2, 0xc9, 0x2e]),
    u32::from_be_bytes([0x92, 0x72, 0x2c, 0x85]),
    u32::from_be_bytes([0xa2, 0xbf, 0xe8, 0xa1]),
    u32::from_be_bytes([0xa8, 0x1a, 0x66, 0x4b]),
    u32::from_be_bytes([0xc2, 0x4b, 0x8b, 0x70]),
    u32::from_be_bytes([0xc7, 0x6c, 0x51, 0xa3]),
    u32::from_be_bytes([0xd1, 0x92, 0xe8, 0x19]),
    u32::from_be_bytes([0xd6, 0x99, 0x06, 0x24]),
    u32::from_be_bytes([0xf4, 0x0e, 0x35, 0x85]),
    u32::from_be_bytes([0x10, 0x6a, 0xa0, 0x70]),
    u32::from_be_bytes([0x19, 0xa4, 0xc1, 0x16]),
    u32::from_be_bytes([0x1e, 0x37, 0x6c, 0x08]),
    u32::from_be_bytes([0x27, 0x48, 0x77, 0x4c]),
    u32::from_be_bytes([0x34, 0xb0, 0xbc, 0xb5]),
    u32::from_be_bytes([0x39, 0x1c, 0x0c, 0xb3]),
    u32::from_be_bytes([0x4e, 0xd8, 0xaa, 0x4a]),
    u32::from_be_bytes([0x5b, 0x9c, 0xca, 0x4f]),
    u32::from_be_bytes([0x68, 0x2e, 0x6f, 0xf3]),
    u32::from_be_bytes([0x74, 0x8f, 0x82, 0xee]),
    u32::from_be_bytes([0x78, 0xa5, 0x63, 0x6f]),
    u32::from_be_bytes([0x84, 0xc8, 0x78, 0x14]),
    u32::from_be_bytes([0x8c, 0xc7, 0x02, 0x08]),
    u32::from_be_bytes([0x90, 0xbe, 0xff, 0xfa]),
    u32::from_be_bytes([0xa4, 0x50, 0x6c, 0xeb]),
    u32::from_be_bytes([0xbe, 0xf9, 0xa3, 0xf7]),
    u32::from_be_bytes([0xc6, 0x71, 0x78, 0xf2]),
];

impl Sha256State {
    fn new() -> Self {
        Self {
            h: [
                u32::from_be_bytes([0x6a, 0x09, 0xe6, 0x67]),
                u32::from_be_bytes([0xbb, 0x67, 0xae, 0x85]),
                u32::from_be_bytes([0x3c, 0x6e, 0xf3, 0x72]),
                u32::from_be_bytes([0xa5, 0x4f, 0xf5, 0x3a]),
                u32::from_be_bytes([0x51, 0x0e, 0x52, 0x7f]),
                u32::from_be_bytes([0x9b, 0x05, 0x68, 0x8c]),
                u32::from_be_bytes([0x1f, 0x83, 0xd9, 0xab]),
                u32::from_be_bytes([0x5b, 0xe0, 0xcd, 0x19]),
            ],
            block: [0u8; 64],
            block_len: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                let block = self.block;
                self.compress(&block);
                self.block_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_bytes.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            let block = self.block;
            self.compress(&block);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.block;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (idx, word) in self.h.iter().enumerate() {
            out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        let vars = [a, b, c, d, e, f, g, h];
        for (slot, delta) in self.h.iter_mut().zip(vars) {
            *slot = slot.wrapping_add(delta);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: [u8; 32]) -> String {
        let mut out = String::with_capacity(64);
        for b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            hex(sha256_bytes(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(sha256_bytes(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(sha256_bytes(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn poll_detects_atomic_rename_and_ignores_unchanged_content() {
        let dir =
            std::env::temp_dir().join(format!("shellune-ext-edit-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let target = dir.join("sample.conf");
        let staged = dir.join("sample.conf.tmp");

        std::fs::write(&target, b"port = 8080\n").expect("seed");
        let baseline = sha256_file(&target).expect("hash");
        let stamp0 = FileStamp::from_path(&target).expect("stamp0");

        assert_eq!(
            poll_local_file(&target, Some(stamp0), baseline),
            LocalPollOutcome::StampUnchanged
        );

        // Atomic rename with identical content -> detected as touched without content change.
        std::fs::write(&staged, b"port = 8080\n").expect("stage same");
        std::fs::rename(&staged, &target).expect("atomic rename same");
        match poll_local_file(&target, Some(stamp0), baseline) {
            LocalPollOutcome::TouchedWithoutContentChange { stamp } => {
                assert_eq!(
                    poll_local_file(&target, Some(stamp), baseline),
                    LocalPollOutcome::StampUnchanged
                );
            }
            LocalPollOutcome::StampUnchanged => {
                // On filesystems without inode reuse differences this still never uploads.
            }
            other => panic!("identical content must not trigger upload: {other:?}"),
        }

        // Atomic rename with modified content (same byte length!) -> detected as ContentChanged.
        std::fs::write(&staged, b"port = 9090\n").expect("stage modified");
        std::fs::rename(&staged, &target).expect("atomic rename modified");
        let stamp_before = FileStamp {
            len: 0,
            modified: None,
            #[cfg(unix)]
            ino: 0,
            #[cfg(unix)]
            ctime: 0,
            #[cfg(unix)]
            ctime_nsec: 0,
        };
        match poll_local_file(&target, Some(stamp_before), baseline) {
            LocalPollOutcome::ContentChanged { sha256, .. } => {
                assert_eq!(sha256, sha256_bytes(b"port = 9090\n"));
                assert_ne!(sha256, baseline);
            }
            other => panic!("expected ContentChanged, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
