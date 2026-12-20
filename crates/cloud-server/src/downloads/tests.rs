//! Unit tests of the download plumbing: ranges, names, slots, the body channel with its stall timeout, and the zip.

use std::{io::Read as _, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
    routing::get,
};
use http_body_util::BodyExt as _;
use time::format_description::well_known::Rfc3339;
use tower::ServiceExt as _;
use tower_http::timeout::TimeoutLayer;
use uuid::Uuid;

use super::*;
use crate::{
    BlobStore as _, LocalBlobStore,
    hardening::{DOWNLOAD_STALL_TIMEOUT, REQUEST_TIMEOUT},
};

/// An RFC 3339 time.
fn rfc3339(text: &str) -> OffsetDateTime {
    OffsetDateTime::parse(text, &Rfc3339).unwrap()
}

// ---------------------------------------------------------------------------------------------------------------------
// Ranges

fn range(value: &str, size: u64) -> RangeRequest {
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, value.parse().unwrap());
    parse_range(&headers, size)
}

fn partial(start: u64, len: u64) -> RangeRequest {
    RangeRequest::Partial { start, len }
}

#[test]
fn one_range_of_each_form_is_read() {
    assert_eq!(parse_range(&HeaderMap::new(), 100), RangeRequest::Full);
    assert_eq!(range("bytes=0-9", 100), partial(0, 10));
    assert_eq!(range("bytes=10-10", 100), partial(10, 1));
    assert_eq!(
        range("bytes=90-200", 100),
        partial(90, 10),
        "the end is cut"
    );
    assert_eq!(range("bytes=99-", 100), partial(99, 1));
    assert_eq!(range("bytes=0-", 100), partial(0, 100));
    assert_eq!(range("bytes=-10", 100), partial(90, 10));
    assert_eq!(
        range("bytes=-500", 100),
        partial(0, 100),
        "a suffix past the start"
    );
    assert_eq!(range("Bytes = 5-6 ", 100), partial(5, 2));
    assert_eq!(
        range(&format!("bytes={}-", u64::MAX - 1), u64::MAX),
        partial(u64::MAX - 1, 1)
    );
}

#[test]
fn a_range_outside_the_file_is_unsatisfiable() {
    assert_eq!(range("bytes=100-", 100), RangeRequest::Unsatisfiable);
    assert_eq!(range("bytes=100-200", 100), RangeRequest::Unsatisfiable);
    assert_eq!(range("bytes=-0", 100), RangeRequest::Unsatisfiable);
    assert_eq!(range("bytes=0-", 0), RangeRequest::Unsatisfiable);
    assert_eq!(range("bytes=-1", 0), RangeRequest::Unsatisfiable);
}

#[test]
fn several_ranges_and_bad_headers_are_no_range() {
    for value in [
        "bytes=0-1,5-6",
        "bytes=0-1, 5-6",
        "bytes=-",
        "bytes=",
        "bytes=a-b",
        "bytes=5-4",
        "bytes=+1-2",
        "bytes=1-+2",
        "bytes=--1",
        "bytes=1",
        "items=0-1",
        "0-1",
        "bytes=99999999999999999999999-",
    ] {
        assert_eq!(range(value, 100), RangeRequest::Full, "{value}");
    }
    let mut headers = HeaderMap::new();
    headers.append(header::RANGE, "bytes=0-1".parse().unwrap());
    headers.append(header::RANGE, "bytes=2-3".parse().unwrap());
    assert_eq!(
        parse_range(&headers, 100),
        RangeRequest::Full,
        "two headers"
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        header::RANGE,
        axum::http::HeaderValue::from_bytes(b"bytes=0-\xff").unwrap(),
    );
    assert_eq!(parse_range(&headers, 100), RangeRequest::Full, "not UTF-8");
}

// ---------------------------------------------------------------------------------------------------------------------
// Names

#[test]
fn the_plain_filename_is_safe_ascii() {
    assert_eq!(
        safe_filename("Hades II: \"Night\"/../x", 100),
        "Hades_II___Night__.._x"
    );
    assert_eq!(safe_filename("Ōkami 大神", 100), "_kami___");
    assert_eq!(safe_filename(".hidden", 100), "_hidden");
    assert_eq!(safe_filename("a.b-c_d", 100), "a.b-c_d");
    assert_eq!(safe_filename(&"x".repeat(150), 100).len(), 100);
}

#[test]
fn the_archive_names_carry_the_game_and_the_time_in_utc() {
    let at = rfc3339("2024-06-01T12:30:05+02:00");
    let (fallback, real) = archive_filenames("Hades", at);
    assert_eq!(fallback, "Hades-20240601-103005.zip");
    assert_eq!(real, "Hades-20240601-103005.zip");

    let (fallback, real) = archive_filenames("Ōkami \"HD\" / AC\\DC\n", at);
    assert_eq!(fallback, "_kami__HD____AC_DC_-20240601-103005.zip");
    assert_eq!(real, "Ōkami \"HD\" _ AC_DC_-20240601-103005.zip");

    let (fallback, _) = archive_filenames(&"é".repeat(200), at);
    assert_eq!(fallback.len(), FILENAME_MAX);
    assert!(fallback.ends_with("-20240601-103005.zip"));
}

#[test]
fn content_disposition_has_both_names() {
    let value = content_disposition("_kami-1.zip", "Ōkami \"x\"/;%.zip");
    assert_eq!(
        value.to_str().unwrap(),
        "attachment; filename=\"_kami-1.zip\"; filename*=UTF-8''%C5%8Ckami%20%22x%22%2F%3B%25.zip"
    );
    // A fallback with a quote cannot break out of the quoted string.
    let value = content_disposition("a\"b", "a\"b");
    assert_eq!(
        value.to_str().unwrap(),
        "attachment; filename=\"a_b\"; filename*=UTF-8''a%22b"
    );
}

#[test]
fn the_download_headers_never_render() {
    let headers = download_headers("application/zip", content_disposition("a.zip", "a.zip"));
    assert_eq!(headers[header::CONTENT_TYPE], "application/zip");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(headers[header::CONTENT_SECURITY_POLICY], "sandbox");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert!(
        headers[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// Slots

#[test]
fn a_user_gets_two_slots_and_each_comes_back_when_dropped() {
    let slots = DownloadSlots::default();
    let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
    let first = slots.try_acquire(alice).unwrap();
    let _second = slots.try_acquire(alice).unwrap();
    assert!(slots.try_acquire(alice).is_none());
    let _bob = slots.try_acquire(bob).unwrap();
    drop(first);
    assert_eq!(slots.held(alice), 1);
    let _third = slots.try_acquire(alice).unwrap();
    assert!(slots.try_acquire(alice).is_none());
    drop(_second);
    drop(_third);
    assert!(slots.users.lock().unwrap().get(&alice).is_none());

    let none = DownloadSlots::new(0);
    assert!(none.try_acquire(alice).is_none());
    assert!(none.users.lock().unwrap().is_empty());
}

// ---------------------------------------------------------------------------------------------------------------------
// The body channel

/// Every frame of `body` until its end: `Ok` data or the error text.
async fn frames(mut body: Body) -> Vec<Result<Bytes, String>> {
    let mut frames = Vec::new();
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(frame) => frames.push(Ok(frame.into_data().unwrap())),
            Err(error) => frames.push(Err(error.to_string())),
        }
    }
    frames
}

#[tokio::test]
async fn a_finished_body_ends_cleanly_and_frees_its_slot() {
    let slots = DownloadSlots::default();
    let user = Uuid::new_v4();
    let (sender, body) = channel(DOWNLOAD_STALL_TIMEOUT, slots.try_acquire(user), Some(6));
    assert_eq!(http_body::Body::size_hint(&body).exact(), Some(6));
    tokio::spawn(async move {
        sender.send(Bytes::from_static(b"abc")).await.unwrap();
        sender.send(Bytes::from_static(b"def")).await.unwrap();
        sender.finish();
    });
    assert_eq!(slots.held(user), 1);
    assert_eq!(
        frames(body).await,
        vec![
            Ok(Bytes::from_static(b"abc")),
            Ok(Bytes::from_static(b"def"))
        ]
    );
    assert_eq!(slots.held(user), 0);
}

#[tokio::test]
async fn a_producer_that_stops_without_finishing_makes_the_body_fail() {
    let (sender, body) = channel(DOWNLOAD_STALL_TIMEOUT, None, None);
    tokio::spawn(async move {
        sender.send(Bytes::from_static(b"abc")).await.unwrap();
        drop(sender);
    });
    let frames = frames(body).await;
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0], Ok(Bytes::from_static(b"abc")));
    assert!(frames[1].is_err());
}

#[tokio::test]
async fn a_dropped_body_stops_the_producer_which_frees_its_slot() {
    let slots = DownloadSlots::default();
    let user = Uuid::new_v4();
    let (sender, body) = channel(DOWNLOAD_STALL_TIMEOUT, slots.try_acquire(user), None);
    assert_eq!(slots.held(user), 1);
    drop(body);
    // The producer holds the slot until it stops.
    assert_eq!(slots.held(user), 1);
    assert!(matches!(
        sender.send(Bytes::from_static(b"x")).await,
        Err(SendError::Closed)
    ));
    drop(sender);
    assert_eq!(slots.held(user), 0);
}

/// Waits until `user` holds `held` slots of `slots`.
async fn wait_held(slots: &DownloadSlots, user: Uuid, held: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while slots.held(user) != held {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the slots are released");
}

#[tokio::test(start_paused = true)]
async fn a_client_that_takes_nothing_stops_the_producer_after_the_stall_timeout() {
    let (sender, body) = channel(DOWNLOAD_STALL_TIMEOUT, None, None);
    let started = tokio::time::Instant::now();
    let producer = tokio::spawn(async move {
        loop {
            if let Err(error) = sender.send(Bytes::from(vec![0; CHUNK_SIZE])).await {
                return error;
            }
        }
    });
    // The body is never polled: the producer fills the channel, then waits.
    let error = producer.await.unwrap();
    assert!(matches!(error, SendError::Stalled(_)), "{error}");
    let waited = started.elapsed();
    assert!(
        waited >= DOWNLOAD_STALL_TIMEOUT
            && waited < DOWNLOAD_STALL_TIMEOUT + Duration::from_secs(1),
        "{waited:?}"
    );
    // A client that comes back gets what was in the channel, then the error.
    let frames = frames(body).await;
    assert_eq!(frames.len(), CHANNEL_CAPACITY + 1);
    assert!(frames[..CHANNEL_CAPACITY].iter().all(Result::is_ok));
    assert!(frames[CHANNEL_CAPACITY].is_err());
}

/// A blob download slot of a fresh user.
fn test_slot() -> DownloadSlot {
    DownloadSlots::blobs().try_acquire(Uuid::new_v4()).unwrap()
}

#[tokio::test]
async fn a_blob_body_holds_its_slot_until_it_ends() {
    let slots = DownloadSlots::new(1);
    let user = Uuid::new_v4();
    let reader: BlobReader = Box::pin(&b"abc"[..]);
    let body = blob_body(
        DOWNLOAD_STALL_TIMEOUT,
        reader,
        3,
        slots.try_acquire(user).unwrap(),
        Uuid::new_v4(),
    );
    assert!(slots.try_acquire(user).is_none());
    assert_eq!(to_bytes(body, usize::MAX).await.unwrap(), &b"abc"[..]);
    assert_eq!(slots.held(user), 0);

    // A body dropped unread frees its slot too.
    let reader: BlobReader = Box::pin(&b"abc"[..]);
    let body = blob_body(
        DOWNLOAD_STALL_TIMEOUT,
        reader,
        3,
        slots.try_acquire(user).unwrap(),
        Uuid::new_v4(),
    );
    drop(body);
    wait_held(&slots, user, 0).await;
}

#[tokio::test(start_paused = true)]
async fn a_blob_body_that_nobody_reads_ends_with_an_error_after_the_stall_timeout() {
    let len = 1 << 30;
    let reader: BlobReader = Box::pin(tokio::io::repeat(7).take(len));
    let body = blob_body(
        DOWNLOAD_STALL_TIMEOUT,
        reader,
        len,
        test_slot(),
        Uuid::new_v4(),
    );
    tokio::time::sleep(DOWNLOAD_STALL_TIMEOUT + Duration::from_secs(1)).await;
    let frames = frames(body).await;
    assert_eq!(frames.len(), CHANNEL_CAPACITY + 1);
    assert!(frames.last().unwrap().is_err());
}

#[tokio::test(start_paused = true)]
async fn a_blob_body_that_nobody_reads_frees_its_slot_at_the_stall_timeout() {
    let slots = DownloadSlots::new(1);
    let user = Uuid::new_v4();
    let len = 1 << 30;
    let reader: BlobReader = Box::pin(tokio::io::repeat(7).take(len));
    let body = blob_body(
        DOWNLOAD_STALL_TIMEOUT,
        reader,
        len,
        slots.try_acquire(user).unwrap(),
        Uuid::new_v4(),
    );
    // The client keeps its connection (the body) and reads nothing.
    tokio::time::sleep(DOWNLOAD_STALL_TIMEOUT - Duration::from_secs(1)).await;
    assert_eq!(slots.held(user), 1);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(slots.held(user), 0);
    assert!(slots.try_acquire(user).is_some());
    // The body still ends with an error.
    assert!(frames(body).await.last().unwrap().is_err());
}

#[tokio::test(start_paused = true)]
async fn an_archive_body_that_nobody_reads_frees_its_slot_at_the_stall_timeout() {
    let store = LocalBlobStore::temp();
    let content = vec![9u8; 4 * CHANNEL_CAPACITY * CHUNK_SIZE];
    let key = store_blob(&store, &content).await;
    let mtime = rfc3339("2024-05-01T08:00:00Z");
    let files = vec![archive_file("big.sav", key, content.len(), mtime)];
    let slots = DownloadSlots::default();
    let user = Uuid::new_v4();
    let body = archive_body(
        DOWNLOAD_STALL_TIMEOUT,
        Arc::new(store),
        files,
        slots.try_acquire(user).unwrap(),
        Uuid::new_v4(),
    );
    tokio::time::sleep(DOWNLOAD_STALL_TIMEOUT - Duration::from_secs(1)).await;
    assert_eq!(slots.held(user), 1);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(slots.held(user), 0);
    assert!(frames(body).await.last().unwrap().is_err());
}

#[tokio::test(start_paused = true)]
async fn a_body_that_keeps_flowing_is_not_cut_by_the_request_timeout() {
    // The request timeout layer of `crate::app`, around a handler whose body takes 60 s: a chunk every 10 s.
    let router = Router::new()
        .route(
            "/slow",
            get(|| async {
                let (sender, body) = channel(DOWNLOAD_STALL_TIMEOUT, None, None);
                tokio::spawn(async move {
                    for _ in 0..6 {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        sender
                            .send(Bytes::from_static(b"0123456789"))
                            .await
                            .unwrap();
                    }
                    sender.finish();
                });
                body
            }),
        )
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            REQUEST_TIMEOUT,
        ));
    let started = tokio::time::Instant::now();
    let response = router
        .oneshot(Request::get("/slow").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes.len(), 60);
    assert!(started.elapsed() >= Duration::from_secs(60));
}

#[tokio::test(start_paused = true)]
async fn a_slow_reader_within_the_stall_timeout_gets_the_whole_body() {
    let len = (CHUNK_SIZE * 20) as u64;
    let reader: BlobReader = Box::pin(tokio::io::repeat(1).take(len));
    let mut body = blob_body(
        DOWNLOAD_STALL_TIMEOUT,
        reader,
        len,
        test_slot(),
        Uuid::new_v4(),
    );
    let mut received = 0;
    while let Some(frame) = body.frame().await {
        received += frame.unwrap().into_data().unwrap().len() as u64;
        tokio::time::sleep(Duration::from_secs(25)).await;
    }
    assert_eq!(received, len);
}

#[tokio::test]
async fn a_short_reader_makes_the_blob_body_fail() {
    let reader: BlobReader = Box::pin(&b"abc"[..]);
    let frames = frames(blob_body(
        DOWNLOAD_STALL_TIMEOUT,
        reader,
        10,
        test_slot(),
        Uuid::new_v4(),
    ))
    .await;
    assert_eq!(frames[0], Ok(Bytes::from_static(b"abc")));
    assert!(frames.last().unwrap().is_err());
}

// ---------------------------------------------------------------------------------------------------------------------
// The archive

/// Stores `content` as a blob file; returns its storage key.
async fn store_blob(store: &LocalBlobStore, content: &[u8]) -> Uuid {
    let (upload, key) = (Uuid::new_v4(), Uuid::new_v4());
    store.create_temp(upload).await.unwrap();
    store
        .write_temp(upload, 0, Bytes::copy_from_slice(content))
        .await
        .unwrap();
    store.promote(upload, key).await.unwrap();
    key
}

fn blob_path(store: &LocalBlobStore, key: Uuid) -> PathBuf {
    store
        .data_dir()
        .join("blobs")
        .join(&key.simple().to_string()[..2])
        .join(key.to_string())
}

fn archive_file(path: &str, key: Uuid, size: usize, mtime: OffsetDateTime) -> ArchiveFile {
    ArchiveFile {
        path: path.to_owned(),
        blob_id: Uuid::new_v4(),
        storage_key: key,
        size: size as u64,
        mtime,
    }
}

async fn zip_with(
    store: &LocalBlobStore,
    files: &[ArchiveFile],
    limits: archive::Limits,
) -> Result<Vec<u8>, ProduceError> {
    let mut out = Vec::new();
    archive::write_zip(store, files, &mut out, limits).await?;
    Ok(out)
}

async fn zip_of(store: &LocalBlobStore, files: &[ArchiveFile]) -> Result<Vec<u8>, ProduceError> {
    zip_with(store, files, archive::CLASSIC).await
}

/// Every entry of a zip: name, content, unix mode, DOS time and the extended timestamp, read with the `zip` crate,
/// which checks each CRC-32.
type Entry = (
    String,
    Vec<u8>,
    Option<u32>,
    (u16, u8, u8, u8, u8, u8),
    Option<u32>,
);

fn entries(bytes: Vec<u8>) -> Vec<Entry> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    (0..archive.len())
        .map(|index| {
            let mut file = archive.by_index(index).unwrap();
            assert_eq!(file.compression(), zip::CompressionMethod::Stored);
            let time = file.last_modified().unwrap();
            let timestamp = file.extra_data_fields().find_map(|field| match field {
                zip::extra_fields::ExtraField::ExtendedTimestamp(ts) => ts.mod_time(),
                _ => None,
            });
            let mut data = Vec::new();
            file.read_to_end(&mut data).unwrap();
            (
                file.name().unwrap().into_owned(),
                data,
                file.unix_mode(),
                (
                    time.year(),
                    time.month(),
                    time.day(),
                    time.hour(),
                    time.minute(),
                    time.second(),
                ),
                timestamp,
            )
        })
        .collect()
}

/// The signature of the Zip64 end of central directory record.
const ZIP64_EOCD: [u8; 4] = [0x50, 0x4b, 0x06, 0x06];

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[tokio::test]
async fn the_zip_has_the_paths_contents_times_and_modes() {
    let store = LocalBlobStore::temp();
    let one = b"first save".to_vec();
    let two: Vec<u8> = (0..300_000).map(|i| (i % 251) as u8).collect();
    let (key_one, key_two) = (
        store_blob(&store, &one).await,
        store_blob(&store, &two).await,
    );
    let files = vec![
        archive_file(
            "dir/Ōkami.sav",
            key_two,
            two.len(),
            rfc3339("2024-05-01T08:00:07Z"),
        ),
        archive_file(
            "slot1.sav",
            key_one,
            one.len(),
            rfc3339("2023-12-31T23:59:58+01:00"),
        ),
        archive_file(
            "old.sav",
            key_one,
            one.len(),
            rfc3339("1975-01-01T00:00:00Z"),
        ),
        archive_file(
            "far.sav",
            key_one,
            one.len(),
            rfc3339("2200-01-01T00:00:00Z"),
        ),
    ];
    let bytes = zip_of(&store, &files).await.unwrap();
    assert!(
        !contains(&bytes, &ZIP64_EOCD),
        "a small archive has no Zip64 record"
    );
    assert!(
        !contains(&bytes, &[0x01, 0x00, 0x10, 0x00]),
        "nor a Zip64 extra field"
    );

    let mode = Some(0o100644);
    let got = entries(bytes);
    let meta = |entries: &[Entry]| -> Vec<_> {
        entries
            .iter()
            .map(|(name, _, mode, time, ts)| (name.clone(), *mode, *time, *ts))
            .collect()
    };
    let expected = vec![
        (
            "dir/Ōkami.sav".to_owned(),
            two,
            mode,
            (2024, 5, 1, 8, 0, 6),
            Some(1_714_550_407),
        ),
        (
            "slot1.sav".to_owned(),
            one.clone(),
            mode,
            (2023, 12, 31, 22, 59, 58),
            Some(1_704_063_598),
        ),
        (
            "old.sav".to_owned(),
            one.clone(),
            mode,
            (1980, 1, 1, 0, 0, 0),
            Some(157_766_400),
        ),
        (
            "far.sav".to_owned(),
            one,
            mode,
            (2107, 12, 31, 23, 59, 58),
            None,
        ),
    ];
    assert_eq!(meta(&got), meta(&expected));
    assert_eq!(got, expected);
}

#[tokio::test]
async fn an_empty_snapshot_is_an_empty_zip() {
    let store = LocalBlobStore::temp();
    let bytes = zip_of(&store, &[]).await.unwrap();
    assert_eq!(
        zip::ZipArchive::new(std::io::Cursor::new(bytes))
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn a_missing_short_or_long_blob_file_fails_the_zip() {
    let store = LocalBlobStore::temp();
    let at = rfc3339("2024-05-01T08:00:00Z");
    let missing = archive_file("a.sav", Uuid::new_v4(), 3, at);
    assert!(zip_of(&store, &[missing]).await.is_err());

    let key = store_blob(&store, b"0123456789").await;
    for size in [9, 11] {
        let error = zip_of(&store, &[archive_file("a.sav", key, size, at)])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("its row says"), "{error:#}");
    }
}

#[tokio::test]
async fn entries_and_offsets_past_the_limits_get_zip64_fields() {
    // Limits lowered so small files take every Zip64 path: a size at the limit, an offset past it, and more entries
    // than the end record holds.
    let limits = archive::Limits {
        max: 1000,
        max_entries: 3,
    };
    let store = LocalBlobStore::temp();
    let (small, large) = (vec![3; 10], vec![4; 1000]);
    let (small_key, large_key) = (
        store_blob(&store, &small).await,
        store_blob(&store, &large).await,
    );
    let at = rfc3339("2024-05-01T08:00:00Z");
    let files = vec![
        archive_file("a.sav", small_key, 10, at),
        archive_file("big.sav", large_key, 1000, at),
        archive_file("after.sav", small_key, 10, at),
        archive_file("last.sav", small_key, 10, at),
    ];
    let bytes = zip_with(&store, &files, limits).await.unwrap();
    assert!(contains(&bytes, &ZIP64_EOCD));
    let got = entries(bytes);
    let names: Vec<&str> = got.iter().map(|entry| entry.0.as_str()).collect();
    assert_eq!(names, ["a.sav", "big.sav", "after.sav", "last.sav"]);
    assert_eq!(got[1].1, large);
    assert_eq!(got[3].1, small);
}

#[tokio::test]
async fn more_than_65535_entries_get_zip64_records() {
    let store = LocalBlobStore::temp();
    let key = store_blob(&store, b"tiny").await;
    let at = rfc3339("2024-05-01T08:00:00Z");
    let files: Vec<ArchiveFile> = (0..70_000)
        .map(|i| archive_file(&format!("many/{i:05}.sav"), key, 4, at))
        .collect();
    let bytes = zip_of(&store, &files).await.unwrap();
    assert!(contains(&bytes[bytes.len() - 200..], &ZIP64_EOCD));

    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    assert_eq!(archive.len(), 70_000);
    for index in [0, 65_534, 65_535, 69_999] {
        let mut file = archive.by_index(index).unwrap();
        assert_eq!(file.name().unwrap(), format!("many/{index:05}.sav"));
        let mut data = Vec::new();
        file.read_to_end(&mut data).unwrap();
        assert_eq!(data, b"tiny");
    }
}

#[tokio::test]
async fn the_archive_body_streams_the_zip_and_frees_its_slot() {
    let store = LocalBlobStore::temp();
    let content: Vec<u8> = (0..(CHUNK_SIZE * 5 + 17)).map(|i| (i % 13) as u8).collect();
    let key = store_blob(&store, &content).await;
    let at = rfc3339("2024-05-01T08:00:00Z");
    let files = vec![archive_file("a.sav", key, content.len(), at)];
    let slots = DownloadSlots::default();
    let user = Uuid::new_v4();
    let body = archive_body(
        DOWNLOAD_STALL_TIMEOUT,
        Arc::new(store.clone()),
        files,
        slots.try_acquire(user).unwrap(),
        Uuid::new_v4(),
    );
    assert_eq!(slots.held(user), 1);
    let bytes = to_bytes(body, usize::MAX).await.unwrap();
    assert_eq!(slots.held(user), 0);
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec())).unwrap();
    let mut data = Vec::new();
    archive.by_index(0).unwrap().read_to_end(&mut data).unwrap();
    assert_eq!(data, content);
}

#[tokio::test]
async fn a_blob_file_cut_short_fails_the_archive_body_after_the_files_before_it() {
    let store = LocalBlobStore::temp();
    let good = vec![1; CHUNK_SIZE * 2];
    let bad = vec![2; CHUNK_SIZE * 3];
    let (good_key, bad_key) = (
        store_blob(&store, &good).await,
        store_blob(&store, &bad).await,
    );
    std::fs::OpenOptions::new()
        .write(true)
        .open(blob_path(&store, bad_key))
        .unwrap()
        .set_len(100)
        .unwrap();
    let at = rfc3339("2024-05-01T08:00:00Z");
    let files = vec![
        archive_file("a.sav", good_key, good.len(), at),
        archive_file("b.sav", bad_key, bad.len(), at),
    ];
    let slots = DownloadSlots::default();
    let body = archive_body(
        DOWNLOAD_STALL_TIMEOUT,
        Arc::new(store.clone()),
        files,
        slots.try_acquire(Uuid::new_v4()).unwrap(),
        Uuid::new_v4(),
    );
    let frames = frames(body).await;
    assert!(frames.len() >= 2);
    assert!(frames[..frames.len() - 1].iter().all(Result::is_ok));
    assert!(frames.last().unwrap().is_err());
}
