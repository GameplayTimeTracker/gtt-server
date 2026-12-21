//! The SteamGridDB proxy ([ADR 0046], [ADR 0084], [cloud.md § SteamGridDB proxy]): search, game lookup, the asset
//! lists and the images of a game for users without a key of their own, and the catalog's check of an SGDB ID.
//!
//! - **On** when `GTT_SGDB_API_KEY` is set: `main` builds an [`SgdbClient`] with [`client`] and gives it to the state.
//!   The upstream is any [`SgdbSource`], so the tests use a fake.
//! - **Cache** in `sgdb_cache`: `search:<term>` (trimmed, NFKC, lower-cased), `game:<id>` and
//!   `assets:<id>:<icon|hero>`, for [`CACHE_TTL`]. "SGDB does not know this ID" is cached as a not-found entry for
//!   [`NOT_FOUND_TTL`]. Upstream errors are not cached. The cached JSON of a search or a game is already the answer's
//!   shape ([`SgdbGame`]); an asset list keeps each asset's ID, kind, size, format, score and URL ([`CachedAsset`]),
//!   and only PNG, JPEG and WebP assets. The URL never leaves the server. [`cleanup`] deletes old rows; the
//!   housekeeping runs it daily.
//! - **Images** ([`SgdbProxy::image`], [`SgdbProxy::best_image`]) are found by asset ID in the server's own cached
//!   lists, never by a URL from a request, and are cached on the data volume ([`crate::sgdb_images`]). A miss is
//!   fetched through single-flight per asset ID and the upstream limit; the `sgdb` client checks the host allowlist,
//!   the `Content-Type`, the magic number and the 10 MiB cap, and the proxy keeps only PNG, JPEG and WebP by the
//!   format found in the bytes. The bytes are served as fetched ([ADR 0081]).
//! - **The per-user limit** of the asset and image routes is spent only by a miss: one unit for each upstream call that
//!   the request may make (an asset list, a download), so one image request spends at most three ([`Charge`]). A
//!   request that runs out of it midway is `429 rate_limited` with `Retry-After`. Search and game lookup spend one
//!   unit on every request (in the routes).
//! - **A hit** is streamed from its file ([`ImageBody::Cached`]): the length is checked against the row first, and
//!   the body goes through the download channel with its stall timeout ([`crate::downloads::stream_body`]), so a hit
//!   never holds the whole image in memory.
//! - **Single-flight.** Concurrent misses of one key share one upstream request: the first one runs it, the others
//!   wait for its result ([`Flights`]). The one that runs it reads the cache once more first, so a request that missed
//!   just before another one stored the row costs no upstream request either.
//! - **Global upstream limit**: one request every [`UPSTREAM_INTERVAL`] (2 a second), for the whole replica. A request
//!   that would wait longer than [`MAX_UPSTREAM_WAIT`] for its turn gets `503 sgdb.busy` with `Retry-After`
//!   ([`UpstreamGate`]).
//! - **Errors**: a failed upstream request is `502 sgdb.upstream_failed`; SGDB's own `429` is `503 sgdb.busy`.
//!
//! The per-user limit (30 a minute, burst 10) is in [`crate::auth::limits`]; the routes are in [`crate::api::sgdb`].
//! [`SgdbProxy::lookup_game`] is the entry point for the catalog. The proxy counts its upstream requests, failures
//! and refusals since the start of this replica ([`SgdbProxy::counters`]) for the admin's status.
//!
//! [ADR 0046]: ../../../docs/decisions/0046-sgdb-proxy-search-and-game-lookup-in-m6.md
//! [ADR 0081]: ../../../docs/decisions/0081-s3-owner-decisions-the-fold-sgdb-images-profile-pictures-avatars-and-the-audit-log-view.md
//! [ADR 0084]: ../../../docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md
//! [cloud.md § SteamGridDB proxy]: ../../../docs/architecture/cloud.md#steamgriddb-proxy

use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use protocol::{MAX_SGDB_ID, SgdbAsset, SgdbAssetKind, SgdbGame};
use serde::{Deserialize, Serialize};
use sgdb::{ApiKey, Asset, AssetKind, Game, ImageFormat, SgdbClient, SgdbError, SgdbSource};
use sqlx::PgPool;
use time::OffsetDateTime;
use tokio::{sync::OnceCell, time::Instant};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::{
    error::ApiError,
    sgdb_images::{self, ImageCache},
};

/// How long a cached answer is served.
pub const CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How long "SGDB does not know this ID" is served.
pub const NOT_FOUND_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// The global upstream limit: one request each interval, 2 a second.
pub const UPSTREAM_INTERVAL: Duration = Duration::from_millis(500);
/// The longest a request waits for its upstream turn before it gets `503 sgdb.busy`.
pub const MAX_UPSTREAM_WAIT: Duration = Duration::from_secs(5);
/// How often the housekeeping deletes old cache rows.
pub const CLEANUP_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// The upstream client of the proxy: HTTPS only, no redirects, a 10 s timeout and a 10 MiB cap on a JSON answer
/// (cloud.md § SteamGridDB proxy). The key's format was checked with the config.
pub fn client(key: &str) -> Result<SgdbClient, SgdbError> {
    let limits = sgdb::Limits {
        connect_timeout: Duration::from_secs(10),
        api_timeout: Duration::from_secs(10),
        download_timeout: Duration::from_secs(10),
        max_api_bytes: 10 * 1024 * 1024,
        max_image_bytes: 10 * 1024 * 1024,
        max_redirects: 0,
    };
    SgdbClient::new(&ApiKey::new(key)?, limits)
}

/// Why a proxy call failed.
#[derive(Debug, Clone)]
pub enum ProxyError {
    /// SGDB does not know the game (cached for a day).
    NotFound,
    /// The upstream limit is full; try again after this long.
    Busy { retry_after: Duration },
    /// SGDB failed or did not answer.
    Upstream,
    /// The input cannot be sent to SGDB (a term with control characters, say).
    InvalidInput,
    /// The cache could not be read or written. The text is for the log.
    Database(Arc<sqlx::Error>),
    /// An image file could not be written or read.
    Storage(Arc<io::Error>),
    /// The user's SGDB limit is spent ([`Charge`]).
    RateLimited { retry_after_secs: u64 },
}

impl From<sqlx::Error> for ProxyError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Arc::new(error))
    }
}

impl From<ProxyError> for ApiError {
    fn from(error: ProxyError) -> Self {
        match error {
            ProxyError::NotFound => ApiError::NotFound,
            ProxyError::Busy { retry_after } => ApiError::SgdbBusy {
                retry_after_secs: whole_secs_up(retry_after),
            },
            ProxyError::Upstream => ApiError::SgdbUpstreamFailed,
            ProxyError::InvalidInput => {
                ApiError::field("term", crate::error::FieldError::InvalidBody)
            }
            ProxyError::Database(error) => {
                ApiError::internal(anyhow::anyhow!("the SGDB cache failed: {error}"))
            }
            ProxyError::Storage(error) => {
                ApiError::internal(anyhow::anyhow!("the SGDB image cache failed: {error}"))
            }
            ProxyError::RateLimited { retry_after_secs } => {
                ApiError::RateLimited { retry_after_secs }
            }
        }
    }
}

fn whole_secs_up(duration: Duration) -> u64 {
    (duration.as_secs() + u64::from(duration.subsec_nanos() > 0)).max(1)
}

/// The answer of [`SgdbProxy::lookup_game`], for the catalog.
#[derive(Debug, Clone)]
pub enum GameLookup {
    Found(SgdbGame),
    /// SGDB does not know the ID.
    NotFound,
    /// The proxy cannot tell now: busy, an upstream failure or a database error. Try again later.
    Unavailable,
}

/// What `sgdb_cache.response` holds: `{"search": […]}`, `{"game": {…}}`, `{"assets": […]}` or the string
/// `"not_found"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Cached {
    Search(Vec<SgdbGame>),
    Game(SgdbGame),
    Assets(Vec<CachedAsset>),
    NotFound,
}

/// The image formats that the proxy keeps and serves ([ADR 0081]): an ICO icon is left out.
///
/// [ADR 0081]: ../../../docs/decisions/0081-s3-owner-decisions-the-fold-sgdb-images-profile-pictures-avatars-and-the-audit-log-view.md
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StoredFormat {
    Png,
    Jpeg,
    Webp,
}

impl StoredFormat {
    /// PNG, JPEG or WebP; `None` for ICO.
    pub fn from_sgdb(format: ImageFormat) -> Option<Self> {
        match format {
            ImageFormat::Png => Some(Self::Png),
            ImageFormat::Jpeg => Some(Self::Jpeg),
            ImageFormat::Webp => Some(Self::Webp),
            ImageFormat::Ico => None,
        }
    }

    fn to_sgdb(self) -> ImageFormat {
        match self {
            Self::Png => ImageFormat::Png,
            Self::Jpeg => ImageFormat::Jpeg,
            Self::Webp => ImageFormat::Webp,
        }
    }

    /// The `format` column of `sgdb_images`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Webp => "webp",
        }
    }

    /// Parses [`StoredFormat::as_str`]'s output.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "png" => Some(Self::Png),
            "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }

    /// The exact `Content-Type`.
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }
}

fn to_sgdb_kind(kind: SgdbAssetKind) -> AssetKind {
    match kind {
        SgdbAssetKind::Icon => AssetKind::Icon,
        SgdbAssetKind::Hero => AssetKind::Hero,
    }
}

/// One asset of a cached list. The URL stays on the server: [`CachedAsset::to_protocol`] leaves it out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedAsset {
    pub id: u64,
    pub kind: SgdbAssetKind,
    pub width: u32,
    pub height: u32,
    pub format: StoredFormat,
    pub score: i64,
    pub url: String,
}

impl CachedAsset {
    /// The asset as listed, or `None` for an ICO or an ID out of range.
    fn from_sgdb(asset: Asset, kind: SgdbAssetKind) -> Option<Self> {
        if asset.id == 0 || asset.id > MAX_SGDB_ID {
            return None;
        }
        Some(Self {
            id: asset.id,
            kind,
            width: asset.width,
            height: asset.height,
            format: StoredFormat::from_sgdb(asset.format)?,
            score: asset.score,
            url: asset.url,
        })
    }

    /// The asset for the `sgdb` crate: its pickers and its download.
    fn to_sgdb(&self, game_id: u64) -> Asset {
        Asset {
            id: self.id,
            game_id,
            kind: to_sgdb_kind(self.kind),
            width: self.width,
            height: self.height,
            format: self.format.to_sgdb(),
            score: self.score,
            url: self.url.clone(),
        }
    }

    /// The answer's shape, without the URL.
    pub fn to_protocol(&self) -> SgdbAsset {
        SgdbAsset {
            id: self.id,
            kind: self.kind,
            width: self.width,
            height: self.height,
            mime: self.format.mime().to_owned(),
        }
    }
}

/// An image to serve: its bytes and the format found in them when it was fetched.
#[derive(Debug)]
pub struct Image {
    pub format: StoredFormat,
    /// The exact length of the body.
    pub len: u64,
    pub body: ImageBody,
}

/// Where the bytes of an [`Image`] come from.
#[derive(Debug)]
pub enum ImageBody {
    /// Fetched by this request (or the single-flight it joined): in memory already.
    Fetched(Bytes),
    /// A hit: the open file, whose length was checked against its row. The route streams it.
    Cached {
        file: tokio::fs::File,
        storage_key: Uuid,
    },
}

/// A downloaded image, shared by the callers of one single-flight.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FetchedImage {
    format: StoredFormat,
    bytes: Bytes,
}

impl From<FetchedImage> for Image {
    fn from(image: FetchedImage) -> Self {
        Self {
            format: image.format,
            len: image.bytes.len() as u64,
            body: ImageBody::Fetched(image.bytes),
        }
    }
}

/// The per-user limit of a request to the asset and image routes ([ADR 0082]): one unit for each miss, that is each
/// upstream call that the request may make (an asset list, a download), spent before it joins the single-flight. A
/// request that finds everything cached costs nothing.
///
/// [ADR 0082]: ../../../docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md
pub struct Charge<'a> {
    check: Box<dyn Fn() -> Result<(), ApiError> + Send + Sync + 'a>,
}

impl<'a> Charge<'a> {
    /// A charge that runs `check` (one unit of the user's limit) on every miss.
    pub fn new(check: impl Fn() -> Result<(), ApiError> + Send + Sync + 'a) -> Self {
        Self {
            check: Box::new(check),
        }
    }

    /// A charge that never refuses, for callers without a user.
    pub fn free() -> Self {
        Self::new(|| Ok(()))
    }

    /// Spends one unit of the limit.
    fn spend(&self) -> Result<(), ProxyError> {
        (self.check)().map_err(|error| match error {
            ApiError::RateLimited { retry_after_secs } => {
                ProxyError::RateLimited { retry_after_secs }
            }
            other => {
                tracing::error!(?other, "the SGDB limit check failed");
                ProxyError::RateLimited {
                    retry_after_secs: 1,
                }
            }
        })
    }
}

/// This replica's upstream counters since its start ([ADR 0084]): what the admin's status shows.
///
/// [ADR 0084]: ../../../docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    /// Requests sent to SGDB: searches, lookups, lists and downloads.
    pub upstream_requests: u64,
    /// Those that failed: no answer, an error status, SGDB's own `429`, or a body that is not allowed. "SGDB does not
    /// know this game" is an answer, not a failure.
    pub upstream_failures: u64,
    /// Requests refused with `503 sgdb.busy` because the global upstream limit was full.
    pub busy_refusals: u64,
    pub last_failure_at: Option<OffsetDateTime>,
}

#[derive(Debug, Default)]
struct Stats {
    requests: AtomicU64,
    failures: AtomicU64,
    busy: AtomicU64,
    last_failure: Mutex<Option<OffsetDateTime>>,
}

impl Stats {
    fn failed(&self) {
        self.failures.fetch_add(1, Ordering::Relaxed);
        *lock(&self.last_failure) = Some(OffsetDateTime::now_utc());
    }
}

/// The global upstream limit: a reservation clock. Each upstream request takes the next free slot; slots are
/// `interval` apart. A request whose slot is more than `max_wait` away takes none and is told how long until it would
/// fit.
#[derive(Debug)]
pub struct UpstreamGate {
    interval: Duration,
    max_wait: Duration,
    next_free: Mutex<Option<Instant>>,
}

impl UpstreamGate {
    pub fn new(interval: Duration, max_wait: Duration) -> Self {
        Self {
            interval,
            max_wait,
            next_free: Mutex::new(None),
        }
    }

    /// Waits for a slot, or refuses with how long until a retry would fit.
    async fn acquire(&self) -> Result<(), ProxyError> {
        let wait = {
            let now = Instant::now();
            let mut next_free = lock(&self.next_free);
            let slot = next_free.map_or(now, |next| next.max(now));
            let wait = slot - now;
            if wait > self.max_wait {
                return Err(ProxyError::Busy {
                    retry_after: wait - self.max_wait,
                });
            }
            *next_free = Some(slot + self.interval);
            wait
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

type Flight<T> = Arc<OnceCell<Result<T, ProxyError>>>;

/// The upstream requests in flight, by cache key.
#[derive(Debug)]
struct Flights<T>(Mutex<HashMap<String, Flight<T>>>);

impl<T> Default for Flights<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<T: Clone> Flights<T> {
    /// Runs `fetch` once for every concurrent caller with the same key; all of them get its result. If the caller
    /// that runs it is dropped, the next waiter runs it.
    async fn run<F>(&self, key: &str, fetch: impl FnOnce() -> F) -> Result<T, ProxyError>
    where
        F: Future<Output = Result<T, ProxyError>>,
    {
        let flight = lock(&self.0)
            .entry(key.to_owned())
            .or_insert_with(|| Arc::new(OnceCell::new()))
            .clone();
        let result = flight.get_or_init(fetch).await.clone();
        // The first caller back removes the finished flight, so the next miss asks again (an error is never kept).
        let mut flights = lock(&self.0);
        if flights
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, &flight))
        {
            flights.remove(key);
        }
        result
    }
}

/// The proxy: the upstream, the cache, the image cache, the flights, the upstream limit and the counters. One per
/// replica.
pub struct SgdbProxy {
    upstream: Arc<dyn SgdbSource>,
    db: PgPool,
    images: ImageCache,
    flights: Flights<Cached>,
    /// `None`: the leader found the image cached after all; the callers open the file themselves.
    image_flights: Flights<Option<FetchedImage>>,
    gate: UpstreamGate,
    stats: Stats,
}

impl std::fmt::Debug for SgdbProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SgdbProxy")
            .field("gate", &self.gate)
            .finish_non_exhaustive()
    }
}

impl SgdbProxy {
    pub fn new(db: PgPool, upstream: Arc<dyn SgdbSource>, images: ImageCache) -> Self {
        Self::with_gate(
            db,
            upstream,
            images,
            UpstreamGate::new(UPSTREAM_INTERVAL, MAX_UPSTREAM_WAIT),
        )
    }

    /// The proxy with another upstream limit, for tests.
    pub fn with_gate(
        db: PgPool,
        upstream: Arc<dyn SgdbSource>,
        images: ImageCache,
        gate: UpstreamGate,
    ) -> Self {
        Self {
            upstream,
            db,
            images,
            flights: Flights::default(),
            image_flights: Flights::default(),
            gate,
            stats: Stats::default(),
        }
    }

    /// This replica's upstream counters since its start.
    pub fn counters(&self) -> Counters {
        Counters {
            upstream_requests: self.stats.requests.load(Ordering::Relaxed),
            upstream_failures: self.stats.failures.load(Ordering::Relaxed),
            busy_refusals: self.stats.busy.load(Ordering::Relaxed),
            last_failure_at: *lock(&self.stats.last_failure),
        }
    }

    /// Searches SGDB by name. `term` is already 1 to 100 characters after trim.
    pub async fn search(&self, term: &str) -> Result<Vec<SgdbGame>, ProxyError> {
        let term = normalize_term(term);
        let key = format!("search:{term}");
        match self
            .cached_or_fetch(&key, None, || async {
                Ok(Cached::Search(
                    self.upstream
                        .search(&term)
                        .await
                        .map_err(upstream_error)?
                        .into_iter()
                        .filter_map(to_protocol)
                        .collect(),
                ))
            })
            .await?
        {
            Cached::Search(games) => Ok(games),
            other => Err(unexpected(&key, &other)),
        }
    }

    /// One SGDB game. An ID of 0 or above [`MAX_SGDB_ID`] is [`ProxyError::NotFound`] without a request.
    pub async fn game(&self, id: u64) -> Result<SgdbGame, ProxyError> {
        if id == 0 || id > MAX_SGDB_ID {
            return Err(ProxyError::NotFound);
        }
        let key = format!("game:{id}");
        let found = self
            .cached_or_fetch(&key, None, || async {
                match self.upstream.game(id).await {
                    Ok(game) => Ok(to_protocol(game).map_or(Cached::NotFound, Cached::Game)),
                    Err(SgdbError::NotFound) => Ok(Cached::NotFound),
                    Err(error) => Err(upstream_error(error)),
                }
            })
            .await?;
        match found {
            Cached::Game(game) => Ok(game),
            Cached::NotFound => Err(ProxyError::NotFound),
            other => Err(unexpected(&key, &other)),
        }
    }

    /// The catalog's check of an SGDB ID ([ADR 0045]): found, not found, or no answer now.
    ///
    /// [ADR 0045]: ../../../docs/decisions/0045-game-identity-and-mapping.md
    pub async fn lookup_game(&self, id: u64) -> GameLookup {
        match self.game(id).await {
            Ok(game) => GameLookup::Found(game),
            Err(ProxyError::NotFound) => GameLookup::NotFound,
            Err(error) => {
                tracing::warn!(id, ?error, "cannot look an SGDB game up");
                GameLookup::Unavailable
            }
        }
    }

    /// The cached answer of `key`, or `fetch`'s through single-flight and the upstream limit. A miss spends
    /// `charge` first, when there is one.
    async fn cached_or_fetch<F>(
        &self,
        key: &str,
        charge: Option<&Charge<'_>>,
        fetch: impl FnOnce() -> F,
    ) -> Result<Cached, ProxyError>
    where
        F: Future<Output = Result<Cached, ProxyError>>,
    {
        if let Some(cached) = self.read_cache(key).await? {
            return Ok(cached);
        }
        if let Some(charge) = charge {
            charge.spend()?;
        }
        self.flights
            .run(key, || async {
                if let Some(cached) = self.read_cache(key).await? {
                    return Ok(cached);
                }
                let fresh = self.upstream_call(fetch).await?;
                self.write_cache(key, &fresh).await?;
                Ok(fresh)
            })
            .await
    }

    /// One upstream request: a turn of the upstream limit, then `call`, counted.
    async fn upstream_call<T, F>(&self, call: impl FnOnce() -> F) -> Result<T, ProxyError>
    where
        F: Future<Output = Result<T, ProxyError>>,
    {
        if let Err(error) = self.gate.acquire().await {
            self.stats.busy.fetch_add(1, Ordering::Relaxed);
            return Err(error);
        }
        self.stats.requests.fetch_add(1, Ordering::Relaxed);
        let result = call().await;
        if result.is_err() {
            self.stats.failed();
        }
        result
    }

    /// The PNG, JPEG and WebP assets of one kind of an SGDB game, in SGDB's order. An ID of 0 or above
    /// [`MAX_SGDB_ID`], or a game that SGDB does not know, is [`ProxyError::NotFound`].
    pub async fn assets(
        &self,
        sgdb_id: u64,
        kind: SgdbAssetKind,
        charge: &Charge<'_>,
    ) -> Result<Vec<CachedAsset>, ProxyError> {
        if sgdb_id == 0 || sgdb_id > MAX_SGDB_ID {
            return Err(ProxyError::NotFound);
        }
        let key = format!("assets:{sgdb_id}:{}", kind.as_str());
        let found = self
            .cached_or_fetch(&key, Some(charge), || async {
                match self.upstream.assets(sgdb_id, to_sgdb_kind(kind)).await {
                    Ok(assets) => Ok(Cached::Assets(
                        assets
                            .into_iter()
                            .filter(|asset| asset.kind == to_sgdb_kind(kind))
                            .filter_map(|asset| CachedAsset::from_sgdb(asset, kind))
                            .collect(),
                    )),
                    Err(SgdbError::NotFound) => Ok(Cached::NotFound),
                    Err(error) => Err(upstream_error(error)),
                }
            })
            .await?;
        match found {
            Cached::Assets(assets) => Ok(assets),
            Cached::NotFound => Err(ProxyError::NotFound),
            other => Err(unexpected(&key, &other)),
        }
    }

    /// The image of an asset of an SGDB game. The asset is found in the game's cached lists, icons first, then heroes
    /// (a list that is not cached is fetched); an asset in neither is [`ProxyError::NotFound`], without a download.
    pub async fn image(
        &self,
        sgdb_id: u64,
        asset_id: u64,
        charge: &Charge<'_>,
    ) -> Result<Image, ProxyError> {
        if sgdb_id == 0 || sgdb_id > MAX_SGDB_ID || asset_id == 0 || asset_id > MAX_SGDB_ID {
            return Err(ProxyError::NotFound);
        }
        if let Some(hit) = self.cached_image(sgdb_id, asset_id).await? {
            return Ok(hit);
        }
        let mut found = None;
        for kind in [SgdbAssetKind::Icon, SgdbAssetKind::Hero] {
            found = self
                .assets(sgdb_id, kind, charge)
                .await?
                .into_iter()
                .find(|asset| asset.id == asset_id);
            if found.is_some() {
                break;
            }
        }
        let asset = found.ok_or(ProxyError::NotFound)?;
        self.fetch_image(sgdb_id, &asset, charge).await
    }

    /// The best image of a kind of an SGDB game ([`sgdb::best_icon`], [`sgdb::best_hero`]); a game without an asset of
    /// the kind is [`ProxyError::NotFound`].
    pub async fn best_image(
        &self,
        sgdb_id: u64,
        kind: SgdbAssetKind,
        charge: &Charge<'_>,
    ) -> Result<Image, ProxyError> {
        let assets = self.assets(sgdb_id, kind, charge).await?;
        let listed: Vec<Asset> = assets.iter().map(|asset| asset.to_sgdb(sgdb_id)).collect();
        let best = match kind {
            SgdbAssetKind::Icon => sgdb::best_icon(&listed),
            SgdbAssetKind::Hero => sgdb::best_hero(&listed),
        }
        .ok_or(ProxyError::NotFound)?;
        let asset = assets
            .iter()
            .find(|asset| asset.id == best.id)
            .ok_or(ProxyError::NotFound)?;
        if let Some(hit) = self.cached_image(sgdb_id, asset.id).await? {
            return Ok(hit);
        }
        self.fetch_image(sgdb_id, asset, charge).await
    }

    /// The cached image of an asset of this game, if its row is within the TTL and its file has the row's length: the
    /// file is opened, not read ([`ImageBody::Cached`]). Sets
    /// `last_used_at` when it is more than [`sgdb_images::TOUCH_AFTER`] old. A row whose file is missing or of
    /// another size is deleted, so the miss that follows can store the image again.
    async fn cached_image(&self, sgdb_id: u64, asset_id: u64) -> Result<Option<Image>, ProxyError> {
        let row: Option<(String, i64, Uuid, bool)> = sqlx::query_as(
            "SELECT format, size_bytes, storage_key, last_used_at < now() - make_interval(secs => $4)
             FROM sgdb_images
             WHERE asset_id = $1 AND sgdb_game_id = $2 AND fetched_at > now() - make_interval(secs => $3)",
        )
        .bind(db_id(asset_id))
        .bind(db_id(sgdb_id))
        .bind(CACHE_TTL.as_secs_f64())
        .bind(sgdb_images::TOUCH_AFTER.as_secs_f64())
        .fetch_optional(&self.db)
        .await?;
        let Some((format, size, storage_key, touch)) = row else {
            return Ok(None);
        };
        let Some(format) = StoredFormat::parse(&format) else {
            return Ok(None);
        };
        let size = u64::try_from(size).unwrap_or(0);
        let file = match self.images.files.open_image(storage_key, size).await {
            Ok(file) => file,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                ) =>
            {
                tracing::warn!(
                    asset_id,
                    %storage_key,
                    error = format!("{error:#}"),
                    "an SGDB image file is missing or damaged; fetching it again"
                );
                sqlx::query("DELETE FROM sgdb_images WHERE asset_id = $1 AND storage_key = $2")
                    .bind(db_id(asset_id))
                    .bind(storage_key)
                    .execute(&self.db)
                    .await?;
                return Ok(None);
            }
            Err(error) => return Err(ProxyError::Storage(Arc::new(error))),
        };
        if touch {
            sqlx::query(
                "UPDATE sgdb_images SET last_used_at = now()
                 WHERE asset_id = $1 AND last_used_at < now() - make_interval(secs => $2)",
            )
            .bind(db_id(asset_id))
            .bind(sgdb_images::TOUCH_AFTER.as_secs_f64())
            .execute(&self.db)
            .await?;
        }
        Ok(Some(Image {
            format,
            len: size,
            body: ImageBody::Cached { file, storage_key },
        }))
    }

    /// A miss: spends one unit of `charge`, then fetches the image through single-flight per asset ID and the upstream
    /// limit, stores it and evicts when the cache is over its cap.
    async fn fetch_image(
        &self,
        sgdb_id: u64,
        asset: &CachedAsset,
        charge: &Charge<'_>,
    ) -> Result<Image, ProxyError> {
        charge.spend()?;
        let fetched = self
            .image_flights
            .run(&format!("image:{}", asset.id), || async {
                if self.cached_image(sgdb_id, asset.id).await?.is_some() {
                    // Another request stored it meanwhile; every caller opens the file itself.
                    return Ok(None);
                }
                let listed = asset.to_sgdb(sgdb_id);
                let image = self
                    .upstream_call(|| async {
                        let downloaded = self
                            .upstream
                            .download(&listed)
                            .await
                            .map_err(upstream_error)?;
                        let Some(format) = StoredFormat::from_sgdb(downloaded.format) else {
                            tracing::warn!(
                                asset_id = asset.id,
                                "SGDB sent an ICO image; it is not served"
                            );
                            return Err(ProxyError::Upstream);
                        };
                        if downloaded.bytes.len() as u64 > sgdb_images::MAX_IMAGE_BYTES {
                            return Err(ProxyError::Upstream);
                        }
                        Ok(FetchedImage {
                            format,
                            bytes: Bytes::from(downloaded.bytes),
                        })
                    })
                    .await?;
                if self.store_image(sgdb_id, asset, &image).await? {
                    self.evict_if_full().await;
                }
                Ok(Some(image))
            })
            .await?;
        match fetched {
            Some(image) => Ok(image.into()),
            // Evicted again between the two reads: rare; the client may try again.
            None => self
                .cached_image(sgdb_id, asset.id)
                .await?
                .ok_or(ProxyError::Upstream),
        }
    }

    /// Writes the file and its row. A fresh row that another replica inserted first wins, and the new file is
    /// deleted; a row past the TTL is replaced, and its old file deleted after the commit. `true` when this call's
    /// row went in.
    async fn store_image(
        &self,
        sgdb_id: u64,
        asset: &CachedAsset,
        image: &FetchedImage,
    ) -> Result<bool, ProxyError> {
        let files = &self.images.files;
        let storage_key = files
            .write(image.bytes.clone())
            .await
            .map_err(|error| ProxyError::Storage(Arc::new(error)))?;
        let stored = self.insert_row(sgdb_id, asset, image, storage_key).await;
        match stored {
            Ok(Stored::Inserted { replaced }) => {
                if let Some(old) = replaced {
                    files.delete_all(&[old]).await;
                }
                Ok(true)
            }
            Ok(Stored::Lost) => {
                files.delete_all(&[storage_key]).await;
                Ok(false)
            }
            Err(error) => {
                files.delete_all(&[storage_key]).await;
                Err(error.into())
            }
        }
    }

    async fn insert_row(
        &self,
        sgdb_id: u64,
        asset: &CachedAsset,
        image: &FetchedImage,
        storage_key: Uuid,
    ) -> Result<Stored, sqlx::Error> {
        let mut tx = self.db.begin().await?;
        let existing: Option<(Uuid, bool)> = sqlx::query_as(
            "SELECT storage_key, fetched_at > now() - make_interval(secs => $2)
             FROM sgdb_images WHERE asset_id = $1 FOR UPDATE",
        )
        .bind(db_id(asset.id))
        .bind(CACHE_TTL.as_secs_f64())
        .fetch_optional(&mut *tx)
        .await?;
        let size = i64::try_from(image.bytes.len()).unwrap_or(i64::MAX);
        let stored = match existing {
            Some((_, true)) => Stored::Lost,
            Some((old, false)) => {
                sqlx::query(
                    "UPDATE sgdb_images SET sgdb_game_id = $2, kind = $3, format = $4, size_bytes = $5,
                            storage_key = $6, fetched_at = now(), last_used_at = now()
                     WHERE asset_id = $1",
                )
                .bind(db_id(asset.id))
                .bind(db_id(sgdb_id))
                .bind(asset.kind.as_str())
                .bind(image.format.as_str())
                .bind(size)
                .bind(storage_key)
                .execute(&mut *tx)
                .await?;
                Stored::Inserted {
                    replaced: Some(old),
                }
            }
            None => {
                let inserted = sqlx::query(
                    "INSERT INTO sgdb_images
                         (asset_id, sgdb_game_id, kind, format, size_bytes, storage_key, fetched_at, last_used_at)
                     VALUES ($1, $2, $3, $4, $5, $6, now(), now())
                     ON CONFLICT (asset_id) DO NOTHING",
                )
                .bind(db_id(asset.id))
                .bind(db_id(sgdb_id))
                .bind(asset.kind.as_str())
                .bind(image.format.as_str())
                .bind(size)
                .bind(storage_key)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if inserted == 1 {
                    Stored::Inserted { replaced: None }
                } else {
                    Stored::Lost
                }
            }
        };
        tx.commit().await?;
        Ok(stored)
    }

    /// Evicts when the total is over the cap. A failure is logged: the hourly job tries again.
    async fn evict_if_full(&self) {
        let over = match sgdb_images::total_bytes(&self.db).await {
            Ok(total) => total > self.images.cap_bytes,
            Err(error) => {
                tracing::warn!(
                    error = format!("{error:#}"),
                    "cannot sum the SGDB image cache"
                );
                return;
            }
        };
        if over {
            match sgdb_images::evict(&self.db, &self.images).await {
                Ok(report) => tracing::info!(
                    rows = report.rows,
                    bytes = report.bytes,
                    "evicted SGDB images"
                ),
                Err(error) => {
                    tracing::warn!(error = format!("{error:#}"), "cannot evict SGDB images");
                }
            }
        }
    }

    async fn read_cache(&self, key: &str) -> Result<Option<Cached>, ProxyError> {
        let value: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT response FROM sgdb_cache
             WHERE cache_key = $1
               AND fetched_at > now() - make_interval(secs => CASE WHEN response = to_jsonb('not_found'::text) THEN $3 ELSE $2 END)",
        )
        .bind(key)
        .bind(CACHE_TTL.as_secs_f64())
        .bind(NOT_FOUND_TTL.as_secs_f64())
        .fetch_optional(&self.db)
        .await?;
        // A row that does not parse (an older format) counts as a miss and is replaced.
        Ok(value.and_then(|value| serde_json::from_value(value).ok()))
    }

    async fn write_cache(&self, key: &str, value: &Cached) -> Result<(), ProxyError> {
        let json = serde_json::to_value(value).map_err(|error| {
            ProxyError::Database(Arc::new(sqlx::Error::Encode(Box::new(error))))
        })?;
        sqlx::query(
            "INSERT INTO sgdb_cache (cache_key, response, fetched_at) VALUES ($1, $2, now())
             ON CONFLICT (cache_key) DO UPDATE SET response = EXCLUDED.response, fetched_at = EXCLUDED.fetched_at",
        )
        .bind(key)
        .bind(json)
        .execute(&self.db)
        .await?;
        Ok(())
    }
}

/// What [`SgdbProxy::insert_row`] did.
enum Stored {
    /// This call's row went in; `replaced` is the storage key of the row past the TTL that it replaced.
    Inserted { replaced: Option<Uuid> },
    /// A fresh row was there first.
    Lost,
}

/// An SGDB ID for a `bigint` column. IDs are checked to be at most [`MAX_SGDB_ID`] first.
fn db_id(id: u64) -> i64 {
    i64::try_from(id).unwrap_or(i64::MAX)
}

/// The cache key form of a term: trimmed, NFKC, lower-cased.
pub fn normalize_term(term: &str) -> String {
    term.trim().nfkc().collect::<String>().to_lowercase()
}

fn upstream_error(error: SgdbError) -> ProxyError {
    match error {
        SgdbError::RateLimited { retry_after } => {
            tracing::warn!("SteamGridDB rate-limited the proxy");
            ProxyError::Busy {
                retry_after: retry_after.unwrap_or(Duration::from_secs(60)),
            }
        }
        SgdbError::InvalidInput { .. } => ProxyError::InvalidInput,
        error => {
            tracing::warn!(code = error.code(), "a SteamGridDB request failed");
            ProxyError::Upstream
        }
    }
}

fn unexpected(key: &str, value: &Cached) -> ProxyError {
    tracing::error!(key, ?value, "the SGDB cache holds the wrong kind of answer");
    ProxyError::Upstream
}

/// SGDB's game in the answer's shape. An ID above [`MAX_SGDB_ID`] cannot be sent to the web UI and is left out.
fn to_protocol(game: Game) -> Option<SgdbGame> {
    if game.id == 0 || game.id > MAX_SGDB_ID {
        return None;
    }
    Some(SgdbGame {
        id: game.id,
        name: game.name,
        release_year: game
            .release_date
            .and_then(|secs| OffsetDateTime::from_unix_timestamp(secs).ok())
            .map(OffsetDateTime::year),
        verified: game.verified,
    })
}

/// Deletes the cache rows past their TTL. Returns how many.
pub async fn cleanup(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "DELETE FROM sgdb_cache
         WHERE fetched_at <= now() - make_interval(secs => $1)
            OR (response = to_jsonb('not_found'::text) AND fetched_at <= now() - make_interval(secs => $2))",
    )
    .bind(CACHE_TTL.as_secs_f64())
    .bind(NOT_FOUND_TTL.as_secs_f64())
    .execute(pool)
    .await?
    .rows_affected())
}

/// Runs [`cleanup`] every [`CLEANUP_INTERVAL`], the first time at once. `main` aborts it at shutdown.
pub fn spawn_cleanup(pool: PgPool) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(CLEANUP_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            match cleanup(&pool).await {
                Ok(rows) => tracing::debug!(rows, "deleted old SGDB cache rows"),
                Err(error) => {
                    tracing::warn!(
                        error = format!("{error:#}"),
                        "cannot delete old SGDB cache rows"
                    );
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_are_trimmed_nfkc_and_lower_cased() {
        assert_eq!(normalize_term("  Hades II "), "hades ii");
        assert_eq!(normalize_term("ＨＡＤＥＳ"), "hades");
        assert_eq!(normalize_term("ﬁnal"), "final");
    }

    #[test]
    fn games_map_to_the_answer_shape() {
        let game = Game {
            id: 5,
            name: "Hades".to_owned(),
            verified: true,
            release_date: Some(1_600_387_200),
        };
        assert_eq!(
            to_protocol(game.clone()),
            Some(SgdbGame {
                id: 5,
                name: "Hades".to_owned(),
                release_year: Some(2020),
                verified: true
            })
        );
        assert_eq!(
            to_protocol(Game {
                id: MAX_SGDB_ID + 1,
                ..game.clone()
            }),
            None
        );
        assert_eq!(
            to_protocol(Game {
                release_date: None,
                ..game
            })
            .unwrap()
            .release_year,
            None
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_gate_spaces_requests_and_refuses_a_long_wait() {
        let gate = UpstreamGate::new(Duration::from_secs(2), Duration::from_secs(5));
        let start = Instant::now();
        // Slots at 0, 2 and 4 s; the fourth would wait 6 s, 1 s more than allowed.
        let (a, b, c, d) = tokio::join!(
            gate.acquire(),
            gate.acquire(),
            gate.acquire(),
            gate.acquire()
        );
        a.unwrap();
        b.unwrap();
        c.unwrap();
        match d {
            Err(ProxyError::Busy { retry_after }) => {
                assert_eq!(retry_after, Duration::from_secs(1))
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(start.elapsed(), Duration::from_secs(4));
        // At 4 s the next slot is 6 s: 2 s away.
        gate.acquire().await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(6));
    }
}
