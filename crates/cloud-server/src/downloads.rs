//! The plumbing of the two downloads of [ADR 0063]: the body channel with its stall timeout, the archive slots, the
//! zip writer, `Range` parsing and the headers. The routes are in [`crate::api::downloads`].
//!
//! - **The body channel.** A download answers its head first; a spawned task then produces the body into a bounded
//!   channel ([`CHANNEL_CAPACITY`] chunks of up to [`CHUNK_SIZE`]) whose receiver is the response body. Each send
//!   waits at most [`crate::hardening::DOWNLOAD_STALL_TIMEOUT`]: a client that takes nothing for that long makes the
//!   producer stop ([ADR 0060] § Timeouts). A client that goes away drops the receiver, and the producer stops at its
//!   next send.
//! - **A body ends with an error unless the producer finished.** The producer marks the body complete
//!   ([`BodySender::finish`]) only after its last byte. A channel that closes without that mark (a stall, a missing
//!   or short blob file, a zip error, a panic) yields an error as the last frame, and hyper cuts the connection: the
//!   client sees a broken download, never a short file or zip that looks whole.
//! - **The archive** is a stored zip that the server writes itself, straight into the channel: see [`archive`], also
//!   for why it does not use `async_zip`.
//! - **Download slots.** At most [`ARCHIVES_PER_USER`] archive downloads and [`BLOBS_PER_USER`] blob downloads per
//!   user on this replica ([ADR 0053], [ADR 0066]). The slot lives in the producer's [`BodySender`], not in the
//!   response body, so it is free when the producer ends: its last byte, a failure, a client gone (its next send
//!   fails), or a stall timeout. A client that holds its connection and reads nothing cannot keep the slot past the
//!   stall timeout.
//!
//! Choices that the ADRs leave open:
//!
//! - A blob file whose length is not the row's size (shorter or longer) fails the download: a longer file holds other
//!   bytes than the ones that were hashed, too.
//!
//! [ADR 0053]: ../../../docs/decisions/0053-several-replicas-with-limits-per-replica.md
//! [ADR 0060]: ../../../docs/decisions/0060-save-storage-routes-limits-timeouts-and-error-codes.md
//! [ADR 0063]: ../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
//! [ADR 0066]: ../../../docs/decisions/0066-s1-security-review-decisions.md

use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, ready},
    time::Duration,
};

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, header},
};
use bytes::{Bytes, BytesMut};
use http_body::{Frame, SizeHint};
use thiserror::Error;
use time::{OffsetDateTime, UtcOffset};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::mpsc,
};
use uuid::Uuid;

use crate::storage::BlobReader;

mod archive;

pub use archive::{ArchiveFile, archive_body};

/// The most bytes in one body chunk.
pub const CHUNK_SIZE: usize = 64 * 1024;

/// The chunks that the body channel holds: with [`CHUNK_SIZE`], at most 256 KiB waits for a slow client.
pub const CHANNEL_CAPACITY: usize = 4;

/// Archive downloads that one user may run at once on one replica ([ADR 0063]).
///
/// [ADR 0063]: ../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
pub const ARCHIVES_PER_USER: usize = 2;

/// The `Retry-After` of a refused archive or blob download, in seconds.
pub const ARCHIVE_RETRY_AFTER_SECS: u64 = 5;

/// Blob downloads that one user may run at once on one replica ([ADR 0066] § Hardening): the stall timeout bounds one
/// slow download, this bounds how many.
///
/// [ADR 0066]: ../../../docs/decisions/0066-s1-security-review-decisions.md
pub const BLOBS_PER_USER: usize = 8;

/// The CSP of a download: a unique origin without scripts ([ADR 0063]).
///
/// [ADR 0063]: ../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
pub const DOWNLOAD_CSP: &str = "sandbox";

// ---------------------------------------------------------------------------------------------------------------------
// The body channel
// ---------------------------------------------------------------------------------------------------------------------

/// Why a send into the body channel failed.
#[derive(Debug, Error)]
pub enum SendError {
    /// The client took nothing for the stall timeout.
    #[error("the client took nothing for {0:?}")]
    Stalled(Duration),
    /// The response body was dropped: the client went away.
    #[error("the client went away")]
    Closed,
}

/// The producer's end of a download body ([`channel`]).
#[derive(Debug)]
pub struct BodySender {
    /// Free when the producer drops its sender. Before `tx`: fields drop in order, so the slot is free by the time
    /// the body sees its end.
    _slot: Option<DownloadSlot>,
    tx: mpsc::Sender<Bytes>,
    done: Arc<AtomicBool>,
    stall: Duration,
}

impl BodySender {
    /// Sends one chunk; waits at most the stall timeout for room in the channel.
    pub async fn send(&self, bytes: Bytes) -> Result<(), SendError> {
        match tokio::time::timeout(self.stall, self.tx.send(bytes)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(SendError::Closed),
            Err(_) => Err(SendError::Stalled(self.stall)),
        }
    }

    /// Marks the body complete and closes the channel: the body ends normally once the client has taken every chunk.
    /// A sender dropped without this makes the body end with an error.
    pub fn finish(self) {
        self.done.store(true, Ordering::Release);
    }
}

/// A download body: a bounded channel with a stall timeout of `stall` per send. The sender holds `slot` until the
/// producer drops it (or [`BodySender::finish`]es). `len` is the exact length of the body, when it is known (a blob); the body never yields more.
pub fn channel(
    stall: Duration,
    slot: Option<DownloadSlot>,
    len: Option<u64>,
) -> (BodySender, Body) {
    let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
    let done = Arc::new(AtomicBool::new(false));
    let sender = BodySender {
        _slot: slot,
        tx,
        done: done.clone(),
        stall,
    };
    let body = ChannelBody {
        rx,
        done,
        ended: false,
        remaining: len,
    };
    (sender, Body::new(body))
}

/// The receiving end of [`channel`], as an HTTP body.
struct ChannelBody {
    rx: mpsc::Receiver<Bytes>,
    done: Arc<AtomicBool>,
    ended: bool,
    remaining: Option<u64>,
}

impl ChannelBody {
    fn end(&mut self) {
        self.ended = true;
        self.rx.close();
    }
}

impl http_body::Body for ChannelBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        if this.ended {
            return Poll::Ready(None);
        }
        match ready!(this.rx.poll_recv(cx)) {
            Some(bytes) => {
                if let Some(remaining) = &mut this.remaining {
                    *remaining = remaining.saturating_sub(bytes.len() as u64);
                }
                Poll::Ready(Some(Ok(Frame::data(bytes))))
            }
            None => {
                this.end();
                if this.done.load(Ordering::Acquire) {
                    Poll::Ready(None)
                } else {
                    Poll::Ready(Some(Err(io::Error::other(
                        "the download stopped before its end",
                    ))))
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.ended
    }

    fn size_hint(&self) -> SizeHint {
        self.remaining
            .map_or_else(SizeHint::default, SizeHint::with_exact)
    }
}

/// Why a producer stopped before the end of its body.
#[derive(Debug, Error)]
pub enum ProduceError {
    #[error(transparent)]
    Client(#[from] SendError),
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

impl From<io::Error> for ProduceError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.into())
    }
}

/// Ends a producer: marks the body complete when `result` is a success, and logs why it failed otherwise. `what` and
/// `id` name the download in the log.
pub(crate) fn finish(
    sender: BodySender,
    result: Result<(), ProduceError>,
    what: &'static str,
    id: Uuid,
) {
    match result {
        Ok(()) => sender.finish(),
        Err(ProduceError::Client(SendError::Closed)) => {
            tracing::debug!(download = what, %id, "the client went away during a download");
        }
        Err(ProduceError::Client(error @ SendError::Stalled(_))) => {
            tracing::info!(download = what, %id, "a download stopped: {error}");
        }
        Err(ProduceError::Failed(error)) => {
            tracing::error!(
                download = what,
                %id,
                error = format!("{error:#}"),
                "a download failed; the response ends with an error"
            );
        }
    }
}

/// Sends `expected` bytes of `reader` in chunks of up to [`CHUNK_SIZE`]. Fewer bytes are an error.
async fn send_reader(
    reader: &mut (impl AsyncRead + Unpin + ?Sized),
    expected: u64,
    sender: &BodySender,
) -> Result<(), ProduceError> {
    let mut sent = 0u64;
    loop {
        let mut chunk = BytesMut::with_capacity(CHUNK_SIZE);
        let read = reader.read_buf(&mut chunk).await?;
        if read == 0 {
            break;
        }
        sent += read as u64;
        sender.send(chunk.freeze()).await?;
    }
    if sent != expected {
        return Err(anyhow::anyhow!("the file gave {sent} of {expected} bytes").into());
    }
    Ok(())
}

/// The body of a blob download: `len` bytes of `reader`, produced in its own task ([`channel`]), which holds `slot`
/// until it ends. `blob_id` names it in the log.
pub fn blob_body(
    stall: Duration,
    reader: BlobReader,
    len: u64,
    slot: DownloadSlot,
    blob_id: Uuid,
) -> Body {
    stream_body(stall, reader, len, Some(slot), "blob", blob_id)
}

/// A body of exactly `len` bytes of `reader`, produced in its own task through the channel with its stall timeout
/// ([`channel`]); the task holds `slot`, if any, until it ends. `what` and `id` name it in the log. A reader that
/// yields fewer or more bytes ends the body with an error.
pub fn stream_body(
    stall: Duration,
    mut reader: impl AsyncRead + Send + Unpin + 'static,
    len: u64,
    slot: Option<DownloadSlot>,
    what: &'static str,
    id: Uuid,
) -> Body {
    let (sender, body) = channel(stall, slot, Some(len));
    tokio::spawn(async move {
        let result = send_reader(&mut reader, len, &sender).await;
        finish(sender, result, what, id);
    });
    body
}

// ---------------------------------------------------------------------------------------------------------------------
// Archive slots
// ---------------------------------------------------------------------------------------------------------------------

/// The downloads of one kind that run on this replica, per user: the archives ([`ARCHIVES_PER_USER`], the
/// [`Default`]) or the blobs ([`DownloadSlots::blobs`]).
#[derive(Debug)]
pub struct DownloadSlots {
    per_user: usize,
    users: Arc<Mutex<HashMap<Uuid, usize>>>,
}

impl Default for DownloadSlots {
    fn default() -> Self {
        Self::new(ARCHIVES_PER_USER)
    }
}

impl DownloadSlots {
    /// At most `per_user` downloads per user.
    pub fn new(per_user: usize) -> Self {
        Self {
            per_user,
            users: Arc::default(),
        }
    }

    /// The blob download slots: [`BLOBS_PER_USER`] per user.
    pub fn blobs() -> Self {
        Self::new(BLOBS_PER_USER)
    }

    /// A slot for `user`, or `None` when the user has every slot.
    pub fn try_acquire(&self, user: Uuid) -> Option<DownloadSlot> {
        let mut users = self
            .users
            .lock()
            .expect("the download slot map is not poisoned");
        let count = users.entry(user).or_insert(0);
        if *count >= self.per_user {
            if *count == 0 {
                users.remove(&user);
            }
            return None;
        }
        *count += 1;
        Some(DownloadSlot {
            user,
            users: self.users.clone(),
        })
    }

    /// The slots that `user` holds.
    #[cfg(test)]
    pub(crate) fn held(&self, user: Uuid) -> usize {
        self.users.lock().unwrap().get(&user).copied().unwrap_or(0)
    }
}

/// One download of a user; free when dropped.
#[derive(Debug)]
pub struct DownloadSlot {
    user: Uuid,
    users: Arc<Mutex<HashMap<Uuid, usize>>>,
}

impl Drop for DownloadSlot {
    fn drop(&mut self) {
        let mut users = self
            .users
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = users.get_mut(&self.user) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                users.remove(&self.user);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Ranges
// ---------------------------------------------------------------------------------------------------------------------

/// What a `Range` header asks of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeRequest {
    /// No range, several ranges, or a header that does not parse: the whole file.
    Full,
    /// One range inside the file.
    Partial { start: u64, len: u64 },
    /// One range outside the file: `416`.
    Unsatisfiable,
}

/// Reads the `Range` header for a file of `size` bytes ([ADR 0063]): one `bytes=a-b`, `bytes=a-` or `bytes=-n`. The
/// end of `a-b` past the file is cut to the file. A range that starts at or past the end of the file, a suffix of
/// 0 bytes, and every range of an empty file are unsatisfiable. Several ranges, several headers, another unit and
/// anything that does not parse (also `a-b` with `b < a`) are answered as no range.
///
/// [ADR 0063]: ../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
pub fn parse_range(headers: &HeaderMap, size: u64) -> RangeRequest {
    let mut values = headers.get_all(header::RANGE).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return RangeRequest::Full;
    };
    let Ok(value) = value.to_str() else {
        return RangeRequest::Full;
    };
    let Some((unit, spec)) = value.trim().split_once('=') else {
        return RangeRequest::Full;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") || spec.contains(',') {
        return RangeRequest::Full;
    }
    let Some((first, last)) = spec.trim().split_once('-') else {
        return RangeRequest::Full;
    };
    let number = |text: &str| -> Option<u64> {
        (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    let (first, last) = (first.trim(), last.trim());
    let (start, end) = if first.is_empty() {
        // `-n`: the last n bytes.
        let Some(suffix) = number(last) else {
            return RangeRequest::Full;
        };
        if suffix == 0 || size == 0 {
            return RangeRequest::Unsatisfiable;
        }
        (size - suffix.min(size), size - 1)
    } else {
        let Some(start) = number(first) else {
            return RangeRequest::Full;
        };
        let end = if last.is_empty() {
            u64::MAX
        } else {
            match number(last) {
                Some(end) if end >= start => end,
                _ => return RangeRequest::Full,
            }
        };
        if start >= size {
            return RangeRequest::Unsatisfiable;
        }
        (start, end.min(size - 1))
    };
    RangeRequest::Partial {
        start,
        len: end - start + 1,
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Headers
// ---------------------------------------------------------------------------------------------------------------------

/// The longest plain `filename` of `Content-Disposition`, in characters.
pub const FILENAME_MAX: usize = 100;

/// `text` with every character but ASCII letters, digits, `-`, `_` and `.` as `_`, and a leading `.` as `_` (no
/// hidden file), cut to `max` characters.
pub fn safe_filename(text: &str, max: usize) -> String {
    text.chars()
        .take(max)
        .enumerate()
        .map(|(index, c)| match c {
            '.' if index == 0 => '_',
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' => c,
            _ => '_',
        })
        .collect()
}

/// `text` percent-encoded for `filename*` (RFC 8187): every byte but the `attr-char`s as `%XX`.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'!'
            | b'#'
            | b'$'
            | b'&'
            | b'+'
            | b'-'
            | b'.'
            | b'^'
            | b'_'
            | b'`'
            | b'|'
            | b'~' => out.push(char::from(byte)),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `Content-Disposition: attachment; filename="<fallback>"; filename*=UTF-8''<name>`: `fallback` passes through
/// [`safe_filename`] once more, `name` is percent-encoded.
pub fn content_disposition(fallback: &str, name: &str) -> HeaderValue {
    let value = format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        safe_filename(fallback, FILENAME_MAX),
        percent_encode(name)
    );
    HeaderValue::try_from(value).expect("the value is visible ASCII")
}

/// The file name of a snapshot archive, `<game>-<YYYYMMDD-HHMMSS>.zip` with the snapshot's time in UTC, as the plain
/// fallback and as the real name. The fallback's game part is cut so the whole name fits [`FILENAME_MAX`]; the real
/// name has path separators and control characters as `_`.
pub fn archive_filenames(game: &str, created_at: OffsetDateTime) -> (String, String) {
    let utc = created_at.to_offset(UtcOffset::UTC);
    let suffix = format!(
        "-{:04}{:02}{:02}-{:02}{:02}{:02}.zip",
        utc.year(),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute(),
        utc.second()
    );
    let fallback = format!(
        "{}{suffix}",
        safe_filename(game, FILENAME_MAX.saturating_sub(suffix.len()))
    );
    let real: String = game
        .chars()
        .map(|c| {
            if c.is_control() || c == '/' || c == '\\' {
                '_'
            } else {
                c
            }
        })
        .collect();
    (fallback, format!("{real}{suffix}"))
}

/// The headers of every download ([ADR 0063]): `Content-Type`, `Content-Disposition`, `nosniff`,
/// `Content-Security-Policy: sandbox` and `Cache-Control: no-store`.
///
/// [ADR 0063]: ../../../docs/decisions/0063-downloads-the-streamed-zip-range-and-headers.md
pub fn download_headers(content_type: &'static str, disposition: HeaderValue) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CONTENT_DISPOSITION, disposition);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(DOWNLOAD_CSP),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers
}

#[cfg(test)]
mod tests;
