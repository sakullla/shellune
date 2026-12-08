//! The Kitty graphics protocol (R10).
//!
//! A program shows an image by sending `ESC _ G <control> ; <payload> ESC \`. The
//! control part is a list of `key=value` pairs; the payload is base64. This module
//! reads a command, collects a transfer sent in several chunks (`m=1`), turns the
//! data into RGBA pixels, keeps the images a program transmitted, and writes the
//! answers the protocol asks for. Where an image is drawn on the grid is decided by
//! [`crate::core::TerminalCore`], which shares its image limits with Sixel.
//!
//! What is supported:
//!
//! * actions `t` (transmit), `T` (transmit and display), `p` (display), `d` (delete)
//!   and `q` (query); the animation actions `f`, `a` and `c` answer `ENOTSUPPORTED`;
//! * formats 24 (RGB), 32 (RGBA) and 100 (PNG), optionally zlib-compressed (`o=z`);
//! * transmission `t=d` (in the command) from any session, and `t=f` (file), `t=t`
//!   (temporary file) and `t=s` (shared memory) only where the terminal was told the
//!   session runs on this machine. A remote program naming a local file gets `EBADF`
//!   and nothing is read: the path is the remote machine's, and reading a local file
//!   because a server asked would hand it the user's files.
//!
//! Unicode placeholders (`U=1`) and relative placements are not supported (R11).
//!
//! Everything is bounded: a single command or a chunked transfer holds at most
//! [`MAX_KITTY_TRANSFER_BYTES`], an image is at most [`MAX_KITTY_SIDE`] pixels on a
//! side and [`crate::core::MAX_IMAGE_BYTES`] decoded.

use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;

use base64::Engine;

use crate::sixel::SixelImage;

/// Largest width or height, in pixels, of a Kitty image that is kept.
pub const MAX_KITTY_SIDE: usize = 10_000;

/// Most bytes one transfer may carry, across all of its chunks.
pub const MAX_KITTY_TRANSFER_BYTES: usize = crate::blocks::MAX_KITTY_COMMAND_BYTES;

/// Why a command was refused, in the protocol's own terms: an `errno`-style code and
/// a short reason (`ENOENT:no image with id 3`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KittyError {
    code: &'static str,
    message: String,
}

impl KittyError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new("EINVAL", message)
    }

    /// The code, such as `ENOENT`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The reason.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for KittyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}", self.code, self.message)
    }
}

impl std::error::Error for KittyError {}

/// One graphics command, its keys read with the protocol's defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    /// `a`: what to do (`t`, `T`, `p`, `d`, `q`, ...). Default `t`.
    pub action: u8,
    /// `q`: 1 suppresses `OK` answers, 2 suppresses every answer.
    pub quiet: u8,
    /// `f`: 24, 32 or 100. Default 32.
    pub format: u32,
    /// `t`: `d`, `f`, `t` or `s`. Default `d`.
    pub medium: u8,
    /// `o=z`: the data is zlib-compressed.
    pub compressed: bool,
    /// `i`: the image id the program chose; 0 when it chose none.
    pub id: u32,
    /// `I`: an image number, for which the terminal chooses the id.
    pub number: u32,
    /// `p`: the placement id.
    pub placement: u32,
    /// `m=1`: more chunks of this transfer follow.
    pub more: bool,
    /// `s`: width of raw pixel data.
    pub source_width: u32,
    /// `v`: height of raw pixel data.
    pub source_height: u32,
    /// `S`: how many bytes to read from a file or shared memory; 0 reads it all.
    pub data_size: usize,
    /// `O`: where to start reading in a file or shared memory.
    pub data_offset: usize,
    /// `x`, `y`, `w`, `h`: the part of the image to show, in pixels.
    pub crop: [u32; 4],
    /// `c`: columns to scale the image to; 0 keeps its size.
    pub cols: u32,
    /// `r`: rows to scale the image to; 0 keeps its size.
    pub rows: u32,
    /// `X`, `Y`: the offset inside the first cell, in pixels.
    pub cell_offset: [u32; 2],
    /// `C=1`: the cursor does not move after the image is placed.
    pub keep_cursor: bool,
    /// `d`: what to delete. Default `a`.
    pub delete: u8,
    /// `z`: drawn under the text when negative, over it otherwise.
    pub z: i32,
    /// `U=1`: a virtual placement for Unicode placeholders (not supported).
    pub virtual_placement: bool,
    /// The base64 payload, as sent.
    pub payload: Vec<u8>,
    /// Which keys were given, so a chunk that only carries `m` is recognisable.
    keys: Vec<u8>,
}

impl Default for Command {
    fn default() -> Self {
        Self {
            action: b't',
            quiet: 0,
            format: 32,
            medium: b'd',
            compressed: false,
            id: 0,
            number: 0,
            placement: 0,
            more: false,
            source_width: 0,
            source_height: 0,
            data_size: 0,
            data_offset: 0,
            crop: [0; 4],
            cols: 0,
            rows: 0,
            cell_offset: [0; 2],
            keep_cursor: false,
            delete: b'a',
            z: 0,
            virtual_placement: false,
            payload: Vec::new(),
            keys: Vec::new(),
        }
    }
}

impl Command {
    /// Whether the command gave `key`.
    #[must_use]
    pub fn has(&self, key: u8) -> bool {
        self.keys.contains(&key)
    }

    /// Whether this is a later chunk of a transfer: it carries only `m` and `q`.
    pub(crate) fn continues(&self) -> bool {
        self.keys.iter().all(|key| matches!(key, b'm' | b'q'))
    }

    /// Whether this looks like an answer a terminal sends, not a command a program
    /// sends: it names only an image (`i`, `I`, `p`) and its payload is `OK` or an
    /// error code such as `ENOENT:no image with id 3`.
    ///
    /// A remote end that echoes what it is sent (a Telnet device at its login
    /// prompt) hands the terminal its own answers back. Read as commands they would
    /// be transmits that fail and are answered again, forever, so they are dropped.
    /// No real command has this shape: a transmit without `f`, `s` and `v` cannot
    /// succeed, and every other action needs `a`.
    pub(crate) fn is_answer(&self) -> bool {
        let ids_only = self
            .keys
            .iter()
            .all(|key| matches!(key, b'i' | b'I' | b'p'));
        ids_only && self.has(b'i') && is_answer_payload(&self.payload)
    }

    /// The ids an answer names.
    pub(crate) fn answer_ids(&self) -> AnswerIds {
        AnswerIds {
            id: self.id,
            number: self.number,
            placement: self.placement,
        }
    }
}

/// Whether a payload is what an answer carries: `OK`, or an upper-case code that
/// starts with `E`, alone or followed by `:` and a reason.
fn is_answer_payload(payload: &[u8]) -> bool {
    if payload == b"OK" {
        return true;
    }
    let Some(rest) = payload.strip_prefix(b"E") else {
        return false;
    };
    let code_len = rest
        .iter()
        .take_while(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        .count();
    code_len > 0 && matches!(rest.get(code_len), None | Some(&b':'))
}

/// Reads one command: the bytes between `ESC _ G` and the string terminator.
///
/// # Errors
///
/// Returns `EINVAL` for a key that is not one byte or a value that is not what the
/// key takes.
pub fn parse(command: &[u8]) -> Result<Command, KittyError> {
    let (control, payload) = match command.iter().position(|byte| *byte == b';') {
        Some(at) => (&command[..at], &command[at + 1..]),
        None => (command, &[][..]),
    };
    let mut parsed = Command {
        payload: payload.to_vec(),
        ..Command::default()
    };
    for pair in control.split(|byte| *byte == b',') {
        if pair.is_empty() {
            continue;
        }
        let Some(equals) = pair.iter().position(|byte| *byte == b'=') else {
            return Err(KittyError::invalid("a key without a value"));
        };
        let (key, value) = (&pair[..equals], &pair[equals + 1..]);
        let [key] = key else {
            return Err(KittyError::invalid("a key longer than one character"));
        };
        let key = *key;
        let letter = || -> Result<u8, KittyError> {
            match value {
                [one] => Ok(*one),
                _ => Err(KittyError::invalid(format!(
                    "the value of {} is not one character",
                    key as char
                ))),
            }
        };
        let number = || -> Result<u32, KittyError> {
            std::str::from_utf8(value)
                .ok()
                .and_then(|text| text.parse::<u32>().ok())
                .ok_or_else(|| {
                    KittyError::invalid(format!("the value of {} is not a number", key as char))
                })
        };
        match key {
            b'a' => parsed.action = letter()?,
            b'q' => parsed.quiet = u8::try_from(number()?.min(2)).unwrap_or(2),
            b'f' => parsed.format = number()?,
            b't' => parsed.medium = letter()?,
            b'o' => parsed.compressed = letter()? == b'z',
            b'i' => parsed.id = number()?,
            b'I' => parsed.number = number()?,
            b'p' => parsed.placement = number()?,
            b'm' => parsed.more = number()? == 1,
            b's' => parsed.source_width = number()?,
            b'v' => parsed.source_height = number()?,
            b'S' => parsed.data_size = number()? as usize,
            b'O' => parsed.data_offset = number()? as usize,
            b'x' => parsed.crop[0] = number()?,
            b'y' => parsed.crop[1] = number()?,
            b'w' => parsed.crop[2] = number()?,
            b'h' => parsed.crop[3] = number()?,
            b'c' => parsed.cols = number()?,
            b'r' => parsed.rows = number()?,
            b'X' => parsed.cell_offset[0] = number()?,
            b'Y' => parsed.cell_offset[1] = number()?,
            b'C' => parsed.keep_cursor = number()? == 1,
            b'd' => parsed.delete = letter()?,
            b'z' => {
                parsed.z = std::str::from_utf8(value)
                    .ok()
                    .and_then(|text| text.parse::<i32>().ok())
                    .ok_or_else(|| KittyError::invalid("the value of z is not a number"))?;
            }
            b'U' => parsed.virtual_placement = number()? == 1,
            // Keys of features this terminal does not have (animation, relative
            // placements) are read past, as other terminals do.
            _ => {}
        }
        if !parsed.keys.contains(&key) {
            parsed.keys.push(key);
        }
    }
    Ok(parsed)
}

/// The ids an answer is addressed with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AnswerIds {
    pub(crate) id: u32,
    pub(crate) number: u32,
    pub(crate) placement: u32,
}

/// The answer to a command, or `None` when the protocol says to stay silent.
///
/// A command without an image id or number is never answered, `q=1` suppresses
/// `OK` and `q=2` suppresses errors too.
pub(crate) fn answer(
    ids: AnswerIds,
    quiet: u8,
    result: &Result<(), KittyError>,
) -> Option<Vec<u8>> {
    if ids.id == 0 && ids.number == 0 {
        return None;
    }
    match result {
        Ok(()) if quiet >= 1 => return None,
        Err(_) if quiet >= 2 => return None,
        _ => {}
    }
    let mut text = format!("\x1b_Gi={}", ids.id);
    if ids.number != 0 {
        text.push_str(&format!(",I={}", ids.number));
    }
    if ids.placement != 0 {
        text.push_str(&format!(",p={}", ids.placement));
    }
    text.push(';');
    match result {
        Ok(()) => text.push_str("OK"),
        Err(error) => text.push_str(&error.to_string()),
    }
    text.push_str("\x1b\\");
    Some(text.into_bytes())
}

/// The answer to a command the terminal could only read the control part of.
pub(crate) fn answer_dropped(control: &[u8]) -> Option<Vec<u8>> {
    let command = parse(control).ok()?;
    answer(
        command.answer_ids(),
        command.quiet,
        &Err(KittyError::new(
            "EFBIG",
            format!("a command may carry at most {MAX_KITTY_TRANSFER_BYTES} bytes"),
        )),
    )
}

/// An image a program transmitted, kept until it is deleted or evicted.
#[derive(Clone, Debug)]
pub(crate) struct StoredImage {
    pub(crate) number: u32,
    pub(crate) image: Arc<SixelImage>,
    /// Order of arrival, shared with placements, for evicting the oldest first.
    pub(crate) seq: u64,
}

/// A transfer whose last chunk has not arrived yet.
#[derive(Debug)]
struct Pending {
    command: Command,
    /// The base64 payload of every chunk so far.
    payload: Vec<u8>,
    /// Over the limit: the rest is skipped and the last chunk is answered with an
    /// error.
    overflowed: bool,
}

/// What a chunk did to the transfer it belongs to.
#[derive(Debug)]
pub(crate) enum Chunk {
    /// More chunks follow; nothing to do or answer yet.
    Incomplete,
    /// The command is complete, its whole payload collected.
    Complete(Command),
    /// The transfer went over [`MAX_KITTY_TRANSFER_BYTES`]; this is its answer.
    Refused(Command, KittyError),
}

/// The images one terminal keeps and the transfer in progress (R10).
#[derive(Debug, Default)]
pub(crate) struct KittyImages {
    images: HashMap<u32, StoredImage>,
    pending: Option<Pending>,
    /// The id given to the next image transmitted with a number but no id.
    next_id: u32,
}

impl KittyImages {
    /// Adds a command to the transfer it belongs to.
    ///
    /// A chunk after the first only carries `m` (and perhaps `q`); any command that
    /// names an action or an image of its own starts over, and the unfinished
    /// transfer is forgotten.
    pub(crate) fn chunk(&mut self, command: Command) -> Chunk {
        let continues = self.pending.is_some() && command.continues();
        if !continues {
            self.pending = None;
            if !command.more {
                return Chunk::Complete(command);
            }
            let overflowed = command.payload.len() > MAX_KITTY_TRANSFER_BYTES;
            let mut first = command;
            let payload = if overflowed {
                Vec::new()
            } else {
                std::mem::take(&mut first.payload)
            };
            self.pending = Some(Pending {
                command: first,
                payload,
                overflowed,
            });
            return Chunk::Incomplete;
        }
        let Some(pending) = self.pending.as_mut() else {
            return Chunk::Incomplete;
        };
        if !pending.overflowed {
            if pending.payload.len() + command.payload.len() > MAX_KITTY_TRANSFER_BYTES {
                pending.overflowed = true;
                pending.payload = Vec::new();
            } else {
                pending.payload.extend_from_slice(&command.payload);
            }
        }
        if command.has(b'q') {
            pending.command.quiet = command.quiet;
        }
        if command.more {
            return Chunk::Incomplete;
        }
        let Some(done) = self.pending.take() else {
            return Chunk::Incomplete;
        };
        let mut whole = done.command;
        whole.more = false;
        if done.overflowed {
            return Chunk::Refused(
                whole,
                KittyError::new(
                    "EFBIG",
                    format!("a transfer may carry at most {MAX_KITTY_TRANSFER_BYTES} bytes"),
                ),
            );
        }
        whole.payload = done.payload;
        Chunk::Complete(whole)
    }

    /// Forgets the transfer in progress, because one of its chunks was too large to
    /// keep; returns its first command, which the answer is addressed with.
    pub(crate) fn abandon(&mut self) -> Option<Command> {
        self.pending.take().map(|pending| pending.command)
    }

    /// Keeps a transmitted image under the id the command asked for, or a new one
    /// when it only gave a number. Returns the id.
    pub(crate) fn store(&mut self, command: &Command, image: Arc<SixelImage>, seq: u64) -> u32 {
        let id = if command.id != 0 {
            command.id
        } else {
            self.unused_id()
        };
        self.images.insert(
            id,
            StoredImage {
                number: command.number,
                image,
                seq,
            },
        );
        id
    }

    fn unused_id(&mut self) -> u32 {
        loop {
            // Ids the terminal chooses start high, away from the small ones programs
            // pick for themselves.
            self.next_id = self.next_id.wrapping_add(1).max(1 << 24);
            if !self.images.contains_key(&self.next_id) {
                return self.next_id;
            }
        }
    }

    /// The image with this id.
    pub(crate) fn get(&self, id: u32) -> Option<&StoredImage> {
        self.images.get(&id)
    }

    /// The id of the newest image transmitted with this number.
    pub(crate) fn newest_with_number(&self, number: u32) -> Option<u32> {
        self.images
            .iter()
            .filter(|(_, stored)| stored.number == number)
            .max_by_key(|(_, stored)| stored.seq)
            .map(|(id, _)| *id)
    }

    /// Forgets one image.
    pub(crate) fn remove(&mut self, id: u32) -> Option<StoredImage> {
        self.images.remove(&id)
    }

    /// Forgets every image and any transfer in progress (a terminal reset).
    pub(crate) fn clear(&mut self) {
        self.images.clear();
        self.pending = None;
    }

    /// Every kept image.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, &StoredImage)> {
        self.images.iter().map(|(id, stored)| (*id, stored))
    }

    /// How many images are kept.
    pub(crate) fn len(&self) -> usize {
        self.images.len()
    }
}

/// The pixels a transmit command carries, from wherever it says they are.
///
/// # Errors
///
/// `EBADF` when the data is in a local file or shared memory and `allow_local` is
/// off (nothing is read then); otherwise whatever reading or decoding found.
pub(crate) fn load(command: &Command, allow_local: bool) -> Result<SixelImage, KittyError> {
    let payload = decode_base64(&command.payload)?;
    let data = match command.medium {
        b'd' => payload,
        b'f' | b't' | b's' => {
            if !allow_local {
                return Err(KittyError::new(
                    "EBADF",
                    "this session may only send image data in the command (t=d)",
                ));
            }
            let name = String::from_utf8(payload)
                .map_err(|_| KittyError::invalid("the file name is not UTF-8"))?;
            match command.medium {
                b'f' => read_file(&name, command.data_size, command.data_offset, false)?,
                b't' => read_file(&name, command.data_size, command.data_offset, true)?,
                _ => read_shared_memory(&name, command.data_size, command.data_offset)?,
            }
        }
        other => {
            return Err(KittyError::invalid(format!(
                "unknown transmission medium {}",
                other as char
            )));
        }
    };
    decode_pixels(data, command)
}

fn decode_base64(payload: &[u8]) -> Result<Vec<u8>, KittyError> {
    let trimmed: Vec<u8> = payload
        .iter()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    engine
        .decode(&trimmed)
        .map_err(|_| KittyError::invalid("the payload is not base64"))
}

/// Reads a file a local program named, as `t=f` or `t=t` (R10).
///
/// Only a regular file is read, and never one under `/proc`, `/sys` or `/dev`: a
/// program must not make the terminal read a device or the kernel's view of another
/// process. A temporary file is deleted after reading, but only when it is in a
/// temporary directory and its path says it was written for this protocol, so a
/// program cannot use the terminal to delete other files.
fn read_file(
    name: &str,
    size: usize,
    offset: usize,
    temporary: bool,
) -> Result<Vec<u8>, KittyError> {
    let path = std::path::Path::new(name);
    let canonical = std::fs::canonicalize(path)
        .map_err(|error| KittyError::new("ENOENT", format!("cannot open the file: {error}")))?;
    if is_system_path(&canonical) {
        return Err(KittyError::new(
            "EPERM",
            "files under /proc, /sys and /dev are not read",
        ));
    }
    let metadata = std::fs::metadata(&canonical)
        .map_err(|error| KittyError::new("ENOENT", format!("cannot open the file: {error}")))?;
    if !metadata.is_file() {
        return Err(KittyError::invalid("not a regular file"));
    }
    let file = std::fs::File::open(&canonical)
        .map_err(|error| KittyError::new("EBADF", format!("cannot open the file: {error}")))?;
    let data = read_range(file, size, offset)?;
    if temporary && is_protocol_temp_file(&canonical) {
        let _ = std::fs::remove_file(&canonical);
    }
    Ok(data)
}

fn read_range(
    mut source: impl Read + std::io::Seek,
    size: usize,
    offset: usize,
) -> Result<Vec<u8>, KittyError> {
    if offset > 0 {
        source
            .seek(std::io::SeekFrom::Start(offset as u64))
            .map_err(|error| KittyError::new("EBADF", format!("cannot seek: {error}")))?;
    }
    let limit = if size == 0 {
        MAX_KITTY_TRANSFER_BYTES
    } else {
        size.min(MAX_KITTY_TRANSFER_BYTES)
    };
    let mut data = Vec::new();
    source
        .take(limit as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|error| KittyError::new("EBADF", format!("cannot read: {error}")))?;
    if data.len() > limit {
        if size == 0 {
            return Err(KittyError::new(
                "EFBIG",
                format!("the data is larger than {MAX_KITTY_TRANSFER_BYTES} bytes"),
            ));
        }
        data.truncate(limit);
    }
    Ok(data)
}

fn is_system_path(path: &std::path::Path) -> bool {
    if cfg!(windows) {
        return false;
    }
    let shm = std::path::Path::new("/dev/shm");
    ["/proc", "/sys", "/dev"]
        .iter()
        .any(|root| path.starts_with(root))
        && !path.starts_with(shm)
}

/// Whether the terminal may delete a `t=t` file after reading it.
fn is_protocol_temp_file(path: &std::path::Path) -> bool {
    if !path.to_string_lossy().contains("tty-graphics-protocol") {
        return false;
    }
    let mut roots = vec![std::env::temp_dir()];
    if cfg!(unix) {
        roots.push(std::path::PathBuf::from("/tmp"));
        roots.push(std::path::PathBuf::from("/dev/shm"));
    }
    roots.into_iter().any(|root| {
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        path.starts_with(root)
    })
}

/// Reads a POSIX shared memory object a local program named, as `t=s`, and unlinks
/// it as the protocol asks.
///
/// The object is mapped rather than read: macOS only allows a shared memory object
/// to be mapped.
#[cfg(unix)]
fn read_shared_memory(name: &str, size: usize, offset: usize) -> Result<Vec<u8>, KittyError> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};

    let c_name =
        CString::new(name).map_err(|_| KittyError::invalid("the shared memory name is invalid"))?;
    #[cfg(target_os = "macos")]
    let mode: libc::c_uint = 0;
    #[cfg(not(target_os = "macos"))]
    let mode: libc::mode_t = 0;
    // SAFETY: `c_name` is a valid NUL-terminated string for the duration of the call.
    let descriptor = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, mode) };
    if descriptor < 0 {
        return Err(KittyError::new(
            "ENOENT",
            format!(
                "cannot open the shared memory: {}",
                std::io::Error::last_os_error()
            ),
        ));
    }
    // SAFETY: `descriptor` was just opened and is owned by nothing else; the file
    // closes it when dropped.
    let file = unsafe { std::fs::File::from_raw_fd(descriptor) };
    let result = map_range(file.as_raw_fd(), size, offset);
    drop(file);
    // SAFETY: as above, `c_name` is valid for the call.
    unsafe {
        libc::shm_unlink(c_name.as_ptr());
    }
    result
}

/// Copies `size` bytes (all, when 0) from `offset` of the object open as `descriptor`.
#[cfg(unix)]
fn map_range(descriptor: libc::c_int, size: usize, offset: usize) -> Result<Vec<u8>, KittyError> {
    // SAFETY: an all-zero `stat` is a valid value for `fstat` to overwrite.
    let mut status: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `descriptor` is open and `status` is a valid, writable `stat`.
    if unsafe { libc::fstat(descriptor, &raw mut status) } != 0 {
        return Err(KittyError::new(
            "EBADF",
            format!(
                "cannot read the shared memory: {}",
                std::io::Error::last_os_error()
            ),
        ));
    }
    let total = usize::try_from(status.st_size).unwrap_or(0);
    if total == 0 || offset >= total {
        return Err(KittyError::new(
            "ENODATA",
            "the shared memory holds no data there",
        ));
    }
    let available = total - offset;
    let length = if size == 0 {
        available
    } else {
        size.min(available)
    };
    if length > MAX_KITTY_TRANSFER_BYTES {
        return Err(KittyError::new(
            "EFBIG",
            format!("the data is larger than {MAX_KITTY_TRANSFER_BYTES} bytes"),
        ));
    }
    // SAFETY: a read-only shared mapping of an open descriptor, `total` bytes long,
    // which is the object's size; it is unmapped below and nothing else holds it.
    let map = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            total,
            libc::PROT_READ,
            libc::MAP_SHARED,
            descriptor,
            0,
        )
    };
    if map == libc::MAP_FAILED {
        return Err(KittyError::new(
            "EBADF",
            format!(
                "cannot map the shared memory: {}",
                std::io::Error::last_os_error()
            ),
        ));
    }
    // SAFETY: `offset + length <= total`, inside the mapping made above.
    let data = unsafe { std::slice::from_raw_parts(map.cast::<u8>().add(offset), length) }.to_vec();
    // SAFETY: `map` and `total` are exactly what `mmap` returned and was given.
    unsafe {
        libc::munmap(map, total);
    }
    Ok(data)
}

/// Reads a named file mapping a local program created, as `t=s` on Windows.
///
/// Windows has no `shm_unlink`: the object goes away when its last handle closes,
/// so closing ours is the protocol's "unlink". The object's exact size is not
/// available, only the mapped region's, which is rounded up to a page; trailing
/// bytes past the image are ignored by the decoder, and `S` reads an exact range.
#[cfg(windows)]
fn read_shared_memory(name: &str, size: usize, offset: usize) -> Result<Vec<u8>, KittyError> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_READ, MEM_COMMIT, MEMORY_BASIC_INFORMATION, MapViewOfFile, OpenFileMappingW,
        UnmapViewOfFile, VirtualQuery,
    };

    if name.contains('\0') {
        return Err(KittyError::invalid("the shared memory name is invalid"));
    }
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string alive for the call.
    let handle = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr()) };
    if handle.is_null() {
        return Err(KittyError::new(
            "ENOENT",
            format!(
                "cannot open the shared memory: {}",
                std::io::Error::last_os_error()
            ),
        ));
    }
    // SAFETY: `handle` is an open file mapping; mapping all of it read-only.
    let view = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0) };
    let result = if view.Value.is_null() {
        Err(KittyError::new(
            "EBADF",
            format!(
                "cannot map the shared memory: {}",
                std::io::Error::last_os_error()
            ),
        ))
    } else {
        // SAFETY: an all-zero MEMORY_BASIC_INFORMATION is valid for VirtualQuery to
        // overwrite.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `view.Value` is the start of the view mapped above and `info` is
        // writable and as large as the length passed.
        let written = unsafe {
            VirtualQuery(
                view.Value,
                &raw mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        // Only committed pages may be read: a mapping created with SEC_RESERVE maps
        // reserved pages, and touching them faults. VirtualQuery reports the run of
        // pages sharing the first page's state, so a committed run bounds the read.
        let total = if written == 0 || info.State != MEM_COMMIT {
            0
        } else {
            info.RegionSize
        };
        let copied = copy_range(total, size, offset, |start, length| {
            // SAFETY: `start + length <= total`, inside the committed view.
            unsafe { std::slice::from_raw_parts(view.Value.cast::<u8>().add(start), length) }
                .to_vec()
        });
        // SAFETY: `view` is exactly what MapViewOfFile returned.
        unsafe {
            UnmapViewOfFile(view);
        }
        copied
    };
    // SAFETY: `handle` was opened above and is closed once.
    unsafe {
        CloseHandle(handle);
    }
    result
}

/// Checks a shared-memory range of `total` bytes and copies it with `read`.
#[cfg(windows)]
fn copy_range(
    total: usize,
    size: usize,
    offset: usize,
    read: impl FnOnce(usize, usize) -> Vec<u8>,
) -> Result<Vec<u8>, KittyError> {
    if total == 0 || offset >= total {
        return Err(KittyError::new(
            "ENODATA",
            "the shared memory holds no data there",
        ));
    }
    let available = total - offset;
    let length = if size == 0 {
        available
    } else {
        size.min(available)
    };
    if length > MAX_KITTY_TRANSFER_BYTES {
        return Err(KittyError::new(
            "EFBIG",
            format!("the data is larger than {MAX_KITTY_TRANSFER_BYTES} bytes"),
        ));
    }
    Ok(read(offset, length))
}

#[cfg(not(any(unix, windows)))]
fn read_shared_memory(_name: &str, _size: usize, _offset: usize) -> Result<Vec<u8>, KittyError> {
    Err(KittyError::invalid(
        "shared memory transmission is not supported on this platform",
    ))
}

/// Turns the bytes of a transmission into RGBA pixels.
fn decode_pixels(data: Vec<u8>, command: &Command) -> Result<SixelImage, KittyError> {
    let max_bytes = crate::core::MAX_IMAGE_BYTES;
    match command.format {
        24 | 32 => {
            let (width, height) = (
                command.source_width as usize,
                command.source_height as usize,
            );
            if width == 0 || height == 0 {
                return Err(KittyError::invalid("raw pixel data needs s and v"));
            }
            check_size(width, height)?;
            let channels = if command.format == 24 { 3 } else { 4 };
            let expected = width * height * channels;
            let data = if command.compressed {
                inflate(&data, expected)?
            } else {
                data
            };
            if data.len() < expected {
                return Err(KittyError::new(
                    "ENODATA",
                    format!(
                        "{width}x{height} pixels need {expected} bytes, got {}",
                        data.len()
                    ),
                ));
            }
            let rgba = if channels == 4 {
                let mut data = data;
                data.truncate(expected);
                data
            } else {
                let mut rgba = Vec::with_capacity(width * height * 4);
                for pixel in data[..expected].as_chunks::<3>().0 {
                    rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
                }
                rgba
            };
            Ok(SixelImage {
                width,
                height,
                rgba,
            })
        }
        100 => {
            let data = if command.compressed {
                inflate(&data, max_bytes)?
            } else {
                data
            };
            decode_png(&data)
        }
        other => Err(KittyError::invalid(format!("unknown format {other}"))),
    }
}

fn check_size(width: usize, height: usize) -> Result<(), KittyError> {
    if width > MAX_KITTY_SIDE || height > MAX_KITTY_SIDE {
        return Err(KittyError::new(
            "EFBIG",
            format!("an image may be at most {MAX_KITTY_SIDE} pixels on a side"),
        ));
    }
    if width * height * 4 > crate::core::MAX_IMAGE_BYTES {
        return Err(KittyError::new(
            "EFBIG",
            format!(
                "an image may hold at most {} bytes of pixels",
                crate::core::MAX_IMAGE_BYTES
            ),
        ));
    }
    Ok(())
}

/// Inflates zlib data, refusing more than `limit` bytes of output.
fn inflate(data: &[u8], limit: usize) -> Result<Vec<u8>, KittyError> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data)
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| KittyError::invalid("the data is not valid zlib"))?;
    if out.len() > limit {
        return Err(KittyError::new(
            "EFBIG",
            "the data inflates to more than the image can hold",
        ));
    }
    Ok(out)
}

fn decode_png(data: &[u8]) -> Result<SixelImage, KittyError> {
    let bad = |_| KittyError::invalid("the data is not a valid PNG image");
    let mut decoder = png::Decoder::new_with_limits(
        std::io::Cursor::new(data),
        png::Limits {
            bytes: crate::core::MAX_IMAGE_BYTES,
        },
    );
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().map_err(bad)?;
    let (width, height) = reader.info().size();
    let (width, height) = (width as usize, height as usize);
    check_size(width, height)?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| KittyError::new("EFBIG", "the image is too large"))?;
    let mut buffer = vec![0; size];
    let info = reader.next_frame(&mut buffer).map_err(bad)?;
    buffer.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buffer,
        png::ColorType::Rgb => buffer
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => buffer
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[0], pixel[0], pixel[0], pixel[1]])
            .collect(),
        png::ColorType::Grayscale => buffer
            .iter()
            .flat_map(|gray| [*gray, *gray, *gray, 255])
            .collect(),
        png::ColorType::Indexed => {
            return Err(KittyError::invalid("the PNG palette could not be expanded"));
        }
    };
    if rgba.len() != width * height * 4 {
        return Err(KittyError::invalid("the PNG image is truncated"));
    }
    Ok(SixelImage {
        width,
        height,
        rgba,
    })
}

/// The part `[x, y, w, h]` of `image`, the whole image when the crop covers it.
///
/// # Errors
///
/// `EINVAL` when the crop leaves nothing to show.
pub(crate) fn crop(image: &Arc<SixelImage>, crop: [u32; 4]) -> Result<Arc<SixelImage>, KittyError> {
    let [x, y, w, h] = crop.map(|value| value as usize);
    if x >= image.width || y >= image.height {
        return Err(KittyError::invalid("the crop starts outside the image"));
    }
    let width = if w == 0 {
        image.width - x
    } else {
        w.min(image.width - x)
    };
    let height = if h == 0 {
        image.height - y
    } else {
        h.min(image.height - y)
    };
    if x == 0 && y == 0 && width == image.width && height == image.height {
        return Ok(image.clone());
    }
    let mut rgba = Vec::with_capacity(width * height * 4);
    for row in y..y + height {
        let start = (row * image.width + x) * 4;
        rgba.extend_from_slice(&image.rgba[start..start + width * 4]);
    }
    Ok(Arc::new(SixelImage {
        width,
        height,
        rgba,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn keys_are_read_with_their_defaults() {
        let command =
            parse(b"a=T,f=24,s=2,v=1,i=7,p=3,c=4,r=2,X=1,Y=2,C=1,z=-5,q=1;AAAA").expect("valid");
        assert_eq!(command.action, b'T');
        assert_eq!(command.format, 24);
        assert_eq!((command.source_width, command.source_height), (2, 1));
        assert_eq!((command.id, command.placement), (7, 3));
        assert_eq!((command.cols, command.rows), (4, 2));
        assert_eq!(command.cell_offset, [1, 2]);
        assert!(command.keep_cursor);
        assert_eq!(command.z, -5);
        assert_eq!(command.quiet, 1);
        assert_eq!(command.payload, b"AAAA");

        let defaults = parse(b"").expect("an empty command is the defaults");
        assert_eq!(defaults.action, b't');
        assert_eq!(defaults.format, 32);
        assert_eq!(defaults.medium, b'd');
        assert_eq!(defaults.delete, b'a');
        assert!(!defaults.more);
    }

    #[test]
    fn a_malformed_key_or_value_is_refused() {
        for bad in [&b"a"[..], b"ab=1", b"i=x", b"a=TT", b"z=1.5"] {
            let error = parse(bad).expect_err("refused");
            assert_eq!(error.code(), "EINVAL", "{bad:?}");
        }
        // A key this terminal does not know is read past.
        assert!(parse(b"P=1,Q=2,H=3;").is_ok());
    }

    #[test]
    fn answers_follow_the_ids_and_the_quiet_level() {
        let ids = AnswerIds {
            id: 31,
            number: 0,
            placement: 0,
        };
        assert_eq!(
            answer(ids, 0, &Ok(())).as_deref(),
            Some(&b"\x1b_Gi=31;OK\x1b\\"[..])
        );
        let error = Err(KittyError::new("ENOENT", "no image"));
        assert_eq!(
            answer(ids, 1, &error).as_deref(),
            Some(&b"\x1b_Gi=31;ENOENT:no image\x1b\\"[..])
        );
        assert_eq!(answer(ids, 1, &Ok(())), None, "q=1 suppresses OK");
        assert_eq!(answer(ids, 2, &error), None, "q=2 suppresses errors");
        assert_eq!(
            answer(AnswerIds::default(), 0, &Ok(())),
            None,
            "a command without an id is never answered"
        );
        let numbered = AnswerIds {
            id: 99,
            number: 4,
            placement: 2,
        };
        assert_eq!(
            answer(numbered, 0, &Ok(())).as_deref(),
            Some(&b"\x1b_Gi=99,I=4,p=2;OK\x1b\\"[..])
        );
    }

    #[test]
    fn an_answer_read_back_is_recognised_and_commands_are_not() {
        let is_answer = |text: &str| parse(text.as_bytes()).expect("parsed").is_answer();
        // What this terminal (and Kitty) answers.
        assert!(is_answer("i=31;OK"));
        assert!(is_answer("i=99,I=4,p=2;OK"));
        assert!(is_answer("i=7;ENOENT:no image with id 7"));
        assert!(is_answer(
            "i=4;EBADF:a remote session may not read local files"
        ));
        assert!(is_answer("i=1;EINVAL:the value of s is not a number"));
        assert!(is_answer("i=1;ENOTSUPPORTED:animation is not supported"));
        assert!(is_answer("i=1;EINVAL"));
        // Commands programs send, even small ones.
        assert!(!is_answer("a=q,i=31,s=1,v=1,t=d,f=24;AAAA"));
        assert!(!is_answer("a=T,f=32,s=1,v=1,i=1;AAAAAA=="));
        assert!(!is_answer("a=p,i=7,p=1"));
        assert!(!is_answer("a=d,d=I,i=1"));
        assert!(
            !is_answer("f=100,i=2;OK"),
            "an action key or format makes it a command"
        );
        assert!(!is_answer("m=0;OK"), "a later chunk is not an answer");
        assert!(!is_answer("i=1;OKAY"));
        assert!(!is_answer("i=1;EAAAAA=="));
        assert!(!is_answer("i=1;E:"));
        assert!(!is_answer("i=1"));
        assert!(!is_answer("I=5;OK"), "every answer carries i");
    }

    #[test]
    fn rgb_and_rgba_become_rgba() {
        let rgb =
            parse(format!("f=24,s=2,v=1;{}", b64(&[1, 2, 3, 4, 5, 6])).as_bytes()).expect("valid");
        let image = load(&rgb, false).expect("decodes");
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.rgba, vec![1, 2, 3, 255, 4, 5, 6, 255]);

        let rgba = parse(format!("f=32,s=1,v=1;{}", b64(&[9, 8, 7, 6])).as_bytes()).expect("valid");
        assert_eq!(load(&rgba, false).expect("decodes").rgba, vec![9, 8, 7, 6]);

        let short = parse(format!("f=32,s=2,v=2;{}", b64(&[0; 4])).as_bytes()).expect("valid");
        assert_eq!(load(&short, false).expect_err("short").code(), "ENODATA");
        let no_size = parse(format!("f=32;{}", b64(&[0; 4])).as_bytes()).expect("valid");
        assert_eq!(load(&no_size, false).expect_err("no size").code(), "EINVAL");
    }

    #[test]
    fn zlib_compressed_data_is_inflated() {
        use std::io::Write;
        let pixels: Vec<u8> = (0..4 * 4 * 3).map(|value| value as u8).collect();
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&pixels).expect("compresses");
        let compressed = encoder.finish().expect("compresses");
        let command =
            parse(format!("f=24,o=z,s=4,v=4;{}", b64(&compressed)).as_bytes()).expect("valid");
        let image = load(&command, false).expect("decodes");
        assert_eq!(image.rgba.len(), 4 * 4 * 4);
        assert_eq!(&image.rgba[..8], &[0, 1, 2, 255, 3, 4, 5, 255]);

        let garbage =
            parse(format!("f=24,o=z,s=4,v=4;{}", b64(b"not zlib")).as_bytes()).expect("valid");
        assert_eq!(load(&garbage, false).expect_err("garbage").code(), "EINVAL");
    }

    /// A PNG of `width` x `height` in the given colour type, every pixel `sample`.
    pub(crate) fn png_bytes(
        width: u32,
        height: u32,
        color: png::ColorType,
        sample: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(color);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("header");
            let data: Vec<u8> = (0..width * height)
                .flat_map(|_| sample.iter().copied())
                .collect();
            writer.write_image_data(&data).expect("data");
        }
        out
    }

    #[test]
    fn png_images_of_every_colour_type_become_rgba() {
        let cases: [(png::ColorType, &[u8], [u8; 4]); 4] = [
            (png::ColorType::Rgba, &[10, 20, 30, 40], [10, 20, 30, 40]),
            (png::ColorType::Rgb, &[10, 20, 30], [10, 20, 30, 255]),
            (png::ColorType::Grayscale, &[77], [77, 77, 77, 255]),
            (png::ColorType::GrayscaleAlpha, &[77, 5], [77, 77, 77, 5]),
        ];
        for (color, sample, expected) in cases {
            let png = png_bytes(3, 2, color, sample);
            let command = parse(format!("f=100;{}", b64(&png)).as_bytes()).expect("valid");
            let image = load(&command, false).expect("decodes");
            assert_eq!((image.width, image.height), (3, 2), "{color:?}");
            assert_eq!(&image.rgba[..4], &expected, "{color:?}");
            assert_eq!(image.rgba.len(), 3 * 2 * 4);
        }
        let broken = parse(format!("f=100;{}", b64(b"\x89PNG broken")).as_bytes()).expect("valid");
        assert_eq!(load(&broken, false).expect_err("broken").code(), "EINVAL");
    }

    #[test]
    fn a_remote_session_naming_a_local_file_gets_ebadf_and_nothing_is_read() {
        let directory = std::env::temp_dir().join(format!(
            "shellune-kitty-remote-{}-tty-graphics-protocol",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("a directory");
        let file = directory.join("image.rgba");
        std::fs::write(&file, [1, 2, 3, 4]).expect("written");
        let name = b64(file.to_string_lossy().as_bytes());
        for medium in ['f', 't', 's'] {
            let command =
                parse(format!("t={medium},f=32,s=1,v=1;{name}").as_bytes()).expect("valid");
            let error = load(&command, false).expect_err("refused");
            assert_eq!(error.code(), "EBADF", "t={medium}");
        }
        assert!(file.exists(), "a refused t=t must not delete the file");

        // The same file from a local session is read, and t=t deletes it because it
        // is a protocol file in the temporary directory.
        let command = parse(format!("t=f,f=32,s=1,v=1;{name}").as_bytes()).expect("valid");
        assert_eq!(load(&command, true).expect("read").rgba, vec![1, 2, 3, 4]);
        assert!(file.exists(), "t=f never deletes");
        let command = parse(format!("t=t,f=32,s=1,v=1;{name}").as_bytes()).expect("valid");
        assert_eq!(load(&command, true).expect("read").rgba, vec![1, 2, 3, 4]);
        assert!(!file.exists(), "t=t deletes a protocol temporary file");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    #[test]
    fn a_local_session_reads_a_named_file_mapping_on_windows() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
        };

        let name = format!("shellune-kitty-shm-{}", std::process::id());
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let pixels = [9u8, 8, 7, 6, 5, 4, 3, 2];
        // SAFETY: a page-file-backed mapping of 8 bytes under a NUL-terminated name.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                pixels.len() as u32,
                wide.as_ptr(),
            )
        };
        assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());
        // SAFETY: `handle` is the mapping just created; the view is at least 8 bytes.
        unsafe {
            let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, 0);
            assert!(!view.Value.is_null());
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), view.Value.cast::<u8>(), 8);
            UnmapViewOfFile(view);
        }

        let encoded = b64(name.as_bytes());
        let command = parse(format!("t=s,f=32,s=2,v=1;{encoded}").as_bytes()).expect("valid");
        assert_eq!(load(&command, true).expect("read").rgba, pixels.to_vec());
        let command =
            parse(format!("t=s,f=32,s=1,v=1,S=4,O=4;{encoded}").as_bytes()).expect("valid");
        assert_eq!(load(&command, true).expect("read").rgba, vec![5, 4, 3, 2]);
        let command = parse(format!("t=s,f=32,s=2,v=1;{encoded}").as_bytes()).expect("valid");
        assert_eq!(load(&command, false).expect_err("remote").code(), "EBADF");
        // SAFETY: closing the creator's handle once.
        unsafe {
            CloseHandle(handle);
        }

        let missing = b64(format!("{name}-missing").as_bytes());
        let command = parse(format!("t=s,f=32,s=1,v=1;{missing}").as_bytes()).expect("valid");
        assert_eq!(load(&command, true).expect_err("missing").code(), "ENOENT");
    }

    #[cfg(windows)]
    #[test]
    fn a_reserved_but_uncommitted_file_mapping_is_enodata_and_never_read() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE, SEC_RESERVE};

        let name = format!("shellune-kitty-shm-reserved-{}", std::process::id());
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: a page-file-backed mapping of 64 KiB whose pages are only reserved,
        // under a NUL-terminated name. Nothing commits them.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                64 * 1024,
                wide.as_ptr(),
            )
        };
        assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());

        // Reading a reserved page would fault the process; reaching the asserts at
        // all shows the pages were not touched.
        let encoded = b64(name.as_bytes());
        let command = parse(format!("t=s,f=32,s=2,v=1;{encoded}").as_bytes()).expect("valid");
        assert_eq!(
            load(&command, true).expect_err("reserved").code(),
            "ENODATA"
        );
        let command =
            parse(format!("t=s,f=32,s=1,v=1,S=4,O=4;{encoded}").as_bytes()).expect("valid");
        assert_eq!(
            load(&command, true).expect_err("reserved").code(),
            "ENODATA"
        );
        // SAFETY: closing the creator's handle once.
        unsafe {
            CloseHandle(handle);
        }
    }

    #[test]
    fn a_temporary_file_outside_the_protocol_names_is_read_but_kept() {
        let file =
            std::env::temp_dir().join(format!("shellune-kitty-keep-{}.rgba", std::process::id()));
        std::fs::write(&file, [5, 6, 7, 8, 9]).expect("written");
        let name = b64(file.to_string_lossy().as_bytes());
        let command = parse(format!("t=t,f=32,s=1,v=1,S=4,O=1;{name}").as_bytes()).expect("valid");
        assert_eq!(load(&command, true).expect("read").rgba, vec![6, 7, 8, 9]);
        assert!(
            file.exists(),
            "only a file named for the protocol is deleted"
        );
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn a_missing_file_or_a_directory_is_an_error() {
        let missing = b64(b"/definitely/not/here.png");
        let command = parse(format!("t=f,f=100;{missing}").as_bytes()).expect("valid");
        assert_eq!(load(&command, true).expect_err("missing").code(), "ENOENT");
        let directory = b64(std::env::temp_dir().to_string_lossy().as_bytes());
        let command = parse(format!("t=f,f=100;{directory}").as_bytes()).expect("valid");
        assert_eq!(
            load(&command, true).expect_err("directory").code(),
            "EINVAL"
        );
    }

    #[test]
    fn chunks_are_collected_until_the_last_one() {
        let mut images = KittyImages::default();
        let pixels = b64(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let (first, second) = pixels.split_at(4);
        let start = parse(format!("a=T,f=32,s=2,v=1,i=5,m=1;{first}").as_bytes()).expect("valid");
        assert!(matches!(images.chunk(start), Chunk::Incomplete));
        let end = parse(format!("m=0;{second}").as_bytes()).expect("valid");
        let Chunk::Complete(whole) = images.chunk(end) else {
            panic!("the last chunk completes the transfer");
        };
        assert_eq!(whole.action, b'T');
        assert_eq!(whole.id, 5);
        assert_eq!(
            load(&whole, false).expect("decodes").rgba,
            vec![1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn a_new_command_abandons_an_unfinished_transfer() {
        let mut images = KittyImages::default();
        let start = parse(b"a=t,f=32,s=1,v=1,i=5,m=1;AAAA").expect("valid");
        assert!(matches!(images.chunk(start), Chunk::Incomplete));
        let other = parse(b"a=d,d=a").expect("valid");
        let Chunk::Complete(command) = images.chunk(other) else {
            panic!("a delete is its own command");
        };
        assert_eq!(command.action, b'd');
        // A stray last chunk after that belongs to nothing.
        let stray = parse(b"m=0;AAAA").expect("valid");
        assert!(matches!(images.chunk(stray), Chunk::Complete(_)));
    }

    #[test]
    fn a_transfer_over_the_limit_is_refused_after_its_last_chunk() {
        let mut images = KittyImages::default();
        let start = parse(b"a=t,f=32,s=1,v=1,i=5,m=1;").expect("valid");
        assert!(matches!(images.chunk(start), Chunk::Incomplete));
        let block = vec![b'A'; 4 * 1024 * 1024];
        let mut chunk = parse(b"m=1").expect("valid");
        chunk.payload = block;
        for _ in 0..(MAX_KITTY_TRANSFER_BYTES / (4 * 1024 * 1024)) + 1 {
            assert!(matches!(images.chunk(chunk.clone()), Chunk::Incomplete));
        }
        let end = parse(b"m=0;AAAA").expect("valid");
        let Chunk::Refused(command, error) = images.chunk(end) else {
            panic!("an oversized transfer is refused");
        };
        assert_eq!(command.id, 5);
        assert_eq!(error.code(), "EFBIG");
        assert!(images.pending.is_none(), "nothing is kept of it");
    }

    #[test]
    fn a_dropped_command_is_answered_from_its_control_keys() {
        assert_eq!(
            answer_dropped(b"a=T,i=9").map(String::from_utf8),
            Some(Ok(format!(
                "\x1b_Gi=9;EFBIG:a command may carry at most {MAX_KITTY_TRANSFER_BYTES} bytes\x1b\\"
            )))
        );
        assert_eq!(answer_dropped(b"a=T"), None, "no id, no answer");
    }

    #[test]
    fn an_image_with_a_number_gets_a_fresh_id_and_the_newest_wins() {
        let mut images = KittyImages::default();
        let image = Arc::new(SixelImage {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        });
        let numbered = parse(b"I=7").expect("valid");
        let first = images.store(&numbered, image.clone(), 1);
        let second = images.store(&numbered, image.clone(), 2);
        assert_ne!(first, second);
        assert!(
            first >= 1 << 24,
            "chosen ids stay away from a program's own"
        );
        assert_eq!(images.newest_with_number(7), Some(second));
        let explicit = parse(b"i=3").expect("valid");
        assert_eq!(images.store(&explicit, image, 3), 3);
        assert_eq!(images.len(), 3);
    }

    #[test]
    fn cropping_takes_the_asked_part_and_refuses_an_empty_one() {
        let image = Arc::new(SixelImage {
            width: 3,
            height: 2,
            rgba: (0..24).collect(),
        });
        let whole = crop(&image, [0, 0, 0, 0]).expect("whole");
        assert!(Arc::ptr_eq(&whole, &image), "the whole image is not copied");
        let part = crop(&image, [1, 1, 2, 5]).expect("part");
        assert_eq!((part.width, part.height), (2, 1));
        assert_eq!(part.rgba, (16..24).collect::<Vec<u8>>());
        assert_eq!(
            crop(&image, [3, 0, 0, 0]).expect_err("outside").code(),
            "EINVAL"
        );
    }
}
