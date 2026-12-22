//! Cloud server: auth, RBAC, storage, sync API, presence, SGDB proxy, and the web UI.
//!
//! [`Config`] reads the settings, [`db`] opens the pool and runs the migrations, and [`app`] builds the router.
//! `main.rs` puts them together. [`healthcheck`] is the check that the `healthcheck` subcommand runs.

pub mod api;
pub mod assets;
pub mod audit;
pub mod audit_view;
pub mod auth;
#[cfg(test)]
mod bindings;
pub mod bootstrap;
pub mod catalog;
pub mod config;
pub mod db;
pub mod deletion;
pub mod devices;
pub mod downloads;
pub mod error;
pub mod games;
pub mod gc;
pub mod hardening;
pub mod healthcheck;
pub mod invites;
pub mod jobs;
pub mod oauth;
pub mod pictures;
pub mod presence;
pub mod privacy;
pub mod public;
pub mod request_context;
pub mod reset_password;
pub mod retention;
pub mod rollup;
pub mod server;
pub mod settings;
pub mod sgdb_images;
pub mod sgdb_proxy;
pub mod slots;
pub mod stats;
pub mod storage;
#[cfg(test)]
mod testing;
pub mod uploads;
pub mod users;
mod web;

use std::sync::{Arc, atomic::AtomicBool};

use axum::{
    Router,
    extract::{DefaultBodyLimit, FromRef},
    http::{Request, StatusCode},
    middleware,
    routing::{get, post},
};
use sqlx::PgPool;
use tower_http::{
    timeout::{RequestBodyTimeoutLayer, TimeoutLayer},
    trace::{DefaultOnResponse, TraceLayer},
};
use tracing::Level;

pub use assets::{Asset, AssetSource, Embedded};
pub use auth::{Hasher, limits::Limits};
pub use config::{Config, ConfigError};
pub use error::ApiError;
pub use storage::{BlobStore, LocalBlobStore};

/// What every handler can reach. Cheap to clone.
#[derive(Clone)]
pub struct AppState {
    db: PgPool,
    config: Arc<Config>,
    hasher: Arc<Hasher>,
    limits: Arc<Limits>,
    assets: web::SharedAssets,
    /// The files of blobs and uploads: a [`LocalBlobStore`] on `GTT_DATA_DIR` ([`storage`]).
    blobs: Arc<dyn BlobStore>,
    /// The chunk slots of this replica ([`slots::Slots::chunks`]).
    chunk_slots: Arc<slots::Slots>,
    /// The commit slots of this replica ([`slots::Slots::commits`]).
    commit_slots: Arc<slots::Slots>,
    /// The slots of the stats over a range on this replica ([`slots::Slots::stats`]).
    stats_slots: Arc<slots::Slots>,
    /// The archive download slots of this replica ([`downloads::DownloadSlots`]).
    download_slots: Arc<downloads::DownloadSlots>,
    /// The blob download slots of this replica ([`downloads::DownloadSlots::blobs`]).
    blob_download_slots: Arc<downloads::DownloadSlots>,
    /// The audit export slot of this replica: one export at once per admin ([`downloads::DownloadSlots::new`]).
    audit_export_slots: Arc<downloads::DownloadSlots>,
    /// The SGDB proxy, when the server has a key ([`AppState::with_sgdb`]).
    sgdb: Option<Arc<sgdb_proxy::SgdbProxy>>,
    /// The SGDB image cache on the data volume ([`sgdb_images`]), with or without a key: its eviction and sweep run
    /// either way.
    sgdb_images: sgdb_images::ImageCache,
    /// Set once the warning about forwarding headers from an untrusted peer was logged ([`request_context`]).
    proxy_warning_sent: Arc<AtomicBool>,
    /// Presence on this replica: the broadcast channel of the feed, its listener and the stream slots ([`presence`]).
    presence: presence::PresenceHub,
    /// The ranking sums of this replica ([`public::cache`]).
    rankings: Arc<public::cache::RankingCache>,
    /// The profile picture files on `GTT_DATA_DIR` ([`pictures::store`]).
    pictures: pictures::PictureStore,
    /// The picture conversion slots of this replica ([`pictures::ConversionSlots`]).
    picture_slots: Arc<pictures::ConversionSlots>,
}

impl AppState {
    /// `assets` is where the web UI files come from: [`Embedded`] in production, a fake in tests. `blobs` is the blob
    /// store: in production the [`LocalBlobStore`] that `main` opened on `config.data_dir`, in tests one in a temp
    /// folder. The rate limits start empty, on the monotonic clock; `main` also starts their pruner
    /// ([`AppState::spawn_housekeeping`]). The profile pictures live on `config.data_dir` too, in the folders that the
    /// blob store's start-up check made ([`pictures::store`]).
    pub fn new(
        db: PgPool,
        config: Config,
        hasher: Arc<Hasher>,
        assets: impl AssetSource,
        blobs: Arc<dyn BlobStore>,
    ) -> Self {
        let pictures = pictures::PictureStore::new(&config.data_dir);
        let sgdb_images =
            sgdb_images::ImageCache::new(&config.data_dir, config.sgdb_cache_max_bytes);
        let stats_slots = slots::Slots::stats(config.db_max_connections);
        Self {
            db,
            config: Arc::new(config),
            hasher,
            limits: Arc::new(Limits::default()),
            assets: Arc::new(assets),
            blobs,
            chunk_slots: Arc::new(slots::Slots::chunks()),
            commit_slots: Arc::new(slots::Slots::commits()),
            stats_slots: Arc::new(stats_slots),
            download_slots: Arc::default(),
            blob_download_slots: Arc::new(downloads::DownloadSlots::blobs()),
            audit_export_slots: Arc::new(downloads::DownloadSlots::new(
                audit_view::EXPORTS_PER_ADMIN,
            )),
            sgdb: None,
            sgdb_images,
            proxy_warning_sent: Arc::default(),
            presence: presence::PresenceHub::default(),
            rankings: Arc::default(),
            pictures,
            picture_slots: Arc::default(),
        }
    }

    /// Turns the SGDB proxy on with this upstream: `main` passes [`sgdb_proxy::client`] when `GTT_SGDB_API_KEY` is
    /// set, tests a fake.
    pub fn with_sgdb(self, upstream: Arc<dyn sgdb::SgdbSource>) -> Self {
        let proxy = sgdb_proxy::SgdbProxy::new(self.db.clone(), upstream, self.sgdb_images.clone());
        self.with_sgdb_proxy(proxy)
    }

    /// Turns the SGDB proxy on with this proxy, for tests that set its upstream limit.
    pub fn with_sgdb_proxy(mut self, proxy: sgdb_proxy::SgdbProxy) -> Self {
        self.sgdb = Some(Arc::new(proxy));
        self
    }

    /// The SGDB proxy, if it is on.
    pub fn sgdb(&self) -> Option<&Arc<sgdb_proxy::SgdbProxy>> {
        self.sgdb.as_ref()
    }

    /// The SGDB image cache.
    pub fn sgdb_images(&self) -> &sgdb_images::ImageCache {
        &self.sgdb_images
    }

    /// Starts the background work of this state: pruning the rate limits every minute, deleting expired grace rows
    /// and authorization codes every 10 minutes ([`oauth::spawn_cleanup`]), expiring uploads every 10 minutes
    /// ([`uploads::spawn_expiry`], under its job lock, [`jobs`]), the admin unlocks that expired a day ago every 10
    /// minutes, the trash purge and blob GC hourly, retention daily and the orphan sweep daily (each under its own
    /// job lock, [`gc`], [`retention`]), old SGDB cache rows daily
    /// ([`sgdb_proxy::spawn_cleanup`]), the SGDB image eviction hourly ([`sgdb_images::spawn_eviction`]), and, with the proxy on, checking unverified catalog games hourly
    /// ([`games::spawn_verifier`]). Also the presence listener ([`presence::PresenceHub::spawn_listener`]) and the
    /// stale live sessions every minute ([`presence::spawn_stale`], under its job lock), and the purge of deleted users
    /// hourly ([`deletion::spawn_purge`], under its job lock). `main` aborts them at shutdown.
    pub fn spawn_housekeeping(&self) -> Housekeeping {
        let mut tasks = vec![
            self.presence.spawn_listener(&self.db),
            presence::spawn_stale(self.db.clone()),
            auth::limits::spawn_pruner(&self.limits),
            oauth::spawn_cleanup(self.db.clone()),
            uploads::spawn_expiry(self.db.clone(), self.blobs.clone()),
            gc::spawn_unlock_cleanup(self.db.clone()),
            gc::spawn_purge_and_gc(
                self.db.clone(),
                self.blobs.clone(),
                self.config.trash_retention_days,
            ),
            retention::spawn_daily(self.db.clone()),
            gc::spawn_orphan_sweep(
                self.db.clone(),
                self.blobs.clone(),
                self.pictures.clone(),
                self.sgdb_images.files.clone(),
            ),
            sgdb_proxy::spawn_cleanup(self.db.clone()),
            sgdb_images::spawn_eviction(self.db.clone(), self.sgdb_images.clone()),
            deletion::spawn_purge(
                self.db.clone(),
                self.blobs.clone(),
                self.pictures.clone(),
                self.config.trash_retention_days,
            ),
        ];
        if let Some(proxy) = &self.sgdb {
            tasks.push(games::spawn_verifier(self.db.clone(), proxy.clone()));
        }
        Housekeeping(tasks)
    }

    /// Replaces the rate limits, for tests that move their clock.
    #[cfg(test)]
    pub(crate) fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = Arc::new(limits);
        self
    }

    /// Replaces the chunk slots, for tests that fill them.
    #[cfg(test)]
    pub(crate) fn with_chunk_slots(mut self, slots: slots::Slots) -> Self {
        self.chunk_slots = Arc::new(slots);
        self
    }

    /// Replaces the presence hub, for tests that shorten the stream timings or lower its limits.
    #[cfg(test)]
    pub(crate) fn with_presence(mut self, settings: presence::StreamSettings) -> Self {
        self.presence = presence::PresenceHub::new(settings);
        self
    }

    /// Replaces the ranking cache, for tests that move its clock.
    #[cfg(test)]
    pub(crate) fn with_rankings(mut self, cache: public::cache::RankingCache) -> Self {
        self.rankings = Arc::new(cache);
        self
    }

    /// The ranking cache of this replica.
    pub fn rankings(&self) -> &public::cache::RankingCache {
        &self.rankings
    }

    /// The presence hub of this replica.
    pub fn presence(&self) -> &presence::PresenceHub {
        &self.presence
    }

    /// The chunk slots of this replica.
    pub fn chunk_slots(&self) -> &slots::Slots {
        &self.chunk_slots
    }

    /// Replaces the commit slots, for tests that fill them.
    #[cfg(test)]
    pub(crate) fn with_commit_slots(mut self, slots: slots::Slots) -> Self {
        self.commit_slots = Arc::new(slots);
        self
    }

    /// The commit slots of this replica.
    pub fn commit_slots(&self) -> &slots::Slots {
        &self.commit_slots
    }

    /// Replaces the slots of the stats over a range, for tests that fill them.
    #[cfg(test)]
    pub(crate) fn with_stats_slots(mut self, slots: slots::Slots) -> Self {
        self.stats_slots = Arc::new(slots);
        self
    }

    /// The slots of the stats over a range of this replica.
    pub fn stats_slots(&self) -> &slots::Slots {
        &self.stats_slots
    }

    /// Replaces the archive download slots, for tests that change the limit.
    #[cfg(test)]
    pub(crate) fn with_download_slots(mut self, slots: downloads::DownloadSlots) -> Self {
        self.download_slots = Arc::new(slots);
        self
    }

    /// The archive download slots of this replica.
    pub fn download_slots(&self) -> &downloads::DownloadSlots {
        &self.download_slots
    }

    /// Replaces the blob download slots, for tests that change the limit.
    #[cfg(test)]
    pub(crate) fn with_blob_download_slots(mut self, slots: downloads::DownloadSlots) -> Self {
        self.blob_download_slots = Arc::new(slots);
        self
    }

    /// The audit export slots of this replica.
    pub fn audit_export_slots(&self) -> &downloads::DownloadSlots {
        &self.audit_export_slots
    }

    /// The blob download slots of this replica.
    pub fn blob_download_slots(&self) -> &downloads::DownloadSlots {
        &self.blob_download_slots
    }

    /// Replaces the picture conversion slots, for tests that fill them or shorten their timeouts.
    #[cfg(test)]
    pub(crate) fn with_picture_slots(mut self, slots: pictures::ConversionSlots) -> Self {
        self.picture_slots = Arc::new(slots);
        self
    }

    /// The picture conversion slots of this replica.
    pub fn picture_slots(&self) -> &pictures::ConversionSlots {
        &self.picture_slots
    }

    /// The profile picture files.
    pub fn pictures(&self) -> &pictures::PictureStore {
        &self.pictures
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn hasher(&self) -> &Hasher {
        &self.hasher
    }

    pub fn db(&self) -> &PgPool {
        &self.db
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The blob store.
    pub fn blobs(&self) -> &Arc<dyn BlobStore> {
        &self.blobs
    }

    pub(crate) fn proxy_warning_sent(&self) -> &AtomicBool {
        &self.proxy_warning_sent
    }
}

/// The background tasks of [`AppState::spawn_housekeeping`].
#[derive(Debug)]
pub struct Housekeeping(Vec<tokio::task::JoinHandle<()>>);

impl Housekeeping {
    /// Stops every task.
    pub fn abort(&self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

impl FromRef<AppState> for PgPool {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}

impl FromRef<AppState> for Arc<Config> {
    fn from_ref(state: &AppState) -> Self {
        state.config.clone()
    }
}

impl FromRef<AppState> for web::SharedAssets {
    fn from_ref(state: &AppState) -> Self {
        state.assets.clone()
    }
}

/// Builds the router.
pub fn app(state: AppState) -> Router {
    // The request log has the method and path only. A query string can carry a secret (for example the setup token).
    let trace = TraceLayer::new_for_http()
        .make_span_with(|request: &Request<_>| {
            tracing::info_span!(
                "request",
                method = %request.method(),
                path = request.uri().path(),
            )
        })
        .on_response(DefaultOnResponse::new().level(Level::INFO));

    // The layers, from the outside in. axum runs the last `.layer` first.
    //
    // 1. trace: the request span (method and path).
    // 2. request context: the client IP and the TLS status ([ADR 0039]), which every layer below needs. It is the
    //    outermost of ours, so the security headers and the JSON 413 cover every response, also the 413 and 429
    //    that the layers below answer without a handler.
    // 3. request timeout, 30 s ([ADR 0042]): a plain 408 that 2 turns into `408 request.timeout`.
    // 4. general rate limiter: cheap, and before anything reads a body, so a flood (also of oversized bodies) is
    //    refused at once. It needs the client IP from 2.
    // 5. body timeout, 10 s between two parts of the body ([ADR 0042]): [`api::ApiJson`] answers a stalled body
    //    with `408 request.timeout`.
    // 6. body limit, 64 KiB, more on the routes that [`hardening::body_limit_for`] names (the batch routes, upload
    //    chunks, `blobs:check`, the snapshot commit): [`hardening::limit_body`] refuses a large `Content-Length`
    //    before any handler runs and caps a streamed body; `DefaultBodyLimit` is the extractors' limit, raised on
    //    those routes themselves.
    // 7. CSRF, on the API routes only (`route_layer` in [`api::router`]), then the handlers.
    //
    // The connection timeouts (the request head, idle keep-alive) are in [`server`].
    //
    // [ADR 0039]: ../../../docs/decisions/0039-http-hardening-headers-limits-proxies-rate-limits.md
    // [ADR 0042]: ../../../docs/decisions/0042-m5-security-review-decisions.md
    Router::new()
        .route("/healthz", get(web::healthz))
        // Not under `/api/`: no CSRF check, and it never reads cookies (ADR 0043). Its own per-IP limit.
        .route("/oauth/token", post(oauth::token::token))
        .merge(api::router(state.clone()))
        // Everything else: a 404 for an unknown `/api/...` path, otherwise the web UI.
        .fallback(web::fallback)
        .layer(DefaultBodyLimit::max(hardening::BODY_LIMIT))
        .layer(middleware::from_fn(hardening::limit_body))
        .layer(RequestBodyTimeoutLayer::new(
            hardening::REQUEST_BODY_TIMEOUT,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::limits::general,
        ))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            hardening::REQUEST_TIMEOUT,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            request_context::layer,
        ))
        .with_state(state)
        .layer(trace)
}

/// Logs the warnings about the config that do not stop the server.
pub fn warn_about_config(config: &Config) {
    if config.public_url.is_none() {
        tracing::warn!(
            "GTT_PUBLIC_URL is not set: the CSRF check takes the server's origin from the Host header, but only when \
             it is an IP address or localhost, and the setup link is logged without a host. To reach the server by a \
             host name, set GTT_PUBLIC_URL to the address users open, for example https://gtt.example.com"
        );
    }
}

#[cfg(test)]
mod tests;
