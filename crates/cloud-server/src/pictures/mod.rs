//! Profile pictures ([ADR 0081] § 3 and § 4, [ADR 0082], [ADR 0083], [cloud.md § Profile pictures]): the checks of an
//! upload, the conversion into square WebP files, the conversion slots, the files ([`store`]) and the rows
//! ([`rows`]). The routes are [`crate::api::pictures`].
//!
//! # The input
//!
//! - [`SourceType::from_content_type`]: the `Content-Type` essence (case ignored) must be `image/jpeg`, `image/png`,
//!   `image/webp` or `image/svg+xml`, else `415 pictures.unsupported_type`.
//! - [`check_input`], before a slot is taken: a raster's magic number must match the declared type (`415`), and its
//!   header must declare 1 to 8192 pixels a side (`422 pictures.invalid`), read from the bytes by [`header`] without a
//!   decoder; an SVG is at most 1 MiB (`422`).
//!
//! # The conversion
//!
//! [`ConversionSlots::convert`] runs [`convert_blocking`] in a child process ([`worker`]) in one of 2 slots per replica.
//! A request waits 10 s at most for a slot (`503 pictures.busy`, `Retry-After: 5`). The child has 10 s of CPU time and
//! 1 GiB of address space; after 10 s of wall-clock time the parent kills it (`422 pictures.invalid`), and a child that
//! ends by a signal or with a non-zero status is `422` too. The slot is held until the child is gone, even when the
//! request gave up on it meanwhile, so a slow input never runs more work than the slots allow, and never for longer
//! than the deadline. (A decoder or `resvg` cannot be cancelled inside a process; a process can be killed.)
//!
//! - **Rasters** ([`convert`]): decoded with `image::Limits` (8192 a side, 320 MiB), the first frame of an animation,
//!   the EXIF orientation applied. Only the crop square is read out of the decoded image, through a view (mapped back
//!   through the orientation first), and scaled to 512 pixels with Lanczos3 in the decoded pixel type; only then is
//!   it oriented and made RGBA with 8 bits a channel, so the large picture is never copied, rotated or converted
//!   whole. A 16-bit image of the largest sizes is over the allocation limit: `422`.
//! - **SVG** ([`svg`]): no DOCTYPE; at most 64 levels and 10 000 elements as written, 10 000 elements with every
//!   `use` copied out, and 10 000 nodes in `usvg`'s tree (each counted before the next step); `usvg`'s own depth limit
//!   of 64 on its tree; no external or embedded image, no font; only the crop square is rendered, straight into a 512
//!   by 512 pixmap. The time of the drawing is bounded only by the worker's limits.
//! - The 256, 128 and 64 pixel sizes are scaled from the 512 one with Lanczos3. Scaling works on premultiplied alpha,
//!   so a transparent edge gets no dark or coloured fringe. Each size is encoded as lossy WebP at quality 80 with its
//!   alpha channel ([`webp`]). No metadata is kept.
//!
//! Choices that the ADRs leave open:
//!
//! - **The smaller sizes come from the 512 one**, for rasters and SVG alike: one large scale per upload, and the
//!   difference to scaling each size from the crop does not show at 256 pixels and below.
//! - **The EXIF orientation is applied for every format** that carries one (`image` reads it from JPEG, PNG and
//!   WebP), as browsers show them.
//! - **A decoder that panics** on an input is a `422 pictures.invalid` (and a log line), not a `500`: the input is what
//!   is wrong.
//!
//! [ADR 0081]: ../../../../docs/decisions/0081-s3-owner-decisions-the-fold-sgdb-images-profile-pictures-avatars-and-the-audit-log-view.md
//! [ADR 0082]: ../../../../docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md
//! [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
//! [cloud.md § Profile pictures]: ../../../../docs/architecture/cloud.md#profile-pictures

pub mod convert;
pub mod header;
pub mod rows;
pub mod store;
pub mod svg;
pub mod webp;
pub mod worker;

use std::{sync::Arc, time::Duration};

use axum::http::{self, HeaderMap};
use bytes::Bytes;
use protocol::{PICTURE_MAX_SIDE, PICTURE_SVG_MAX_BYTES, PictureCrop, PictureSize};
use thiserror::Error;
#[cfg(test)]
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::Semaphore;

pub use store::PictureStore;
pub use worker::Worker;

use crate::error::ApiError;

/// The conversion slots of one replica ([ADR 0082]).
///
/// [ADR 0082]: ../../../../docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md
pub const CONVERSION_SLOTS: usize = 2;
/// How long a request waits for a conversion slot before `503 pictures.busy`.
pub const CONVERSION_SLOT_WAIT: Duration = Duration::from_secs(10);
/// How long a conversion may take, on the wall clock, before its worker is killed and the request gets
/// `422 pictures.invalid`.
pub const CONVERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// What an upload was, for the `source_type` column: the log and the admin's view only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceType {
    Jpeg,
    Png,
    Webp,
    Svg,
}

impl SourceType {
    /// The type of an upload's `Content-Type`: its essence (before any `;`), trimmed, case ignored. `None` for a
    /// missing or any other type.
    pub fn from_content_type(headers: &HeaderMap) -> Option<Self> {
        let value = headers.get(http::header::CONTENT_TYPE)?.to_str().ok()?;
        let essence = value.split(';').next()?.trim();
        [
            ("image/jpeg", Self::Jpeg),
            ("image/png", Self::Png),
            ("image/webp", Self::Webp),
            ("image/svg+xml", Self::Svg),
        ]
        .into_iter()
        .find(|(mime, _)| essence.eq_ignore_ascii_case(mime))
        .map(|(_, source)| source)
    }

    /// The `source_type` column's value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Svg => "svg",
        }
    }

    /// `true` when the bytes start with the format's magic number. An SVG has none: any bytes pass, and the XML
    /// parser decides.
    fn matches_magic(self, bytes: &[u8]) -> bool {
        match self {
            Self::Jpeg => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
            Self::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Webp => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
            Self::Svg => true,
        }
    }
}

/// Why an input is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ConvertError {
    /// The bytes are not the declared format: `415 pictures.unsupported_type`.
    #[error("the bytes are not the declared format")]
    UnsupportedType,
    /// The input does not decode, breaks a limit, or is too large in pixels: `422 pictures.invalid`.
    #[error("the image is invalid or too large")]
    Invalid,
}

impl From<ConvertError> for ApiError {
    fn from(error: ConvertError) -> Self {
        match error {
            ConvertError::UnsupportedType => Self::PicturesUnsupportedType,
            ConvertError::Invalid => Self::PicturesInvalid,
        }
    }
}

/// A side of an input in pixels: 1 to [`PICTURE_MAX_SIDE`].
fn check_side(side: u32) -> Result<(), ConvertError> {
    if (1..=PICTURE_MAX_SIDE).contains(&side) {
        Ok(())
    } else {
        Err(ConvertError::Invalid)
    }
}

/// The cheap checks of an upload, before a conversion slot is taken. See the module docs.
pub fn check_input(source: SourceType, bytes: &[u8]) -> Result<(), ConvertError> {
    if !source.matches_magic(bytes) {
        return Err(ConvertError::UnsupportedType);
    }
    match source {
        SourceType::Svg => {
            if bytes.len() as u64 > PICTURE_SVG_MAX_BYTES {
                return Err(ConvertError::Invalid);
            }
        }
        SourceType::Jpeg | SourceType::Png | SourceType::Webp => {
            let (width, height) = header::dimensions(source, bytes)?;
            check_side(width)?;
            check_side(height)?;
        }
    }
    Ok(())
}

/// The four stored sizes of a converted picture, each a WebP file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    /// Every [`PictureSize`], smallest first.
    pub files: Vec<(PictureSize, Vec<u8>)>,
}

/// The whole conversion of one upload, on the calling thread: [`check_input`] again, then the decoding or the
/// rendering, the crop, the sizes and the WebP files. Runs in the worker process ([`worker::run_child`]).
pub fn convert_blocking(
    source: SourceType,
    bytes: &[u8],
    crop: Option<PictureCrop>,
) -> Result<Converted, ConvertError> {
    check_input(source, bytes)?;
    let largest = match source {
        SourceType::Svg => svg::render(bytes, crop)?,
        SourceType::Jpeg | SourceType::Png | SourceType::Webp => {
            convert::raster_square(source, bytes, crop)?
        }
    };
    convert::encode_sizes(largest)
}

/// The conversion slots of one replica. See the module docs.
#[derive(Debug)]
pub struct ConversionSlots {
    semaphore: Arc<Semaphore>,
    wait: Duration,
    timeout: Duration,
    worker: Worker,
}

impl Default for ConversionSlots {
    /// [`CONVERSION_SLOTS`], [`CONVERSION_SLOT_WAIT`], [`CONVERSION_TIMEOUT`], and the worker of
    /// [`ConversionSlots::new`].
    fn default() -> Self {
        Self::new(CONVERSION_SLOTS, CONVERSION_SLOT_WAIT, CONVERSION_TIMEOUT)
    }
}

impl ConversionSlots {
    /// `total` slots; a request waits `wait` for one and then `timeout` for its result. The worker is this program
    /// ([`Worker::current_exe`]); in the library's own tests the conversion runs in the test process
    /// (`Worker::InProcess`), as the test harness cannot be a worker.
    pub fn new(total: usize, wait: Duration, timeout: Duration) -> Self {
        #[cfg(not(test))]
        let worker = Worker::current_exe();
        #[cfg(test)]
        let worker = Worker::InProcess;
        Self {
            semaphore: Arc::new(Semaphore::new(total)),
            wait,
            timeout,
            worker,
        }
    }

    /// The same slots with another worker: the worker tests run the built `cloud-server` binary.
    pub fn with_worker(mut self, worker: Worker) -> Self {
        self.worker = worker;
        self
    }

    /// Converts an upload that passed [`check_input`] in a slot. `503 pictures.busy` without a slot in time,
    /// `422 pictures.invalid` for a bad input or a conversion that takes too long, and `500` when the worker cannot
    /// be started.
    pub async fn convert(
        &self,
        source: SourceType,
        bytes: Bytes,
        crop: Option<PictureCrop>,
    ) -> Result<Converted, ApiError> {
        let permit = tokio::time::timeout(self.wait, self.semaphore.clone().acquire_owned())
            .await
            .map_err(|_| ApiError::PicturesBusy)?
            .map_err(ApiError::internal)?;
        let program = match &self.worker {
            Worker::Process(program) => program.clone(),
            #[cfg(test)]
            Worker::InProcess => return self.convert_in_process(permit, source, bytes, crop).await,
        };
        let deadline = self.timeout;
        // The task owns the slot and the child: the slot is free only once the child is gone, even if this request is
        // dropped meanwhile.
        let task = tokio::spawn(async move {
            let result = worker::convert(&program, source, &bytes, crop, deadline).await;
            drop(permit);
            result
        });
        let result = task.await.map_err(|error| {
            ApiError::internal(anyhow::anyhow!("the picture worker task failed: {error}"))
        })?;
        match result {
            Ok(converted) => Ok(converted),
            Err(worker::WorkerError::Refused(error)) => Err(error.into()),
            Err(worker::WorkerError::TimedOut) => {
                tracing::info!(
                    source = source.as_str(),
                    "a picture conversion took too long; its worker was killed"
                );
                Err(ApiError::PicturesInvalid)
            }
            Err(worker::WorkerError::Failed(reason)) => {
                tracing::info!(
                    source = source.as_str(),
                    reason,
                    "a picture worker ended without an answer"
                );
                Err(ApiError::PicturesInvalid)
            }
            Err(worker::WorkerError::Spawn(error)) => Err(ApiError::internal(anyhow::anyhow!(
                "cannot start the picture worker: {error}"
            ))),
        }
    }

    /// The conversion on the blocking pool of this process, for the library's tests: the thread keeps the slot until
    /// it ends.
    #[cfg(test)]
    async fn convert_in_process(
        &self,
        permit: tokio::sync::OwnedSemaphorePermit,
        source: SourceType,
        bytes: Bytes,
        crop: Option<PictureCrop>,
    ) -> Result<Converted, ApiError> {
        let task = tokio::task::spawn_blocking(move || {
            // The slot lives as long as the work, whether the request still waits for it or not.
            let _permit = permit;
            convert_blocking(source, &bytes, crop)
        });
        match tokio::time::timeout(self.timeout, task).await {
            Ok(Ok(result)) => result.map_err(ApiError::from),
            Ok(Err(error)) => {
                tracing::warn!(
                    source = source.as_str(),
                    error = %error,
                    "a picture conversion failed"
                );
                Err(ApiError::PicturesInvalid)
            }
            Err(_) => {
                tracing::info!(
                    source = source.as_str(),
                    "a picture conversion took too long"
                );
                Err(ApiError::PicturesInvalid)
            }
        }
    }

    /// Takes a slot and holds it until the permit is dropped, for tests that fill the slots.
    #[cfg(test)]
    pub(crate) async fn hold(&self) -> OwnedSemaphorePermit {
        self.semaphore.clone().acquire_owned().await.unwrap()
    }

    /// The free slots.
    pub fn available(&self) -> usize {
        self.semaphore.available_permits()
    }
}
