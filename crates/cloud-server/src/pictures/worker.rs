//! The picture conversion worker: every conversion runs in a child process, the server binary itself started with the
//! hidden command [`COMMAND`] (`cloud-server convert-picture`), so that a slow or greedy input is bounded by the
//! kernel and can be killed ([ADR 0083] § Time; the S3 security review, H1 and M1).
//!
//! # Why a process
//!
//! A decoder and `resvg` cannot be cancelled. A thread of the server that converts an SVG with a filter on a large
//! region, or with many copies made by `use`, keeps a conversion slot and a core for minutes. A process can be killed,
//! and its CPU time and memory can be limited by the kernel, apart from the server's.
//!
//! # The child ([`run_child`])
//!
//! `main` runs it before it reads any config or environment variable, before the Tokio runtime and before a log
//! subscriber: the child never sees the database, the data folder or a secret. It first sets its own limits
//! ([`set_limits`]):
//!
//! - `RLIMIT_CPU` [`CPU_SECONDS`] (soft; `SIGXCPU` ends it) and one more second hard (`SIGKILL`);
//! - `RLIMIT_AS` [`ADDRESS_SPACE_BYTES`], 1 GiB: an 8192 by 8192 JPEG (the largest input) converts with room to spare,
//!   and two slots stay under 2 GiB of address space for the whole replica;
//! - `RLIMIT_NOFILE` [`OPEN_FILES`]: stdin, stdout and stderr are open, nothing else is needed;
//! - `RLIMIT_CORE` 0 (no core file of an input) and `RLIMIT_FSIZE` 0 (it writes no file; a pipe is not a file).
//!
//! Then it reads one request from stdin, converts it with [`super::convert_blocking`] and writes the answer to stdout.
//! A refused input is an answer ([`ConvertError`]); a panic, a failed allocation or a limit ends the process with a
//! non-zero status or a signal, and the parent answers `422` for it. A short reason goes to stderr.
//!
//! # The parent ([`convert`])
//!
//! `tokio::process::Command` on [`std::env::current_exe`] with the environment cleared, `/` as the working folder,
//! stdin, stdout and stderr piped, and `kill_on_drop`. The parent writes the request, reads at most
//! [`MAX_ANSWER_BYTES`] of stdout and the first [`STDERR_LOG_BYTES`] of stderr (logged at debug), and waits for the
//! child. After the deadline (10 s, the wall clock) it kills the child and waits for it to end. The conversion slot
//! ([`super::ConversionSlots`]) is held by a task that owns the child until then: a slot is free again only once its
//! child is gone, and never later than the deadline plus the kill, even when the request was dropped meanwhile.
//!
//! # The protocol
//!
//! Little-endian integers. The request: [`MAGIC`], the source type (1 byte: 0 JPEG, 1 PNG, 2 WebP, 3 SVG), 1 if a
//! crop follows and 0 if not, the crop's `x`, `y` and `size` (3 × u32, zeros without a crop), the length of the input
//! (u32, at most [`protocol::PICTURE_MAX_BYTES`]) and the input. The answer: [`MAGIC`], a status (1 byte: 0 converted,
//! 1 not the declared format, 2 invalid), and after a 0 the four WebP files of [`PictureSize::ALL`] in that order, each
//! as its length (u32, at most [`MAX_FILE_BYTES`]) and its bytes. Nothing may follow.
//!
//! [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md

use std::{
    io::{self, Read, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{ExitCode, ExitStatus, Stdio},
    time::Duration,
};

use protocol::{PICTURE_MAX_BYTES, PictureCrop, PictureSize};
use rustix::process::{Resource, Rlimit, setrlimit};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use super::{ConvertError, Converted, SourceType, convert_blocking};

/// The hidden command of the server binary that runs the child. Not in the usage text.
pub const COMMAND: &str = "convert-picture";

/// The first bytes of a request and of an answer: the protocol's version.
pub const MAGIC: &[u8; 8] = b"GTTPIC1\n";

/// The child's CPU time limit in seconds (soft); the hard limit is one more.
pub const CPU_SECONDS: u64 = 10;

/// The child's address space limit: 1 GiB. The largest input, an 8192 by 8192 JPEG, peaks well below it (see the
/// worker test); the decoders' own limit is [`super::convert::MAX_DECODE_ALLOC`].
pub const ADDRESS_SPACE_BYTES: u64 = 1024 * 1024 * 1024;

/// The child's limit of open files: stdin, stdout and stderr, and a few for the runtime's own needs.
pub const OPEN_FILES: u64 = 8;

/// The largest WebP file that the parent takes from a child. A 512 by 512 lossy WebP at quality 80 with its alpha
/// is far smaller, whatever the input.
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

/// The most bytes of an answer: the header and four files of [`MAX_FILE_BYTES`].
pub const MAX_ANSWER_BYTES: usize = MAGIC.len() + 1 + 4 * (4 + MAX_FILE_BYTES);

/// The bytes of the child's stderr that the parent logs.
pub const STDERR_LOG_BYTES: u64 = 1024;

/// The length of a request's header, before the input.
const REQUEST_HEADER_LEN: usize = MAGIC.len() + 1 + 1 + 3 * 4 + 4;

fn source_code(source: SourceType) -> u8 {
    match source {
        SourceType::Jpeg => 0,
        SourceType::Png => 1,
        SourceType::Webp => 2,
        SourceType::Svg => 3,
    }
}

fn source_from_code(code: u8) -> Option<SourceType> {
    match code {
        0 => Some(SourceType::Jpeg),
        1 => Some(SourceType::Png),
        2 => Some(SourceType::Webp),
        3 => Some(SourceType::Svg),
        _ => None,
    }
}

/// The header of a request for `len` bytes of input.
pub fn request_header(source: SourceType, crop: Option<PictureCrop>, len: u32) -> Vec<u8> {
    let mut header = Vec::with_capacity(REQUEST_HEADER_LEN);
    header.extend_from_slice(MAGIC);
    header.push(source_code(source));
    header.push(u8::from(crop.is_some()));
    let PictureCrop { x, y, size } = crop.unwrap_or(PictureCrop {
        x: 0,
        y: 0,
        size: 0,
    });
    for value in [x, y, size, len] {
        header.extend_from_slice(&value.to_le_bytes());
    }
    header
}

/// A request as the child read it.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub source: SourceType,
    pub crop: Option<PictureCrop>,
    pub input: Vec<u8>,
}

/// Reads one request: the header, then exactly the input's length (at most [`PICTURE_MAX_BYTES`]).
pub fn read_request(reader: &mut impl Read) -> io::Result<Request> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut header = [0u8; REQUEST_HEADER_LEN];
    reader.read_exact(&mut header)?;
    let (magic, rest) = header.split_at(MAGIC.len());
    if magic != MAGIC {
        return Err(invalid("not a request of this version"));
    }
    let source = source_from_code(rest[0]).ok_or_else(|| invalid("an unknown source type"))?;
    let u32_at = |index: usize| {
        let start = 2 + 4 * index;
        u32::from_le_bytes(rest[start..start + 4].try_into().expect("4 bytes"))
    };
    let crop = match rest[1] {
        0 => None,
        1 => Some(PictureCrop {
            x: u32_at(0),
            y: u32_at(1),
            size: u32_at(2),
        }),
        _ => return Err(invalid("an unknown crop flag")),
    };
    let len = u64::from(u32_at(3));
    if len > PICTURE_MAX_BYTES {
        return Err(invalid("the input is too large"));
    }
    let mut input = Vec::new();
    reader.take(len).read_to_end(&mut input)?;
    if input.len() as u64 != len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the input is shorter than its length",
        ));
    }
    Ok(Request {
        source,
        crop,
        input,
    })
}

/// The answer to a conversion's result.
pub fn encode_answer(result: &Result<Converted, ConvertError>) -> Vec<u8> {
    let mut answer = MAGIC.to_vec();
    match result {
        Ok(converted) => {
            answer.push(0);
            for (_, bytes) in &converted.files {
                let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
                answer.extend_from_slice(&len.to_le_bytes());
                answer.extend_from_slice(bytes);
            }
        }
        Err(ConvertError::UnsupportedType) => answer.push(1),
        Err(ConvertError::Invalid) => answer.push(2),
    }
    answer
}

/// Reads an answer. `None` for anything that is not exactly an answer of this protocol.
pub fn decode_answer(answer: &[u8]) -> Option<Result<Converted, ConvertError>> {
    let rest = answer.strip_prefix(MAGIC.as_slice())?;
    let (&status, mut rest) = rest.split_first()?;
    match status {
        0 => {}
        1 if rest.is_empty() => return Some(Err(ConvertError::UnsupportedType)),
        2 if rest.is_empty() => return Some(Err(ConvertError::Invalid)),
        _ => return None,
    }
    let mut files = Vec::with_capacity(PictureSize::ALL.len());
    for size in PictureSize::ALL {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = usize::try_from(u32::from_le_bytes(*len)).ok()?;
        if len == 0 || len > MAX_FILE_BYTES || len > tail.len() {
            return None;
        }
        let (bytes, tail) = tail.split_at(len);
        files.push((size, bytes.to_vec()));
        rest = tail;
    }
    rest.is_empty().then_some(Ok(Converted { files }))
}

// ---------------------------------------------------------------------------------------------------------------
// The child

/// Sets the child's limits. See the module docs.
pub fn set_limits() -> io::Result<()> {
    let limit = |current: u64, maximum: u64| Rlimit {
        current: Some(current),
        maximum: Some(maximum),
    };
    setrlimit(Resource::Core, limit(0, 0))?;
    setrlimit(Resource::Fsize, limit(0, 0))?;
    setrlimit(Resource::Nofile, limit(OPEN_FILES, OPEN_FILES))?;
    setrlimit(
        Resource::As,
        limit(ADDRESS_SPACE_BYTES, ADDRESS_SPACE_BYTES),
    )?;
    setrlimit(Resource::Cpu, limit(CPU_SECONDS, CPU_SECONDS + 1))?;
    Ok(())
}

/// `cloud-server convert-picture`: the child. Reads stdin, writes stdout, touches nothing else. See the module docs.
/// Exit status 0 with an answer on stdout; 2 for a request it cannot read, 3 when it cannot set its limits, 4 when it
/// cannot write the answer.
pub fn run_child() -> ExitCode {
    if let Err(error) = set_limits() {
        eprintln!("convert-picture: cannot set the limits: {error}");
        return ExitCode::from(3);
    }
    let request = match read_request(&mut io::stdin().lock()) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("convert-picture: cannot read the request: {error}");
            return ExitCode::from(2);
        }
    };
    let result = convert_blocking(request.source, &request.input, request.crop);
    drop(request);
    let answer = encode_answer(&result);
    drop(result);
    let mut stdout = io::stdout().lock();
    match stdout.write_all(&answer).and_then(|()| stdout.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("convert-picture: cannot write the answer: {error}");
            ExitCode::from(4)
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The parent

/// Where the conversion runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Worker {
    /// In a child process of this program ([`COMMAND`]): production, and the worker tests with the built binary.
    Process(PathBuf),
    /// On the blocking pool of this process, without limits: only the library's own tests, whose binary is the test
    /// harness and has no [`COMMAND`].
    #[cfg(test)]
    InProcess,
}

impl Worker {
    /// The server binary that runs now ([`std::env::current_exe`], `/proc/self/exe` if that fails).
    pub fn current_exe() -> Self {
        Self::Process(std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/proc/self/exe")))
    }
}

/// Why a conversion in a child failed.
#[derive(Debug)]
pub enum WorkerError {
    /// The child answered that the input is refused.
    Refused(ConvertError),
    /// The child did not end before the deadline and was killed.
    TimedOut,
    /// The child ended without an answer: a signal (a limit, say), a non-zero status, or an answer that is not one.
    Failed(String),
    /// The child could not be started: a fault of the server, not of the input.
    Spawn(io::Error),
}

/// Reads up to `cap` bytes of `reader` and then drains the rest, so the child never blocks on a full pipe. The flag
/// is `true` when there was more than `cap`.
async fn read_capped(mut reader: impl AsyncRead + Unpin, cap: u64) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let _ = (&mut reader).take(cap).read_to_end(&mut kept).await;
    let rest = tokio::io::copy(&mut reader, &mut tokio::io::sink())
        .await
        .unwrap_or(0);
    (kept, rest > 0)
}

/// How a child ended, for the log.
fn describe(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exit status {code}"),
        (None, Some(signal)) => format!("signal {signal}"),
        (None, None) => "an unknown status".to_owned(),
    }
}

/// Converts `input` in a child process of `program` within `deadline`. See the module docs. Returns once the child
/// is gone.
pub async fn convert(
    program: &Path,
    source: SourceType,
    input: &[u8],
    crop: Option<PictureCrop>,
    deadline: Duration,
) -> Result<Converted, WorkerError> {
    let len = u32::try_from(input.len())
        .ok()
        .filter(|len| u64::from(*len) <= PICTURE_MAX_BYTES)
        .ok_or(WorkerError::Refused(ConvertError::Invalid))?;
    let mut child = tokio::process::Command::new(program)
        .arg(COMMAND)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(WorkerError::Spawn)?;
    let (Some(mut stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(WorkerError::Failed("the pipes are missing".to_owned()));
    };
    let header = request_header(source, crop, len);
    let write = async move {
        // A child that ended early closes its stdin: the error is not the answer, its status is.
        let _ = async {
            stdin.write_all(&header).await?;
            stdin.write_all(input).await?;
            stdin.shutdown().await
        }
        .await;
    };
    let ended = tokio::time::timeout(deadline, async {
        let ((), (answer, too_long), (stderr, _)) = tokio::join!(
            write,
            read_capped(stdout, MAX_ANSWER_BYTES as u64),
            read_capped(stderr, STDERR_LOG_BYTES),
        );
        let status = child.wait().await;
        (answer, too_long, stderr, status)
    })
    .await;
    let Ok((answer, too_long, stderr, status)) = ended else {
        // The deadline: kill it and wait for it, so its slot is free only once it is gone.
        let _ = child.start_kill();
        let status = child.wait().await;
        tracing::debug!(?status, "a picture conversion was killed at its deadline");
        return Err(WorkerError::TimedOut);
    };
    if !stderr.is_empty() {
        tracing::debug!(
            stderr = %String::from_utf8_lossy(&stderr),
            "the picture worker wrote to stderr"
        );
    }
    let status = status.map_err(|error| WorkerError::Failed(format!("cannot wait: {error}")))?;
    if !status.success() {
        return Err(WorkerError::Failed(describe(status)));
    }
    if too_long {
        return Err(WorkerError::Failed("the answer is too long".to_owned()));
    }
    match decode_answer(&answer) {
        Some(Ok(converted)) => Ok(converted),
        Some(Err(error)) => Err(WorkerError::Refused(error)),
        None => Err(WorkerError::Failed("the answer does not parse".to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reads_back_and_a_bad_one_is_refused() {
        let crop = Some(PictureCrop {
            x: 1,
            y: 2,
            size: 300,
        });
        for (source, crop) in [(SourceType::Svg, crop), (SourceType::Webp, None)] {
            let mut bytes = request_header(source, crop, 3);
            bytes.extend_from_slice(b"abc");
            let request = read_request(&mut bytes.as_slice()).unwrap();
            assert_eq!(
                request,
                Request {
                    source,
                    crop,
                    input: b"abc".to_vec()
                }
            );
        }
        let good = {
            let mut bytes = request_header(SourceType::Png, None, 3);
            bytes.extend_from_slice(b"abc");
            bytes
        };
        // Short input, a wrong magic, an unknown type or flag, a length over the cap.
        assert!(read_request(&mut &good[..good.len() - 1]).is_err());
        let mut wrong = good.clone();
        wrong[0] = b'X';
        assert!(read_request(&mut wrong.as_slice()).is_err());
        let mut wrong = good.clone();
        wrong[MAGIC.len()] = 4;
        assert!(read_request(&mut wrong.as_slice()).is_err());
        let mut wrong = good.clone();
        wrong[MAGIC.len() + 1] = 2;
        assert!(read_request(&mut wrong.as_slice()).is_err());
        let too_long = request_header(SourceType::Png, None, PICTURE_MAX_BYTES as u32 + 1);
        assert!(read_request(&mut too_long.as_slice()).is_err());
    }

    #[test]
    fn an_answer_reads_back_exactly() {
        let converted = Converted {
            files: PictureSize::ALL
                .iter()
                .map(|size| (*size, vec![size.as_px() as u8; 10]))
                .collect(),
        };
        let answer = encode_answer(&Ok(converted.clone()));
        assert_eq!(decode_answer(&answer), Some(Ok(converted)));
        for error in [ConvertError::UnsupportedType, ConvertError::Invalid] {
            assert_eq!(decode_answer(&encode_answer(&Err(error))), Some(Err(error)));
        }
        // Anything more or less is no answer.
        let mut longer = answer.clone();
        longer.push(0);
        assert_eq!(decode_answer(&longer), None);
        assert_eq!(decode_answer(&answer[..answer.len() - 1]), None);
        assert_eq!(decode_answer(b"GTTPIC1\n"), None);
        assert_eq!(decode_answer(b"GTTPIC1\n\x02x"), None);
        assert_eq!(decode_answer(b"GTTPIC1\n\x07"), None);
        assert_eq!(decode_answer(b""), None);
        // A file over the cap.
        let mut huge = MAGIC.to_vec();
        huge.push(0);
        huge.extend_from_slice(&(MAX_FILE_BYTES as u32 + 1).to_le_bytes());
        assert_eq!(decode_answer(&huge), None);
    }
}
