//! The snapshot archive ([ADR 0063]): a zip with the stored method, written while it is sent, into the body channel
//! of [`super::channel`].
//!
//! - For each file: a local header, the bytes, and a data descriptor. The sizes are known from the manifest, but the
//!   CRC-32 only after the bytes, and reading each file twice would double the disk reads; so the local header has
//!   flag bit 3, and the descriptor carries the CRC-32 and the sizes. Then the central directory, then (when needed)
//!   the Zip64 end records, then the end of central directory record.
//! - **Zip64 per entry.** An entry is Zip64 when its size or the offset of its local header reaches `0xFFFFFFFF`: its
//!   local header has a Zip64 extra field, its descriptor has 8-byte sizes, and its central header has `0xFFFFFFFF` in
//!   both sizes and the offset, with all three values in a Zip64 extra field. Every other entry has no Zip64 field
//!   anywhere, so every reader agrees on the length of each descriptor.
//! - **Zip64 at the end** when there are 65 535 entries or more, or the central directory's offset or size reaches
//!   `0xFFFFFFFF`: the Zip64 end of central directory record and its locator, and `0xFFFF`/`0xFFFFFFFF` in the
//!   fields of the classic record that do not fit.
//! - Names are the snapshot paths, flagged UTF-8 (bit 11). Times: the DOS time holds the `mtime` in UTC, to 2 s,
//!   clamped to 1980 to 2107; an extended timestamp field (`UT`, 0x5455) holds the exact second when it fits a signed
//!   32-bit Unix time, and readers that know it (Info-ZIP, 7-Zip, libarchive, the `zip` crate) use it. Entries are
//!   regular files with mode `0644`, made by Unix.
//! - Memory: the CRC-32 and the offset of each entry (12 bytes), for the central directory at the end, next to the
//!   manifest itself; and one chunk of output.
//!
//! **Why not `async_zip`** (which [ADR 0063] names): async_zip 0.0.19 writes an entry of a size that it does not know
//! up front only in streaming mode, and in its Zip64 mode it gives every streamed entry a Zip64 local header but a
//! data descriptor with 4-byte sizes, where the zip spec (4.3.9) asks for 8-byte ones. Info-ZIP's `unzip` 6.0 (the
//! `unzip` of most Linux systems) then computes overlapping entries and refuses the whole archive as a possible zip
//! bomb. Its classic mode cannot write 65 535 entries or 4 GiB. It also has no public way to add the extended
//! timestamp field. A stored zip is a small format, so the server writes it itself, as above.
//!
//! [ADR 0063]: ../../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md

use std::{sync::Arc, time::Duration};

use anyhow::Context as _;
use axum::body::Body;
use bytes::{BufMut, Bytes, BytesMut};
use time::{OffsetDateTime, UtcOffset};
use tokio::io::AsyncReadExt as _;
use uuid::Uuid;

use super::{BodySender, CHUNK_SIZE, DownloadSlot, ProduceError, channel, finish};
use crate::storage::BlobStore;

/// One file of an archive: a manifest entry with its blob.
#[derive(Debug, Clone)]
pub struct ArchiveFile {
    pub path: String,
    pub blob_id: Uuid,
    pub storage_key: Uuid,
    pub size: u64,
    pub mtime: OffsetDateTime,
}

/// The body of an archive download, produced in its own task ([`channel`]). `slot` is held until the body ends or is
/// dropped. `snapshot_id` names the download in the log.
pub fn archive_body(
    stall: Duration,
    store: Arc<dyn BlobStore>,
    files: Vec<ArchiveFile>,
    slot: DownloadSlot,
    snapshot_id: Uuid,
) -> Body {
    let (mut sender, body) = channel(stall, Some(slot), None);
    tokio::spawn(async move {
        let result = write_zip(store.as_ref(), &files, &mut sender, CLASSIC).await;
        finish(sender, result, "archive", snapshot_id);
    });
    body
}

/// Where the zip goes: the body channel, or a buffer in the tests.
pub(super) trait Sink {
    async fn put(&mut self, bytes: Bytes) -> Result<(), ProduceError>;
}

impl Sink for BodySender {
    async fn put(&mut self, bytes: Bytes) -> Result<(), ProduceError> {
        Ok(self.send(bytes).await?)
    }
}

#[cfg(test)]
impl Sink for Vec<u8> {
    async fn put(&mut self, bytes: Bytes) -> Result<(), ProduceError> {
        self.extend_from_slice(&bytes);
        Ok(())
    }
}

/// The largest values of the classic format. The largest value of each field is reserved: it means "see the Zip64
/// record". The tests lower them to reach the Zip64 paths with small files.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// Sizes and offsets from this value on are Zip64.
    pub(super) max: u64,
    /// This many entries or more make the end Zip64.
    pub(super) max_entries: usize,
}

pub(super) const CLASSIC: Limits = Limits {
    max: 0xFFFF_FFFF,
    max_entries: 0xFFFF,
};

const LOCAL_HEADER_SIGNATURE: u32 = 0x0403_4b50;
const DATA_DESCRIPTOR_SIGNATURE: u32 = 0x0807_4b50;
const CENTRAL_HEADER_SIGNATURE: u32 = 0x0201_4b50;
const ZIP64_END_SIGNATURE: u32 = 0x0606_4b50;
const ZIP64_LOCATOR_SIGNATURE: u32 = 0x0706_4b50;
const END_SIGNATURE: u32 = 0x0605_4b50;

const ZIP64_EXTRA_ID: u16 = 0x0001;
const EXTENDED_TIMESTAMP_ID: u16 = 0x5455;

/// Bit 3: the CRC-32 and the sizes are in the data descriptor. Bit 11: the name is UTF-8.
const FLAGS: u16 = 0x0008 | 0x0800;
/// Version 2.0: data descriptors. 4.5: Zip64.
const VERSION_NEEDED: u16 = 20;
const VERSION_NEEDED_ZIP64: u16 = 45;
/// Made by Unix (3), spec version 4.5: the mode in the external attributes is a Unix mode.
const VERSION_MADE_BY: u16 = (3 << 8) | 45;
/// A regular file, `rw-r--r--`.
const ENTRY_MODE: u32 = 0o100644;

fn version_needed(zip64: bool) -> u16 {
    if zip64 {
        VERSION_NEEDED_ZIP64
    } else {
        VERSION_NEEDED
    }
}

/// The DOS time and date of `mtime` in UTC, clamped to the DOS range (1980 to 2107).
fn dos_time(mtime: OffsetDateTime) -> (u16, u16) {
    let utc = mtime.to_offset(UtcOffset::UTC);
    let (year, month, day, hour, minute, second) = if utc.year() < 1980 {
        (1980, 1, 1, 0, 0, 0)
    } else if utc.year() > 2107 {
        (2107, 12, 31, 23, 59, 58)
    } else {
        (
            utc.year() as u16,
            u16::from(u8::from(utc.month())),
            u16::from(utc.day()),
            u16::from(utc.hour()),
            u16::from(utc.minute()),
            u16::from(utc.second()),
        )
    };
    let time = (hour << 11) | (minute << 5) | (second / 2);
    let date = ((year - 1980) << 9) | (month << 5) | day;
    (time, date)
}

/// The extended timestamp field with the modification time, when it fits a signed 32-bit Unix time. The same bytes
/// are valid in the local and the central header: the flags (bit 0: the modification time), then the time.
fn put_extended_timestamp(out: &mut Vec<u8>, mtime: OffsetDateTime) {
    if let Ok(seconds) = i32::try_from(mtime.unix_timestamp()) {
        out.put_u16_le(EXTENDED_TIMESTAMP_ID);
        out.put_u16_le(5);
        out.put_u8(0x01);
        out.put_i32_le(seconds);
    }
}

/// The name of an entry as bytes; a manifest path has at most 1 024 bytes, so its length fits the header.
fn name_of(file: &ArchiveFile) -> Result<(&[u8], u16), anyhow::Error> {
    let name = file.path.as_bytes();
    let len = u16::try_from(name.len()).context("an archive path is longer than 65 535 bytes")?;
    Ok((name, len))
}

/// The length of an extra field block, which is at most a few dozen bytes here.
fn extra_len(extra: &[u8]) -> u16 {
    u16::try_from(extra.len()).expect("the extra fields are short")
}

/// `true` when the entry of `size` bytes at `offset` needs Zip64 fields.
fn is_zip64(size: u64, offset: u64, limits: Limits) -> bool {
    size >= limits.max || offset >= limits.max
}

fn local_header(file: &ArchiveFile, zip64: bool) -> Result<Vec<u8>, anyhow::Error> {
    let (name, name_len) = name_of(file)?;
    let mut extra = Vec::new();
    if zip64 {
        // Both sizes, 0: they are in the data descriptor (bit 3).
        extra.put_u16_le(ZIP64_EXTRA_ID);
        extra.put_u16_le(16);
        extra.put_u64_le(0);
        extra.put_u64_le(0);
    }
    put_extended_timestamp(&mut extra, file.mtime);
    let (time, date) = dos_time(file.mtime);
    let mut header = Vec::with_capacity(30 + name.len() + extra.len());
    header.put_u32_le(LOCAL_HEADER_SIGNATURE);
    header.put_u16_le(version_needed(zip64));
    header.put_u16_le(FLAGS);
    header.put_u16_le(0); // stored
    header.put_u16_le(time);
    header.put_u16_le(date);
    header.put_u32_le(0); // the CRC-32: in the data descriptor
    let size = if zip64 { u32::MAX } else { 0 };
    header.put_u32_le(size);
    header.put_u32_le(size);
    header.put_u16_le(name_len);
    header.put_u16_le(extra_len(&extra));
    header.put_slice(name);
    header.put_slice(&extra);
    Ok(header)
}

fn data_descriptor(crc: u32, size: u64, zip64: bool) -> Vec<u8> {
    let mut descriptor = Vec::with_capacity(24);
    descriptor.put_u32_le(DATA_DESCRIPTOR_SIGNATURE);
    descriptor.put_u32_le(crc);
    if zip64 {
        descriptor.put_u64_le(size);
        descriptor.put_u64_le(size);
    } else {
        // Below `Limits::max`, which is at most `u32::MAX`.
        let size = u32::try_from(size).unwrap_or(u32::MAX);
        descriptor.put_u32_le(size);
        descriptor.put_u32_le(size);
    }
    descriptor
}

fn central_header(
    file: &ArchiveFile,
    crc: u32,
    offset: u64,
    limits: Limits,
) -> Result<Vec<u8>, anyhow::Error> {
    let zip64 = is_zip64(file.size, offset, limits);
    let (name, name_len) = name_of(file)?;
    let mut extra = Vec::new();
    if zip64 {
        extra.put_u16_le(ZIP64_EXTRA_ID);
        extra.put_u16_le(24);
        extra.put_u64_le(file.size);
        extra.put_u64_le(file.size);
        extra.put_u64_le(offset);
    }
    put_extended_timestamp(&mut extra, file.mtime);
    let (time, date) = dos_time(file.mtime);
    let classic = |value: u64| {
        if zip64 {
            u32::MAX
        } else {
            u32::try_from(value).unwrap_or(u32::MAX)
        }
    };
    let mut header = Vec::with_capacity(46 + name.len() + extra.len());
    header.put_u32_le(CENTRAL_HEADER_SIGNATURE);
    header.put_u16_le(VERSION_MADE_BY);
    header.put_u16_le(version_needed(zip64));
    header.put_u16_le(FLAGS);
    header.put_u16_le(0); // stored
    header.put_u16_le(time);
    header.put_u16_le(date);
    header.put_u32_le(crc);
    header.put_u32_le(classic(file.size));
    header.put_u32_le(classic(file.size));
    header.put_u16_le(name_len);
    header.put_u16_le(extra_len(&extra));
    header.put_u16_le(0); // no comment
    header.put_u16_le(0); // disk 0
    header.put_u16_le(0); // internal attributes: binary
    header.put_u32_le(ENTRY_MODE << 16);
    header.put_u32_le(classic(offset));
    header.put_slice(name);
    header.put_slice(&extra);
    Ok(header)
}

fn end_records(
    entries: usize,
    cd_offset: u64,
    cd_size: u64,
    end_offset: u64,
    limits: Limits,
) -> Vec<u8> {
    let zip64 = entries >= limits.max_entries || cd_offset >= limits.max || cd_size >= limits.max;
    let entries = entries as u64;
    let mut end = Vec::with_capacity(56 + 20 + 22);
    if zip64 {
        end.put_u32_le(ZIP64_END_SIGNATURE);
        end.put_u64_le(44); // the size of the rest of the record
        end.put_u16_le(VERSION_MADE_BY);
        end.put_u16_le(VERSION_NEEDED_ZIP64);
        end.put_u32_le(0); // this disk
        end.put_u32_le(0); // the disk of the central directory
        end.put_u64_le(entries);
        end.put_u64_le(entries);
        end.put_u64_le(cd_size);
        end.put_u64_le(cd_offset);

        end.put_u32_le(ZIP64_LOCATOR_SIGNATURE);
        end.put_u32_le(0); // the disk of the Zip64 end record
        end.put_u64_le(end_offset);
        end.put_u32_le(1); // disks
    }
    let entries16 = if entries >= limits.max_entries as u64 {
        u16::MAX
    } else {
        u16::try_from(entries).unwrap_or(u16::MAX)
    };
    let classic = |value: u64| {
        if value >= limits.max {
            u32::MAX
        } else {
            u32::try_from(value).unwrap_or(u32::MAX)
        }
    };
    end.put_u32_le(END_SIGNATURE);
    end.put_u16_le(0); // this disk
    end.put_u16_le(0); // the disk of the central directory
    end.put_u16_le(entries16);
    end.put_u16_le(entries16);
    end.put_u32_le(classic(cd_size));
    end.put_u32_le(classic(cd_offset));
    end.put_u16_le(0); // no comment
    end
}

/// The output of the writer: whole chunks of [`CHUNK_SIZE`] to the sink, and its offset.
struct Out<'a, S: Sink> {
    sink: &'a mut S,
    buffer: BytesMut,
    offset: u64,
}

impl<'a, S: Sink> Out<'a, S> {
    fn new(sink: &'a mut S) -> Self {
        Self {
            sink,
            buffer: BytesMut::with_capacity(CHUNK_SIZE),
            offset: 0,
        }
    }

    async fn write(&mut self, mut bytes: &[u8]) -> Result<(), ProduceError> {
        self.offset += bytes.len() as u64;
        while !bytes.is_empty() {
            let take = (CHUNK_SIZE - self.buffer.len()).min(bytes.len());
            self.buffer.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.buffer.len() == CHUNK_SIZE {
                self.flush().await?;
            }
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), ProduceError> {
        if !self.buffer.is_empty() {
            let chunk = std::mem::replace(&mut self.buffer, BytesMut::with_capacity(CHUNK_SIZE));
            self.sink.put(chunk.freeze()).await?;
        }
        Ok(())
    }
}

/// Writes the zip of `files` into `sink`, reading each file from `store`. A file that is missing, or whose length is
/// not its `size`, fails it.
pub(super) async fn write_zip<S: Sink>(
    store: &dyn BlobStore,
    files: &[ArchiveFile],
    sink: &mut S,
    limits: Limits,
) -> Result<(), ProduceError> {
    let mut out = Out::new(sink);
    // The CRC-32 and the local header offset of each entry, for the central directory.
    let mut written: Vec<(u32, u64)> = Vec::with_capacity(files.len());
    let mut buffer = vec![0; CHUNK_SIZE];
    for file in files {
        let offset = out.offset;
        let zip64 = is_zip64(file.size, offset, limits);
        let mut blob = store
            .open_blob(file.storage_key, 0, Some(file.size))
            .await
            .with_context(|| format!("open the file of blob {}", file.blob_id))?;
        if blob.len != file.size {
            return Err(anyhow::anyhow!(
                "the file of blob {} has {} bytes, its row says {}",
                file.blob_id,
                blob.len,
                file.size
            )
            .into());
        }
        out.write(&local_header(file, zip64)?).await?;
        let mut crc = crc32fast::Hasher::new();
        let mut copied = 0u64;
        loop {
            let read = blob
                .reader
                .read(&mut buffer)
                .await
                .with_context(|| format!("read the file of blob {}", file.blob_id))?;
            if read == 0 {
                break;
            }
            crc.update(&buffer[..read]);
            out.write(&buffer[..read]).await?;
            copied += read as u64;
        }
        if copied != file.size {
            return Err(anyhow::anyhow!(
                "the file of blob {} ended after {copied} of {} bytes",
                file.blob_id,
                file.size
            )
            .into());
        }
        let crc = crc.finalize();
        out.write(&data_descriptor(crc, file.size, zip64)).await?;
        written.push((crc, offset));
    }

    let cd_offset = out.offset;
    for (file, &(crc, offset)) in files.iter().zip(&written) {
        out.write(&central_header(file, crc, offset, limits)?)
            .await?;
    }
    let cd_size = out.offset - cd_offset;
    let end = end_records(files.len(), cd_offset, cd_size, out.offset, limits);
    out.write(&end).await?;
    out.flush().await
}
