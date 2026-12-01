//! The RDPDR drive channel: one mapped folder, served file by file.
//!
//! The server only ever names paths inside the device, but a name can still leave
//! the folder through "..", an absolute path or a link that resolves elsewhere. Every
//! open is re-checked here after resolution, so the channel can never reach a file the
//! user did not map.
use super::mcs::Channels;
use super::wire::{Packet, invalid};
use crate::{DriveProblem, DriveRefusal, Event, Notice};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PAKID_CORE_SERVER_ANNOUNCE: u16 = 0x496e;
const PAKID_CORE_CLIENTID_CONNECTION: u16 = 0x4343;
const PAKID_CORE_CLIENT_NAME: u16 = 0x434e;
const PAKID_CORE_SERVER_CAPABILITY: u16 = 0x5350;
const PAKID_CORE_CLIENT_CAPABILITY: u16 = 0x4350;
const PAKID_CORE_DEVICELIST_ANNOUNCE: u16 = 0x4441;
const PAKID_CORE_DEVICE_REPLY: u16 = 0x6472;
const PAKID_CORE_DEVICE_IOREQUEST: u16 = 0x4952;
const PAKID_CORE_DEVICE_IOCOMPLETION: u16 = 0x4943;

const RDPDR_DEVICE_FS: u32 = 8;
const DEVICE_ID: u32 = 1;

const IRP_MJ_CREATE: u32 = 0;
const IRP_MJ_CLOSE: u32 = 2;
const IRP_MJ_READ: u32 = 3;
const IRP_MJ_WRITE: u32 = 4;
const IRP_MJ_QUERY_INFORMATION: u32 = 5;
const IRP_MJ_SET_INFORMATION: u32 = 6;
const IRP_MJ_QUERY_VOLUME_INFORMATION: u32 = 10;
const IRP_MJ_DIRECTORY_CONTROL: u32 = 12;
const IRP_MN_QUERY_DIRECTORY: u32 = 1;

/// Create options this channel honours.
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_DELETE_ON_CLOSE: u32 = 0x0000_1000;

/// DesiredAccess bits that require a writable file handle.
const EXPLICIT_WRITE_ACCESS: u32 = 0x0000_0002 // FILE_WRITE_DATA
    | 0x0000_0004 // FILE_APPEND_DATA
    | 0x0000_0100 // FILE_WRITE_ATTRIBUTES
    | 0x1000_0000 // GENERIC_ALL
    | 0x4000_0000; // GENERIC_WRITE
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;

/// Create completion `Information` values ([MS-RDPEFS] 2.2.1.5.1).
const FILE_SUPERSEDED: u8 = 0;
const FILE_OPENED: u8 = 1;
const FILE_CREATED: u8 = 2;
const FILE_OVERWRITTEN: u8 = 3;

/// File information classes ([MS-FSCC] 2.4).
const FILE_BASIC_INFORMATION: u32 = 4;
const FILE_STANDARD_INFORMATION: u32 = 5;
const FILE_RENAME_INFORMATION: u32 = 10;
const FILE_DISPOSITION_INFORMATION: u32 = 13;
const FILE_ALLOCATION_INFORMATION: u32 = 19;
const FILE_END_OF_FILE_INFORMATION: u32 = 20;
const FILE_ATTRIBUTE_TAG_INFORMATION: u32 = 35;

/// Volume information classes ([MS-FSCC] 2.5).
const FILE_FS_VOLUME_INFORMATION: u32 = 1;
const FILE_FS_SIZE_INFORMATION: u32 = 3;
const FILE_FS_ATTRIBUTE_INFORMATION: u32 = 5;
const FILE_FS_FULL_SIZE_INFORMATION: u32 = 7;

/// File attribute flags ([MS-FSCC] 2.6).
const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;

/// Synthetic virtual-drive geometry reported to volume space queries.
const VOLUME_BYTES_PER_SECTOR: u32 = 512;
const VOLUME_SECTORS_PER_UNIT: u32 = 8;
const VOLUME_UNIT_BYTES: u64 = VOLUME_BYTES_PER_SECTOR as u64 * VOLUME_SECTORS_PER_UNIT as u64;
const VOLUME_TOTAL_UNITS: u64 = 16 * 1024 * 1024; // 64 GiB
const VOLUME_AVAILABLE_UNITS: u64 = 16 * 1024 * 1024;
const VOLUME_SERIAL_NUMBER: u32 = 0x5348_4c4e; // "SHLN"
/// FILE_CASE_PRESERVED_NAMES | FILE_UNICODE_ON_DISK.
const VOLUME_FS_ATTRIBUTES: u32 = 0x0000_0006;

/// Windows FILETIME conversion constants (100 ns ticks between 1601 and 1970).
const WINDOWS_TICKS_PER_SECOND: u64 = 10_000_000;
const SECONDS_1601_TO_1970: u64 = 11_644_473_600;

const STATUS_SUCCESS: u32 = 0;
const STATUS_NOT_SUPPORTED: u32 = 0xc000_00bb;
const STATUS_ACCESS_DENIED: u32 = 0xc000_0022;
const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xc000_0034;
const STATUS_OBJECT_NAME_COLLISION: u32 = 0xc000_0035;
const STATUS_INVALID_PARAMETER: u32 = 0xc000_000d;
const STATUS_NO_MORE_FILES: u32 = 0x8000_001a;
const STATUS_BUFFER_OVERFLOW: u32 = 0x8000_0005;

/// How many bytes one directory listing answer may carry. RDPDR carries no length
/// in the request, so this is the channel's own page size.
const LISTING_BUDGET: usize = 16 * 1024;
const STATUS_NOT_A_DIRECTORY: u32 = 0xc000_010e;

/// How many files the server may hold open at once; beyond it a create fails
/// instead of growing without bound.
const MAX_OPEN: usize = 64;

/// One file the server has open, with what it takes to close it properly.
struct Open {
    handle: File,
    path: PathBuf,
    directory: bool,
    delete_on_close: bool,
    /// A directory listing in progress: the entries found and how many were sent.
    listing: Option<(Vec<Listed>, usize)>,
}

/// One entry of a directory listing, kept so a query can be continued.
struct Listed {
    name: String,
    directory: bool,
    size: u64,
    attributes: u32,
    created: u64,
    accessed: u64,
    modified: u64,
}

pub(super) struct Drive {
    folder: Option<PathBuf>,
    emit: super::Emit,
    open: HashMap<u32, Open>,
    next_file: u32,
}

impl Drive {
    pub(super) fn new(folder: Option<PathBuf>, emit: super::Emit) -> Drive {
        let folder = folder.map(|path| path.canonicalize().unwrap_or(path));
        Drive {
            folder,
            emit,
            open: HashMap::new(),
            next_file: 1,
        }
    }

    /// The server announces the channel; everything else follows that message.
    pub(super) fn on_data(
        &mut self,
        ch: &Channels,
        out: &mut impl Write,
        body: &[u8],
    ) -> io::Result<()> {
        let Some(id) = ch.drive else { return Ok(()) };
        let mut p = Packet(body);
        if p.le16()? != 0x4472 {
            return Err(invalid("unexpected RDPDR component"));
        }
        let _packet_id = p.le16()?;
        let kind = p.le16()?;
        match kind {
            PAKID_CORE_SERVER_ANNOUNCE => {
                let _version = p.le16()?;
                let _client = p.le32()?;
                self.connect(ch, out, id)
            }
            PAKID_CORE_SERVER_CAPABILITY => {
                let mut caps = Vec::new();
                for (capability, size) in [(1u16, 24usize), (5, 16)] {
                    caps.extend_from_slice(&capability.to_le_bytes());
                    caps.extend_from_slice(&u16::try_from(size + 8).unwrap_or(0).to_le_bytes());
                    caps.extend_from_slice(&2u32.to_le_bytes());
                    caps.extend_from_slice(&vec![0; size]);
                }
                let mut packet = Vec::new();
                packet.extend_from_slice(&2u16.to_le_bytes());
                packet.extend_from_slice(&0u16.to_le_bytes());
                packet.extend_from_slice(&caps);
                self.send(ch, out, id, PAKID_CORE_CLIENT_CAPABILITY, &[&packet])
            }
            PAKID_CORE_DEVICE_REPLY => {
                let _device = p.le32()?;
                let result = p.le32()?;
                if result != 0 {
                    (self.emit)(Event::Notice {
                        notice: Notice::DriveRefused(DriveRefusal::Declined(result)),
                    });
                }
                Ok(())
            }
            PAKID_CORE_DEVICE_IOREQUEST => {
                let device = p.le32()?;
                let file = p.le32()?;
                let completion = p.le32()?;
                let major = p.le32()?;
                let minor = p.le32()?;
                let (status, data) = self.request(major, minor, file, &mut p)?;
                let mut answer = Vec::with_capacity(data.len() + 12);
                answer.extend_from_slice(&device.to_le_bytes());
                answer.extend_from_slice(&completion.to_le_bytes());
                answer.extend_from_slice(&status.to_le_bytes());
                answer.extend_from_slice(&data);
                self.send(ch, out, id, PAKID_CORE_DEVICE_IOCOMPLETION, &[&answer])
            }
            _ => Ok(()),
        }
    }

    fn connect(&mut self, ch: &Channels, out: &mut impl Write, id: u16) -> io::Result<()> {
        let Some(folder) = self.folder.clone() else {
            return Ok(());
        };
        if let Err(problem) = folders(&folder) {
            (self.emit)(Event::Notice {
                notice: Notice::DriveUnavailable(problem),
            });
            return Ok(());
        }
        let client = 0x5348_4c4eu32; // "SHLN"
        self.send(
            ch,
            out,
            id,
            PAKID_CORE_CLIENTID_CONNECTION,
            &[
                &1u16.to_le_bytes()[..],
                &2u16.to_le_bytes()[..],
                &client.to_le_bytes()[..],
                &client.to_le_bytes()[..],
            ],
        )?;
        let mut name = Vec::new();
        name.extend_from_slice(&1u32.to_le_bytes());
        name.extend_from_slice(&0u32.to_le_bytes());
        let computer: Vec<u16> = "Shellune".encode_utf16().collect();
        name.extend_from_slice(
            &u32::try_from((computer.len() + 1) * 2)
                .unwrap_or(0)
                .to_le_bytes(),
        );
        for unit in &computer {
            name.extend_from_slice(&unit.to_le_bytes());
        }
        name.extend_from_slice(&0u16.to_le_bytes());
        self.send(ch, out, id, PAKID_CORE_CLIENT_NAME, &[&name])?;
        let mut list = Vec::new();
        list.extend_from_slice(&1u32.to_le_bytes());
        list.extend_from_slice(&RDPDR_DEVICE_FS.to_le_bytes());
        list.extend_from_slice(&DEVICE_ID.to_le_bytes());
        let mut drive_name = [0u8; 8];
        drive_name[..crate::DRIVE_NAME.len()].copy_from_slice(crate::DRIVE_NAME.as_bytes());
        list.extend_from_slice(&drive_name);
        self.send(ch, out, id, PAKID_CORE_DEVICELIST_ANNOUNCE, &[&list])
    }

    fn request(
        &mut self,
        major: u32,
        minor: u32,
        file: u32,
        p: &mut Packet<'_>,
    ) -> io::Result<(u32, Vec<u8>)> {
        let Some(root) = self.folder.clone() else {
            return Ok((STATUS_ACCESS_DENIED, Vec::new()));
        };
        match major {
            IRP_MJ_CREATE => {
                let desired = p.le32()?;
                p.take(8)?;
                let _attributes = p.le32()?;
                let _shared = p.le32()?;
                let disposition = p.le32()?;
                let options = p.le32()?;
                let length =
                    usize::try_from(p.le32()?).map_err(|_| invalid("RDPDR path too long"))?;
                let path = utf16(p.take(length)?)?;
                if self.open.len() >= MAX_OPEN {
                    return Ok((STATUS_ACCESS_DENIED, Vec::new()));
                }
                let resolved = match resolve(&root, &path) {
                    Ok(path) => path,
                    Err(status) => return Ok((status, Vec::new())),
                };
                let directory = options & FILE_DIRECTORY_FILE != 0
                    || resolved
                        .metadata()
                        .map(|meta| meta.is_dir())
                        .unwrap_or(false);
                let delete_on_close = options & FILE_DELETE_ON_CLOSE != 0;
                if delete_on_close && resolved == root {
                    return Ok((STATUS_ACCESS_DENIED, Vec::new()));
                }
                let opened = if directory {
                    open_directory(&resolved, disposition)
                } else {
                    open_file(&resolved, desired, disposition)
                };
                match opened {
                    Ok((handle, information)) => {
                        let id = self.next_file;
                        self.next_file = self.next_file.wrapping_add(1).max(1);
                        self.open.insert(
                            id,
                            Open {
                                handle,
                                path: resolved,
                                directory,
                                delete_on_close,
                                listing: None,
                            },
                        );
                        let mut data = id.to_le_bytes().to_vec();
                        data.push(information);
                        Ok((STATUS_SUCCESS, data))
                    }
                    Err(error) => Ok((status_of(&error), Vec::new())),
                }
            }
            IRP_MJ_READ => {
                let length = usize::try_from(p.le32()?).unwrap_or(0);
                if length > crate::MAX_FRAME_BYTES {
                    return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
                }
                let offset = u64::from_le_bytes(p.take(8)?.try_into().unwrap());
                if p.0.len() >= 20 {
                    p.take(20)?;
                }
                let Some(open) = self.open.get_mut(&file) else {
                    return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
                };
                if open.directory {
                    return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
                }
                if let Err(error) = open.handle.seek(SeekFrom::Start(offset)) {
                    return Ok((status_of(&error), Vec::new()));
                }
                let mut buffer = vec![0; length];
                let read = match open.handle.read(&mut buffer) {
                    Ok(read) => read,
                    Err(error) => return Ok((status_of(&error), Vec::new())),
                };
                let mut reply = Vec::with_capacity(4 + read);
                reply.extend_from_slice(&u32::try_from(read).unwrap_or(0).to_le_bytes());
                reply.extend_from_slice(&buffer[..read]);
                Ok((STATUS_SUCCESS, reply))
            }
            IRP_MJ_WRITE => {
                let length = usize::try_from(p.le32()?).unwrap_or(0);
                let offset = u64::from_le_bytes(p.take(8)?.try_into().unwrap());
                p.take(20)?;
                let data = p.take(length)?;
                let Some(open) = self.open.get_mut(&file) else {
                    return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
                };
                if open.directory {
                    return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
                }
                if let Err(error) = open.handle.seek(SeekFrom::Start(offset)) {
                    return Ok((status_of(&error), Vec::new()));
                }
                if let Err(error) = open.handle.write_all(data) {
                    return Ok((status_of(&error), Vec::new()));
                }
                Ok((
                    STATUS_SUCCESS,
                    u32::try_from(data.len())
                        .unwrap_or(0)
                        .to_le_bytes()
                        .to_vec(),
                ))
            }
            IRP_MJ_QUERY_INFORMATION => self.query_information(file, p),
            IRP_MJ_QUERY_VOLUME_INFORMATION => self.query_volume_information(&root, file, p),
            IRP_MJ_CLOSE => {
                if let Some(open) = self.open.remove(&file) {
                    delete_if_allowed(Some(&root), open);
                }
                Ok((STATUS_SUCCESS, Vec::new()))
            }
            IRP_MJ_DIRECTORY_CONTROL if minor == IRP_MN_QUERY_DIRECTORY => {
                self.query_directory(&root, file, p)
            }
            IRP_MJ_SET_INFORMATION => self.set_information(&root, file, p),
            _ => Ok((STATUS_NOT_SUPPORTED, Vec::new())),
        }
    }

    /// Answers `IRP_MJ_QUERY_INFORMATION` ([MS-RDPEFS] 2.2.3.3.8 / 2.2.3.4.8).
    fn query_information(&mut self, file: u32, p: &mut Packet<'_>) -> io::Result<(u32, Vec<u8>)> {
        let class = p.le32()?;
        p.take(24)?;
        let Some(open) = self.open.get(&file) else {
            return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
        };
        let meta = match open.handle.metadata().or_else(|_| fs::metadata(&open.path)) {
            Ok(meta) => meta,
            Err(error) => return Ok((status_of(&error), Vec::new())),
        };
        match class {
            FILE_BASIC_INFORMATION => {
                let (created, accessed, modified) = metadata_times(&meta);
                let mut body = Vec::with_capacity(36);
                body.extend_from_slice(&created.to_le_bytes());
                body.extend_from_slice(&accessed.to_le_bytes());
                body.extend_from_slice(&modified.to_le_bytes());
                body.extend_from_slice(&modified.to_le_bytes()); // ChangeTime
                body.extend_from_slice(&file_attributes(&meta).to_le_bytes());
                Ok((STATUS_SUCCESS, length_prefixed(body)))
            }
            FILE_STANDARD_INFORMATION => {
                let end_of_file = if open.directory { 0 } else { meta.len() };
                let alloc = if open.directory {
                    0
                } else {
                    allocation_size(&meta)
                };
                let mut body = Vec::with_capacity(24);
                body.extend_from_slice(&alloc.to_le_bytes());
                body.extend_from_slice(&end_of_file.to_le_bytes());
                body.extend_from_slice(&1u32.to_le_bytes()); // NumberOfLinks
                body.push(u8::from(open.delete_on_close)); // DeletePending
                body.push(u8::from(open.directory)); // Directory
                body.extend_from_slice(&[0, 0]); // Reserved
                Ok((STATUS_SUCCESS, length_prefixed(body)))
            }
            FILE_ATTRIBUTE_TAG_INFORMATION => {
                let mut body = Vec::with_capacity(8);
                body.extend_from_slice(&file_attributes(&meta).to_le_bytes());
                body.extend_from_slice(&0u32.to_le_bytes()); // ReparseTag
                Ok((STATUS_SUCCESS, length_prefixed(body)))
            }
            _ => Ok((STATUS_NOT_SUPPORTED, Vec::new())),
        }
    }

    /// Answers `IRP_MJ_QUERY_VOLUME_INFORMATION` ([MS-RDPEFS] 2.2.3.3.6 / 2.2.3.4.6).
    fn query_volume_information(
        &mut self,
        root: &Path,
        file: u32,
        p: &mut Packet<'_>,
    ) -> io::Result<(u32, Vec<u8>)> {
        let class = p.le32()?;
        p.take(24)?;
        if !self.open.contains_key(&file) {
            return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
        }
        match class {
            FILE_FS_VOLUME_INFORMATION => {
                let created = fs::metadata(root)
                    .map(|meta| metadata_times(&meta).0)
                    .unwrap_or(0);
                let label: Vec<u8> = crate::DRIVE_NAME
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect();
                let mut body = Vec::with_capacity(18 + label.len());
                body.extend_from_slice(&created.to_le_bytes());
                body.extend_from_slice(&VOLUME_SERIAL_NUMBER.to_le_bytes());
                body.extend_from_slice(&u32::try_from(label.len()).unwrap_or(0).to_le_bytes());
                body.push(0); // SupportsObjects
                body.push(0); // Reserved
                body.extend_from_slice(&label);
                Ok((STATUS_SUCCESS, length_prefixed(body)))
            }
            FILE_FS_SIZE_INFORMATION => {
                let mut body = Vec::with_capacity(24);
                body.extend_from_slice(&VOLUME_TOTAL_UNITS.to_le_bytes());
                body.extend_from_slice(&VOLUME_AVAILABLE_UNITS.to_le_bytes());
                body.extend_from_slice(&VOLUME_SECTORS_PER_UNIT.to_le_bytes());
                body.extend_from_slice(&VOLUME_BYTES_PER_SECTOR.to_le_bytes());
                Ok((STATUS_SUCCESS, length_prefixed(body)))
            }
            FILE_FS_ATTRIBUTE_INFORMATION => {
                let fs_name: Vec<u8> = "NTFS".encode_utf16().flat_map(u16::to_le_bytes).collect();
                let mut body = Vec::with_capacity(12 + fs_name.len());
                body.extend_from_slice(&VOLUME_FS_ATTRIBUTES.to_le_bytes());
                body.extend_from_slice(&255u32.to_le_bytes()); // MaximumComponentNameLength
                body.extend_from_slice(&u32::try_from(fs_name.len()).unwrap_or(0).to_le_bytes());
                body.extend_from_slice(&fs_name);
                Ok((STATUS_SUCCESS, length_prefixed(body)))
            }
            FILE_FS_FULL_SIZE_INFORMATION => {
                let mut body = Vec::with_capacity(32);
                body.extend_from_slice(&VOLUME_TOTAL_UNITS.to_le_bytes());
                body.extend_from_slice(&VOLUME_AVAILABLE_UNITS.to_le_bytes());
                body.extend_from_slice(&VOLUME_AVAILABLE_UNITS.to_le_bytes());
                body.extend_from_slice(&VOLUME_SECTORS_PER_UNIT.to_le_bytes());
                body.extend_from_slice(&VOLUME_BYTES_PER_SECTOR.to_le_bytes());
                Ok((STATUS_SUCCESS, length_prefixed(body)))
            }
            _ => Ok((STATUS_NOT_SUPPORTED, Vec::new())),
        }
    }

    /// Lists a directory the server names. The pattern is the last part of the
    /// path, and the directory it names is resolved like any other: a link that
    /// leads out of the folder is refused, not listed.
    fn query_directory(
        &mut self,
        root: &Path,
        file: u32,
        p: &mut Packet<'_>,
    ) -> io::Result<(u32, Vec<u8>)> {
        let _class = p.le32()?;
        let initial = p.u8()?;
        let length = usize::try_from(p.le32()?).map_err(|_| invalid("RDPDR path too long"))?;
        // The rest of the fixed part is padding the protocol defines.
        p.take(23)?;
        let path = utf16(p.take(length)?)?;
        let Some(open) = self.open.get_mut(&file) else {
            return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
        };
        if initial != 0 {
            let (directory, pattern) = split_pattern(&path);
            let directory = match resolve(root, &directory) {
                Ok(path) => path,
                Err(status) => return Ok((status, Vec::new())),
            };
            if !directory.is_dir() {
                return Ok((STATUS_NOT_A_DIRECTORY, Vec::new()));
            }
            let dir_iter = match fs::read_dir(&directory) {
                Ok(iter) => iter,
                Err(error) => return Ok((status_of(&error), Vec::new())),
            };
            let mut entries = Vec::new();
            for entry in dir_iter {
                let Ok(entry) = entry else { continue };
                let name = entry.file_name().to_string_lossy().into_owned();
                if device_name(&name) || !matches_pattern(&pattern, &name) {
                    continue;
                }
                // Filter out symlinks/junctions that resolve outside the mapped root
                // or dangle so the listing never leaks external entries.
                let Ok(canonical) = entry.path().canonicalize() else {
                    continue;
                };
                if !canonical.starts_with(root) {
                    continue;
                }
                let Ok(meta) = fs::metadata(&canonical) else {
                    continue;
                };
                let (created, accessed, modified) = metadata_times(&meta);
                entries.push(Listed {
                    name,
                    directory: meta.is_dir(),
                    size: meta.len(),
                    attributes: file_attributes(&meta),
                    created,
                    accessed,
                    modified,
                });
            }
            open.listing = Some((entries, 0));
        }
        let Some((entries, at)) = open.listing.as_mut() else {
            return Ok((STATUS_NO_MORE_FILES, Vec::new()));
        };
        let mut data = Vec::new();
        let mut previous = None;
        while *at < entries.len() {
            let entry = &entries[*at];
            match push_entry(&mut data, previous, entry) {
                Some(begin) => {
                    previous = Some(begin);
                    *at += 1;
                }
                None => break,
            }
        }
        if *at < entries.len() {
            // More entries than one answer carries: say the buffer overflowed and
            // keep the position, so the next query continues where this one ended.
            return Ok((STATUS_BUFFER_OVERFLOW, data));
        }
        open.listing = None;
        Ok((STATUS_SUCCESS, data))
    }

    /// Updates metadata, timestamps, size, disposition or path of one open handle
    /// inside the mapped folder.
    fn set_information(
        &mut self,
        root: &Path,
        file: u32,
        p: &mut Packet<'_>,
    ) -> io::Result<(u32, Vec<u8>)> {
        let class = p.le32()?;
        let length = usize::try_from(p.le32()?).map_err(|_| invalid("RDPDR set info too long"))?;
        p.take(24)?;
        let raw = p.take(length)?;
        let Some(open) = self.open.get_mut(&file) else {
            return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
        };
        let status = match class {
            FILE_BASIC_INFORMATION => {
                if raw.len() < 36 {
                    return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
                }
                let mut info = Packet(raw);
                let _creation = u64::from_le_bytes(info.take(8)?.try_into().unwrap());
                let last_access = u64::from_le_bytes(info.take(8)?.try_into().unwrap());
                let last_write = u64::from_le_bytes(info.take(8)?.try_into().unwrap());
                let _change = u64::from_le_bytes(info.take(8)?.try_into().unwrap());
                let _attrs = info.le32()?;
                let mut times = fs::FileTimes::new();
                let mut changed = false;
                if let Some(accessed) = filetime_to_system_time(last_access) {
                    times = times.set_accessed(accessed);
                    changed = true;
                }
                if let Some(modified) = filetime_to_system_time(last_write) {
                    times = times.set_modified(modified);
                    changed = true;
                }
                if changed {
                    match open.handle.set_times(times) {
                        Ok(()) => STATUS_SUCCESS,
                        Err(error) => status_of(&error),
                    }
                } else {
                    STATUS_SUCCESS
                }
            }
            FILE_RENAME_INFORMATION => {
                let mut info = Packet(raw);
                let replace_if_exists = info.u8()?;
                let _root_directory = info.u8()?;
                let name_length =
                    usize::try_from(info.le32()?).map_err(|_| invalid("RDPDR name too long"))?;
                let name = utf16(info.take(name_length)?)?;
                if open.path == root {
                    return Ok((STATUS_ACCESS_DENIED, Vec::new()));
                }
                let target = match resolve(root, &name) {
                    Ok(path) => path,
                    Err(status) => return Ok((status, Vec::new())),
                };
                if target == root {
                    return Ok((STATUS_ACCESS_DENIED, Vec::new()));
                }
                if replace_if_exists == 0 && target != open.path && target.exists() {
                    return Ok((STATUS_OBJECT_NAME_COLLISION, Vec::new()));
                }
                match fs::rename(&open.path, &target) {
                    Ok(()) => {
                        open.path = target;
                        STATUS_SUCCESS
                    }
                    Err(error) => status_of(&error),
                }
            }
            FILE_DISPOSITION_INFORMATION => {
                // Per [MS-RDPEFS] 2.2.3.3.9, an empty buffer marks the file for deletion;
                // a non-empty buffer carries a BOOLEAN DeletePending byte.
                let delete = raw.first().is_none_or(|flag| *flag != 0);
                if delete && open.path == root {
                    return Ok((STATUS_ACCESS_DENIED, Vec::new()));
                }
                open.delete_on_close = delete;
                STATUS_SUCCESS
            }
            FILE_ALLOCATION_INFORMATION => {
                if raw.len() < 8 || open.directory {
                    return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
                }
                let size = i64::from_le_bytes(raw[..8].try_into().unwrap());
                if size < 0 {
                    return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
                }
                let target_size = size as u64;
                let current = match open.handle.metadata() {
                    Ok(meta) => meta.len(),
                    Err(error) => return Ok((status_of(&error), Vec::new())),
                };
                if target_size < current {
                    match open.handle.set_len(target_size) {
                        Ok(()) => STATUS_SUCCESS,
                        Err(error) => status_of(&error),
                    }
                } else {
                    STATUS_SUCCESS
                }
            }
            FILE_END_OF_FILE_INFORMATION => {
                if raw.len() < 8 || open.directory {
                    return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
                }
                let size = i64::from_le_bytes(raw[..8].try_into().unwrap());
                if size < 0 {
                    return Ok((STATUS_INVALID_PARAMETER, Vec::new()));
                }
                match open.handle.set_len(size as u64) {
                    Ok(()) => STATUS_SUCCESS,
                    Err(error) => status_of(&error),
                }
            }
            _ => return Ok((STATUS_NOT_SUPPORTED, Vec::new())),
        };
        if status == STATUS_SUCCESS {
            Ok((
                STATUS_SUCCESS,
                u32::try_from(length).unwrap_or(0).to_le_bytes().to_vec(),
            ))
        } else {
            Ok((status, Vec::new()))
        }
    }

    fn send(
        &self,
        ch: &Channels,
        out: &mut impl Write,
        channel: u16,
        kind: u16,
        parts: &[&[u8]],
    ) -> io::Result<()> {
        let mut message = Vec::new();
        message.extend_from_slice(&0x4472u16.to_le_bytes());
        message.extend_from_slice(&kind.to_le_bytes());
        for part in parts {
            message.extend_from_slice(part);
        }
        ch.send(out, channel, &message)
    }

    /// Ends the channel: every handle is closed, and a file opened to be deleted on
    /// close goes now rather than staying behind.
    pub(super) fn close(&mut self, _ch: &Channels, _out: &mut impl Write) -> io::Result<()> {
        let root = self.folder.clone();
        for (_, open) in self.open.drain() {
            delete_if_allowed(root.as_deref(), open);
        }
        Ok(())
    }
}

/// Closes `open` and removes its path if marked `delete_on_close`, never touching the
/// mapped root itself or following a symlink outside it.
fn delete_if_allowed(root: Option<&Path>, open: Open) {
    let Open {
        handle,
        path,
        delete_on_close,
        ..
    } = open;
    drop(handle);
    if !delete_on_close {
        return;
    }
    let Some(root) = root else { return };
    if path == root || !path.starts_with(root) {
        return;
    }
    let is_dir = path
        .symlink_metadata()
        .map(|meta| meta.is_dir())
        .unwrap_or(false);
    let _ = if is_dir {
        fs::remove_dir_all(&path)
    } else {
        fs::remove_file(&path)
    };
}

/// The MCS data inside one TPKT frame.
fn mcs_payload(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 11 || bytes[0] != 3 {
        return None;
    }
    let total = usize::from(u16::from_be_bytes([bytes[2], bytes[3]]));
    if total < 11 || total > bytes.len() {
        return None;
    }
    let mcs = &bytes[7..total];
    if mcs.first() != Some(&0x64) || mcs.get(5) != Some(&0x70) {
        return None;
    }
    let mut index = 6usize;
    let mut length = usize::from(*mcs.get(index)?);
    index += 1;
    if length & 0x80 != 0 {
        length = ((length & 0x7f) << 8) | usize::from(*mcs.get(index)?);
        index += 1;
    }
    mcs.get(index..index + length)
}

/// One canned IRP for the test hook below.
pub(crate) struct ProbeRequest<'a> {
    pub major: u32,
    pub minor: u32,
    pub on_file: bool,
    pub body: &'a [u8],
}

/// Test hook: runs the drive channel over canned IRPs, in order, and returns the
/// NTSTATUS each was answered with. This is the code a session runs, not a copy.
pub(crate) fn probe_requests(folder: &std::path::Path, requests: &[ProbeRequest<'_>]) -> Vec<u32> {
    probe_replies(folder, requests)
        .into_iter()
        .map(|(status, _)| status)
        .collect()
}

/// The same run, with the data each answer carried: a listing's entries and a
/// create's file id are what a test has to look at.
pub(crate) fn probe_replies(
    folder: &std::path::Path,
    requests: &[ProbeRequest<'_>],
) -> Vec<(u32, Vec<u8>)> {
    let emit: super::Emit = std::sync::Arc::new(|_event| {});
    let mut drive = Drive::new(Some(folder.to_path_buf()), emit);
    let channels = Channels {
        dynamic: None,
        user: 1005,
        global: 1003,
        clipboard: None,
        drive: Some(1006),
    };
    let mut out = Vec::new();
    let mut file = 0u32;
    let mut statuses = Vec::new();
    for request in requests {
        let mut message = vec![0x72, 0x44, 0, 0];
        message.extend_from_slice(&0x4952u16.to_le_bytes()); // PAKID_CORE_DEVICE_IOREQUEST
        message.extend_from_slice(&DEVICE_ID.to_le_bytes());
        message.extend_from_slice(&file.to_le_bytes());
        message.extend_from_slice(&1u32.to_le_bytes()); // completion id
        message.extend_from_slice(&request.major.to_le_bytes());
        message.extend_from_slice(&request.minor.to_le_bytes());
        message.extend_from_slice(request.body);
        out.clear();
        let _ = drive.on_data(&channels, &mut out, &message);
        // The answer is wrapped in TPKT, X.224 and MCS; its body is the RDPDR
        // DEVICE_IOCOMPLETION: component, kind, device, completion, status, data.
        let answer = mcs_payload(&out).unwrap_or(&[]);
        let status = if answer.len() >= 16 {
            u32::from_le_bytes([answer[12], answer[13], answer[14], answer[15]])
        } else {
            u32::MAX
        };
        let data = answer.get(16..).unwrap_or(&[]);
        // Only a create answers with a file id; a listing's first bytes are an
        // entry, and reading an id out of them would send the next query to a
        // handle that does not exist.
        if request.major == IRP_MJ_CREATE && data.len() >= 5 {
            file = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        }
        statuses.push((status, data.to_vec()));
        let _ = request.on_file;
    }
    // Releasing the device closes what is still open, which is also what deletes a
    // file that was opened to be deleted on close.
    let _ = drive.close(&channels, &mut out);
    statuses
}

/// Opens a file the way the disposition and access mask ask:
/// 0 supersedes, 1 opens an existing one, 2 creates a new one and refuses an
/// existing name, 3 opens or creates, 4 overwrites, 5 overwrites or creates.
fn open_file(path: &Path, desired_access: u32, disposition: u32) -> io::Result<(File, u8)> {
    // MS-SMB2 CREATE_DISPOSITION, which RDPDR shares:
    // 0 supersede, 1 open, 2 create, 3 open-if, 4 overwrite, 5 overwrite-if.
    match disposition {
        0 => {
            let existed = path.exists();
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(path)?;
            Ok((
                file,
                if existed {
                    FILE_SUPERSEDED
                } else {
                    FILE_CREATED
                },
            ))
        }
        1 => {
            let wants_write = desired_access & EXPLICIT_WRITE_ACCESS != 0;
            let max_allowed = desired_access & MAXIMUM_ALLOWED != 0;
            let file = if wants_write {
                OpenOptions::new().read(true).write(true).open(path)?
            } else if max_allowed {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .or_else(|_| OpenOptions::new().read(true).open(path))?
            } else {
                OpenOptions::new().read(true).open(path)?
            };
            Ok((file, FILE_OPENED))
        }
        2 => {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(path)?;
            Ok((file, FILE_CREATED))
        }
        3 => {
            let existed = path.exists();
            let wants_write = desired_access & EXPLICIT_WRITE_ACCESS != 0;
            let file = if existed && !wants_write {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(path)
                    .or_else(|_| OpenOptions::new().read(true).open(path))?
            } else {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(path)?
            };
            Ok((file, if existed { FILE_OPENED } else { FILE_CREATED }))
        }
        4 => {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .truncate(true)
                .open(path)?;
            Ok((file, FILE_OVERWRITTEN))
        }
        5 => {
            let existed = path.exists();
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(path)?;
            Ok((
                file,
                if existed {
                    FILE_OVERWRITTEN
                } else {
                    FILE_CREATED
                },
            ))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported RDPDR disposition",
        )),
    }
}

/// Opens a directory, creating it when the disposition says create (2) or
/// open-if (3); create refuses a name that already exists. A directory needs a
/// flag on Windows that a plain open never passes.
fn open_directory(path: &Path, disposition: u32) -> io::Result<(File, u8)> {
    let existed = path.exists();
    if disposition == 2 && existed {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "the directory already exists",
        ));
    }
    let created = if matches!(disposition, 2 | 3) && !existed {
        fs::create_dir(path)?;
        true
    } else {
        false
    };
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0200_0000); // FILE_FLAG_BACKUP_SEMANTICS
    }
    let file = options.open(path)?;
    Ok((file, if created { FILE_CREATED } else { FILE_OPENED }))
}

/// Splits a device path into the directory and the last name part, which is a
/// pattern in a listing request.
fn split_pattern(path: &str) -> (String, String) {
    let normalized = path.replace('/', "\\");
    match normalized.rfind('\\') {
        Some(index) => (
            normalized[..index].to_owned(),
            normalized[index + 1..].to_owned(),
        ),
        None => (normalized, "*".to_owned()),
    }
}

/// Matches the name patterns an RDP client sends: `*`, `*.*` and an exact name.
/// Anything more elaborate is left out rather than guessed at.
fn matches_pattern(pattern: &str, name: &str) -> bool {
    if pattern.is_empty() || pattern == "*" || pattern == "*.*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return name.starts_with(prefix);
    }
    pattern.eq_ignore_ascii_case(name)
}

/// Appends one FILE_BOTH_DIR_INFORMATION entry, linking it to the one before.
/// Returns the offset of the new entry, or `None` when the response is full.
fn push_entry(data: &mut Vec<u8>, previous: Option<usize>, item: &Listed) -> Option<usize> {
    let units: Vec<u16> = item.name.encode_utf16().collect();
    // A listing that would not fit this page ends here; the caller reports the
    // overflow and continues on the next query.
    if data.len() + 94 + units.len() * 2 > LISTING_BUDGET {
        return None;
    }
    let begin = data.len();
    if let Some(previous) = previous {
        let offset = u32::try_from(begin - previous).unwrap_or(0);
        data[previous..previous + 4].copy_from_slice(&offset.to_le_bytes());
    }
    data.resize(begin + 94 + units.len() * 2, 0);
    let entry = &mut data[begin..];
    entry[0..4].copy_from_slice(&0u32.to_le_bytes()); // NextEntryOffset, set later
    entry[4..8].copy_from_slice(&0u32.to_le_bytes()); // FileIndex
    entry[8..16].copy_from_slice(&item.created.to_le_bytes()); // CreationTime
    entry[16..24].copy_from_slice(&item.accessed.to_le_bytes()); // LastAccessTime
    entry[24..32].copy_from_slice(&item.modified.to_le_bytes()); // LastWriteTime
    entry[32..40].copy_from_slice(&item.modified.to_le_bytes()); // ChangeTime
    let end_of_file = if item.directory { 0 } else { item.size };
    entry[40..48].copy_from_slice(&end_of_file.to_le_bytes());
    entry[48..56].copy_from_slice(&end_of_file.to_le_bytes());
    entry[56..60].copy_from_slice(&item.attributes.to_le_bytes());
    let bytes = u32::try_from(units.len() * 2).unwrap_or(0);
    entry[60..64].copy_from_slice(&bytes.to_le_bytes());
    entry[64..68].copy_from_slice(&0u32.to_le_bytes()); // EaSize
    entry[68] = 0; // ShortNameLength
    entry[69] = 0; // Reserved
    for (slot, unit) in entry[94..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(units.iter())
    {
        slot.copy_from_slice(&unit.to_le_bytes());
    }
    Some(begin)
}

fn length_prefixed(body: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&u32::try_from(body.len()).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn file_attributes(meta: &fs::Metadata) -> u32 {
    if meta.is_dir() {
        FILE_ATTRIBUTE_DIRECTORY
    } else if meta.permissions().readonly() {
        FILE_ATTRIBUTE_READONLY
    } else {
        FILE_ATTRIBUTE_NORMAL
    }
}

fn allocation_size(meta: &fs::Metadata) -> u64 {
    if meta.is_dir() {
        0
    } else {
        meta.len()
            .div_ceil(VOLUME_UNIT_BYTES)
            .saturating_mul(VOLUME_UNIT_BYTES)
    }
}

fn metadata_times(meta: &fs::Metadata) -> (u64, u64, u64) {
    let modified = meta.modified().map(system_time_to_filetime).unwrap_or(0);
    let created = meta
        .created()
        .map(system_time_to_filetime)
        .unwrap_or(modified);
    let accessed = meta
        .accessed()
        .map(system_time_to_filetime)
        .unwrap_or(modified);
    (created, accessed, modified)
}

fn system_time_to_filetime(time: SystemTime) -> u64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => dur
            .as_secs()
            .saturating_add(SECONDS_1601_TO_1970)
            .saturating_mul(WINDOWS_TICKS_PER_SECOND)
            .saturating_add(u64::from(dur.subsec_nanos() / 100)),
        Err(err) => {
            let before = err.duration();
            let secs = SECONDS_1601_TO_1970.saturating_sub(before.as_secs());
            secs.saturating_mul(WINDOWS_TICKS_PER_SECOND)
                .saturating_sub(u64::from(before.subsec_nanos() / 100))
        }
    }
}

fn filetime_to_system_time(ft: u64) -> Option<SystemTime> {
    // Per [MS-FSCC] 2.4.7, 0 or negative (-1/-2) means "leave unchanged".
    if (ft as i64) <= 0 {
        return None;
    }
    let secs = ft / WINDOWS_TICKS_PER_SECOND;
    let nanos = ((ft % WINDOWS_TICKS_PER_SECOND) * 100) as u32;
    if secs >= SECONDS_1601_TO_1970 {
        UNIX_EPOCH.checked_add(Duration::new(secs - SECONDS_1601_TO_1970, nanos))
    } else {
        let diff = SECONDS_1601_TO_1970 - secs;
        UNIX_EPOCH
            .checked_sub(Duration::new(diff, 0))
            .and_then(|t| t.checked_add(Duration::new(0, nanos)))
    }
}

/// Test hook: runs the drive channel's device exchange with a server that replies
/// with `result` (0 accepts the device), and returns the events it reported.
pub(crate) fn probe_drive_reply(folder: &str, result: u32) -> Vec<Event> {
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&events);
    let emit: super::Emit = std::sync::Arc::new(move |event| {
        if let Ok(mut slot) = sink.lock() {
            slot.push(event);
        }
    });
    let mut drive = Drive::new(Some(std::path::PathBuf::from(folder)), emit);
    let channels = Channels {
        dynamic: None,
        user: 1005,
        global: 1003,
        clipboard: None,
        drive: Some(1006),
    };
    let mut out = Vec::new();
    // SERVER_ANNOUNCE: component, packet id, kind, version, client id.
    let mut announce = vec![0x72, 0x44, 0, 0];
    announce.extend_from_slice(&PAKID_CORE_SERVER_ANNOUNCE.to_le_bytes());
    announce.extend_from_slice(&1u16.to_le_bytes());
    announce.extend_from_slice(&2u32.to_le_bytes());
    let _ = drive.on_data(&channels, &mut out, &announce);
    // DEVICE_REPLY: component, packet id, kind, device id, result.
    let mut reply = vec![0x72, 0x44, 0, 0];
    reply.extend_from_slice(&PAKID_CORE_DEVICE_REPLY.to_le_bytes());
    reply.extend_from_slice(&DEVICE_ID.to_le_bytes());
    reply.extend_from_slice(&result.to_le_bytes());
    let _ = drive.on_data(&channels, &mut out, &reply);
    events.lock().map(|slot| slot.clone()).unwrap_or_default()
}

fn folders(folder: &Path) -> Result<(), DriveProblem> {
    if !folder.is_absolute() {
        return Err(DriveProblem::NotAbsolute);
    }
    let listing = fs::read_dir(folder).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => DriveProblem::Missing,
        io::ErrorKind::PermissionDenied => DriveProblem::NoAccess,
        _ => DriveProblem::Other(-1),
    })?;
    drop(listing);
    Ok(())
}

/// Resolves a device path inside the mapped folder. "..", absolute names and any
/// name that canonicalises outside the folder are refused.
fn resolve(root: &Path, device: &str) -> Result<PathBuf, u32> {
    let relative = device.replace('\\', "/");
    let mut target = PathBuf::from(root);
    for part in relative.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if Path::new(part)
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
            || part.contains(':')
            || device_name(part)
        {
            return Err(STATUS_ACCESS_DENIED);
        }
        target.push(part);
    }
    match target.canonicalize() {
        Ok(resolved) if resolved.starts_with(root) => Ok(resolved),
        Ok(_) => Err(STATUS_ACCESS_DENIED),
        // A name that does not exist yet can still be created: the parent is what
        // has to be inside the folder, and it is canonicalised so a link cannot
        // stand in for it. Refuse a dangling symlink at the candidate path itself
        // so creating through it can never escape outside the mapped folder.
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = target.parent().ok_or(STATUS_ACCESS_DENIED)?;
            let name = target.file_name().ok_or(STATUS_ACCESS_DENIED)?;
            let parent = parent.canonicalize().map_err(|error| status_of(&error))?;
            if !parent.starts_with(root) {
                return Err(STATUS_ACCESS_DENIED);
            }
            let candidate = parent.join(name);
            if candidate.symlink_metadata().is_ok() {
                return Err(STATUS_ACCESS_DENIED);
            }
            Ok(candidate)
        }
        Err(error) => Err(status_of(&error)),
    }
}

/// Whether a name names a DOS device rather than a file: Windows resolves these
/// before the directory, so a mapped folder must never pass one through.
fn device_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn status_of(error: &io::Error) -> u32 {
    match error.kind() {
        io::ErrorKind::NotFound => STATUS_OBJECT_NAME_NOT_FOUND,
        io::ErrorKind::AlreadyExists => STATUS_OBJECT_NAME_COLLISION,
        _ => STATUS_ACCESS_DENIED,
    }
}

fn utf16(bytes: &[u8]) -> io::Result<String> {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes([pair[0], pair[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16(&units).map_err(|_| invalid("RDPDR path is not valid UTF-16"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        let folder = std::env::temp_dir().join("shellune-rdpdr-resolve");
        let _ = std::fs::create_dir_all(folder.join("sub"));
        std::fs::write(folder.join("sub").join("file.txt"), b"x").unwrap();
        folder.canonicalize().unwrap()
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_device_path_stays_inside_the_mapped_folder() {
        let root = root();
        assert_eq!(
            resolve(&root, "sub\\file.txt").unwrap(),
            root.join("sub").join("file.txt")
        );
        // A leading separator is a path inside the device, not the host root.
        assert_eq!(
            resolve(&root, "\\sub\\file.txt").unwrap(),
            root.join("sub").join("file.txt")
        );
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn escaping_the_folder_is_refused() {
        let root = root();
        assert_eq!(resolve(&root, "..\\outside.txt"), Err(STATUS_ACCESS_DENIED));
        assert_eq!(resolve(&root, "sub\\..\\..\\x"), Err(STATUS_ACCESS_DENIED));
        // A DOS drive prefix is not a name inside the folder.
        assert_eq!(resolve(&root, "C:\\windows"), Err(STATUS_ACCESS_DENIED));
    }
}
