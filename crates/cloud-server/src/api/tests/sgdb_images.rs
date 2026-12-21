//! The SGDB asset and image routes, the image cache on the data volume, its eviction and sweep, and the admin's SGDB
//! status ([ADR 0084]), through the router with the fake upstream of [`super::sgdb`].
//!
//! [ADR 0084]: ../../../../../docs/decisions/0084-sgdb-asset-and-image-routes-the-image-cache-and-the-admin-status.md

use std::{sync::Arc, time::Duration};

use axum::{
    body::to_bytes,
    http::{StatusCode, header},
};
use bytes::Bytes;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    Server,
    sgdb::{FakeSgdb, Mode, UNKNOWN_ID, asset, fake_image, server_with, server_with_config},
};
use crate::{
    auth::limits::SGDB_PER_USER_BURST,
    gc::GRACE,
    sgdb_images::{self, ImageCache, ImageFiles},
    sgdb_proxy::{self, UpstreamGate},
    testing::{config, db_test},
};

const GAME: u64 = 5254;

/// An upstream limit that never makes a test wait.
fn fast_gate() -> Option<UpstreamGate> {
    Some(UpstreamGate::new(
        Duration::ZERO,
        sgdb_proxy::MAX_UPSTREAM_WAIT,
    ))
}

fn id(game: u64, offset: u64) -> u64 {
    game * 100 + offset
}

/// An image answer: status, headers and bytes.
struct ImageReply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    bytes: Bytes,
}

impl ImageReply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }

    fn assert_error(&self, status: StatusCode, code: &str) {
        assert_eq!(self.status, status, "{}", self.json());
        assert_eq!(self.json()["code"], code, "{}", self.json());
        assert_eq!(self.headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    }

    /// A served image: the bytes as fetched and the exact headers of ADR 0084.
    fn assert_image(&self, mime: &str, bytes: &[u8]) {
        assert_eq!(self.status, StatusCode::OK, "{}", self.json());
        assert_eq!(&self.bytes[..], bytes);
        let header = |name| self.headers.get(name).map(|value| value.to_str().unwrap());
        assert_eq!(header(header::CONTENT_TYPE), Some(mime));
        assert_eq!(header(header::X_CONTENT_TYPE_OPTIONS), Some("nosniff"));
        assert_eq!(header(header::CONTENT_SECURITY_POLICY), Some("sandbox"));
        assert_eq!(
            header(header::CACHE_CONTROL),
            Some("private, max-age=86400")
        );
        assert_eq!(
            header(header::CONTENT_LENGTH),
            Some(bytes.len().to_string().as_str())
        );
    }
}

impl Server {
    async fn sgdb_image(&self, uri: &str, cookie: &str) -> ImageReply {
        let response = self.get(uri).session(cookie).send_raw().await;
        let (parts, body) = response.into_parts();
        ImageReply {
            status: parts.status,
            headers: parts.headers,
            bytes: to_bytes(body, usize::MAX).await.unwrap(),
        }
    }

    async fn image_rows(&self) -> Vec<(i64, i64, String, String, i64, Uuid)> {
        sqlx::query_as(
            "SELECT asset_id, sgdb_game_id, kind, format, size_bytes, storage_key FROM sgdb_images ORDER BY asset_id",
        )
        .fetch_all(self.pool())
        .await
        .unwrap()
    }

    fn image_files(&self) -> Arc<ImageFiles> {
        self.state.sgdb_images().files.clone()
    }
}

fn asset_uri(game: u64, asset: u64) -> String {
    format!("/api/v1/sgdb/games/{game}/assets/{asset}/image")
}

db_test! {
    async fn without_a_key_every_asset_route_is_disabled_and_never_unauthenticated(pool: PgPool) {
        let server = Server::new(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        for uri in [
            format!("/api/v1/sgdb/games/{GAME}/assets?kind=icon"),
            asset_uri(GAME, id(GAME, 1)),
            format!("/api/v1/sgdb/games/{GAME}/image?kind=icon"),
        ] {
            server.get(&uri).session(&cookie).send().await
                .assert_error(StatusCode::NOT_FOUND, "sgdb.disabled");
            server.get(&uri).send().await
                .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        }
        let fake = FakeSgdb::new();
        let server = server_with(server.pool().clone(), &fake, fast_gate());
        for uri in [
            format!("/api/v1/sgdb/games/{GAME}/assets?kind=icon"),
            asset_uri(GAME, id(GAME, 1)),
            format!("/api/v1/sgdb/games/{GAME}/image?kind=hero"),
        ] {
            server.get(&uri).send().await
                .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        }
        assert_eq!(fake.calls(), 0);
    }
}

db_test! {
    async fn an_asset_list_is_cached_without_icos_and_never_shows_a_url(pool: PgPool) {
        let fake = FakeSgdb::new();
        let server = server_with(pool, &fake, fast_gate());
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let tokens = server.pair(&cookie, None).await;

        let icons = format!("/api/v1/sgdb/games/{GAME}/assets?kind=icon");
        let reply = server.get(&icons).session(&cookie).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
        let icon = |offset: u64, size: u32| {
            json!({ "id": id(GAME, offset), "kind": "icon", "width": size, "height": size, "mime": "image/png" })
        };
        assert_eq!(
            reply.json,
            json!({ "assets": [icon(asset::ICON_PNG, 256), icon(asset::ICON_BEST, 512), icon(asset::ICON_LIES, 64)] })
        );
        // The bearer token of a desktop, and the cache: no second list.
        let again = server.get(&icons).bearer(&tokens.access).send().await;
        assert_eq!(again.json, reply.json);
        assert_eq!(fake.lists(), 1);

        let heroes = server.get(&format!("/api/v1/sgdb/games/{GAME}/assets?kind=hero")).session(&cookie).send().await;
        assert_eq!(
            heroes.json,
            json!({ "assets": [
                { "id": id(GAME, asset::HERO_JPEG), "kind": "hero", "width": 1920, "height": 620, "mime": "image/jpeg" },
                { "id": id(GAME, asset::HERO_WEBP), "kind": "hero", "width": 1920, "height": 1080, "mime": "image/webp" },
            ] })
        );
        assert!(!reply.json.to_string().contains("http"));
        assert!(!heroes.json.to_string().contains("http"));
        assert_eq!(fake.lists(), 2);

        // The cache row keeps the URL and the score, under `assets:<id>:<kind>`, without the ICO.
        let stored: Value = sqlx::query_scalar("SELECT response FROM sgdb_cache WHERE cache_key = $1")
            .bind(format!("assets:{GAME}:icon"))
            .fetch_one(server.pool())
            .await
            .unwrap();
        let first = &stored["assets"][0];
        assert_eq!(first["url"], super::sgdb::fake_url(id(GAME, asset::ICON_PNG)));
        assert_eq!(first["format"], "png");
        assert_eq!(first["score"], 0);
        assert_eq!(stored["assets"].as_array().unwrap().len(), 3);

        // A game that SGDB does not know: 404, cached for a day.
        for _ in 0..2 {
            server.get(&format!("/api/v1/sgdb/games/{UNKNOWN_ID}/assets?kind=icon")).session(&cookie).send().await
                .assert_error(StatusCode::NOT_FOUND, "not_found");
        }
        assert_eq!(fake.lists(), 3);

        // The kind is required and checked; IDs out of range never reach SGDB.
        for (query, code) in [("", "validation.required"), ("?kind=", "validation.required"), ("?kind=grid", "validation.invalid_body")] {
            let reply = server.get(&format!("/api/v1/sgdb/games/{GAME}/assets{query}")).session(&cookie).send().await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ "kind": code }), "{query}");
        }
        for game in ["0", "+5", "abc", "9007199254740992"] {
            server.get(&format!("/api/v1/sgdb/games/{game}/assets?kind=icon")).session(&cookie).send().await
                .assert_error(StatusCode::NOT_FOUND, "not_found");
        }
        assert_eq!(fake.lists(), 3);
    }
}

db_test! {
    async fn an_image_is_fetched_once_then_served_from_the_disk_with_exact_headers(pool: PgPool) {
        let fake = FakeSgdb::new();
        let server = server_with(pool, &fake, fast_gate());
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;

        // A hero: the image route looks in the icons first, then the heroes.
        let hero = id(GAME, asset::HERO_JPEG);
        let (_, bytes) = fake_image(hero);
        for _ in 0..3 {
            server.sgdb_image(&asset_uri(GAME, hero), &cookie).await.assert_image("image/jpeg", &bytes);
        }
        assert_eq!(fake.downloads(), 1);
        assert_eq!(fake.lists(), 2);
        let rows = server.image_rows().await;
        assert_eq!(rows.len(), 1);
        let (asset_id, game, kind, format, size, key) = rows[0].clone();
        assert_eq!((asset_id, game, kind.as_str(), format.as_str()), (hero as i64, GAME as i64, "hero", "jpeg"));
        assert_eq!(size, bytes.len() as i64);
        let path = server.image_files().path(key);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(path.starts_with(server.state.config().data_dir.join("sgdb-images")));

        // A WebP hero and a PNG icon, with their own types.
        let webp = id(GAME, asset::HERO_WEBP);
        server.sgdb_image(&asset_uri(GAME, webp), &cookie).await.assert_image("image/webp", &fake_image(webp).1);
        let png = id(GAME, asset::ICON_PNG);
        server.sgdb_image(&asset_uri(GAME, png), &cookie).await.assert_image("image/png", &fake_image(png).1);
        assert_eq!(fake.downloads(), 3);
        assert_eq!(fake.lists(), 2);

        // A hit sets last_used_at only when it is more than an hour old.
        sqlx::query("UPDATE sgdb_images SET last_used_at = now() - interval '30 minutes' WHERE asset_id = $1")
            .bind(hero as i64)
            .execute(server.pool())
            .await
            .unwrap();
        server.sgdb_image(&asset_uri(GAME, hero), &cookie).await.assert_image("image/jpeg", &bytes);
        let recent: bool = sqlx::query_scalar(
            "SELECT last_used_at < now() - interval '29 minutes' FROM sgdb_images WHERE asset_id = $1",
        )
        .bind(hero as i64)
        .fetch_one(server.pool())
        .await
        .unwrap();
        assert!(recent, "not touched within the hour");
        sqlx::query("UPDATE sgdb_images SET last_used_at = now() - interval '2 hours' WHERE asset_id = $1")
            .bind(hero as i64)
            .execute(server.pool())
            .await
            .unwrap();
        server.sgdb_image(&asset_uri(GAME, hero), &cookie).await.assert_image("image/jpeg", &bytes);
        let touched: bool = sqlx::query_scalar(
            "SELECT last_used_at > now() - interval '1 minute' FROM sgdb_images WHERE asset_id = $1",
        )
        .bind(hero as i64)
        .fetch_one(server.pool())
        .await
        .unwrap();
        assert!(touched);

        // A missing file is a miss: fetched and stored again.
        std::fs::remove_file(&path).unwrap();
        server.sgdb_image(&asset_uri(GAME, hero), &cookie).await.assert_image("image/jpeg", &bytes);
        assert_eq!(fake.downloads(), 4);
        assert_eq!(server.count("SELECT count(*) FROM sgdb_images").await, 3);
    }
}

db_test! {
    /// A hit is streamed from its file, whose length must be the row's: a large file comes whole and in order, and a
    /// file of another length is a miss that fetches the image again.
    async fn a_hit_is_streamed_from_its_file_after_a_length_check(pool: PgPool) {
        let fake = FakeSgdb::new();
        let server = server_with(pool, &fake, fast_gate());
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let asset = id(GAME, asset::ICON_PNG);
        // 3 MiB and a bit: many chunks of the download channel.
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend((0..3 * 1024 * 1024 + 7).map(|i: u32| (i % 251) as u8));
        let key = server.image_files().write(Bytes::from(bytes.clone())).await.unwrap();
        sqlx::query(
            "INSERT INTO sgdb_images (asset_id, sgdb_game_id, kind, format, size_bytes, storage_key, fetched_at, last_used_at)
             VALUES ($1, $2, 'icon', 'png', $3, $4, now(), now())",
        )
        .bind(asset as i64)
        .bind(GAME as i64)
        .bind(bytes.len() as i64)
        .bind(key)
        .execute(server.pool())
        .await
        .unwrap();
        server.sgdb_image(&asset_uri(GAME, asset), &cookie).await.assert_image("image/png", &bytes);
        assert_eq!(fake.calls(), 0);

        // A longer file than its row: never served; the row goes and the image is fetched again.
        let path = server.image_files().path(key);
        let mut longer = bytes.clone();
        longer.push(0);
        std::fs::write(&path, &longer).unwrap();
        server.sgdb_image(&asset_uri(GAME, asset), &cookie).await.assert_image("image/png", &fake_image(asset).1);
        assert_eq!(fake.downloads(), 1);
    }
}

db_test! {
    async fn an_asset_that_is_in_no_list_of_the_game_is_404_without_a_download(pool: PgPool) {
        let fake = FakeSgdb::new();
        let server = server_with(pool, &fake, fast_gate());
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;

        // Another game's asset, an ICO left out of the list, an unknown ID, and an unknown game.
        for uri in [
            asset_uri(GAME, id(GAME + 1, asset::ICON_PNG)),
            asset_uri(GAME, id(GAME, asset::ICON_ICO)),
            asset_uri(GAME, 999),
            asset_uri(UNKNOWN_ID, id(UNKNOWN_ID, asset::ICON_PNG)),
        ] {
            server.sgdb_image(&uri, &cookie).await.assert_error(StatusCode::NOT_FOUND, "not_found");
        }
        // IDs out of range never reach SGDB.
        for uri in [asset_uri(GAME, 0), "/api/v1/sgdb/games/5254/assets/+1/image".to_owned(), asset_uri(0, 1),
                    "/api/v1/sgdb/games/5254/assets/9007199254740992/image".to_owned()] {
            server.sgdb_image(&uri, &cookie).await.assert_error(StatusCode::NOT_FOUND, "not_found");
        }
        assert_eq!(fake.downloads(), 0);
        // Both lists of GAME, the icons of UNKNOWN_ID (not found: the heroes are not asked).
        assert_eq!(fake.lists(), 3);

        // An image already cached for one game is not served under another game's ID.
        let png = id(GAME, asset::ICON_PNG);
        server.sgdb_image(&asset_uri(GAME, png), &cookie).await.assert_image("image/png", &fake_image(png).1);
        server.sgdb_image(&asset_uri(GAME + 1, png), &cookie).await.assert_error(StatusCode::NOT_FOUND, "not_found");
        assert_eq!(fake.downloads(), 1);

        // A listed PNG whose bytes are an ICO is refused and not stored.
        let lies = id(GAME, asset::ICON_LIES);
        server.sgdb_image(&asset_uri(GAME, lies), &cookie).await
            .assert_error(StatusCode::BAD_GATEWAY, "sgdb.upstream_failed");
        assert_eq!(server.count("SELECT count(*) FROM sgdb_images").await, 1);
        assert_eq!(server.image_files().list().await.unwrap().len(), 1);

        // An upstream failure is not cached.
        let jpeg = id(GAME, asset::HERO_JPEG);
        fake.set(Mode::Fail);
        server.sgdb_image(&asset_uri(GAME, jpeg), &cookie).await
            .assert_error(StatusCode::BAD_GATEWAY, "sgdb.upstream_failed");
        fake.set(Mode::Ok);
        server.sgdb_image(&asset_uri(GAME, jpeg), &cookie).await.assert_image("image/jpeg", &fake_image(jpeg).1);
    }
}

db_test! {
    async fn the_best_image_route_picks_with_the_sgdb_crate(pool: PgPool) {
        let fake = FakeSgdb::new();
        let server = server_with(pool, &fake, fast_gate());
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;

        let best_icon = id(GAME, asset::ICON_BEST);
        let best_hero = id(GAME, asset::HERO_JPEG);
        for _ in 0..2 {
            server.sgdb_image(&format!("/api/v1/sgdb/games/{GAME}/image?kind=icon"), &cookie).await
                .assert_image("image/png", &fake_image(best_icon).1);
            server.sgdb_image(&format!("/api/v1/sgdb/games/{GAME}/image?kind=hero"), &cookie).await
                .assert_image("image/jpeg", &fake_image(best_hero).1);
        }
        assert_eq!((fake.lists(), fake.downloads()), (2, 2));
        // The same row serves the asset route.
        server.sgdb_image(&asset_uri(GAME, best_icon), &cookie).await.assert_image("image/png", &fake_image(best_icon).1);
        assert_eq!(fake.downloads(), 2);

        server.sgdb_image(&format!("/api/v1/sgdb/games/{UNKNOWN_ID}/image?kind=icon"), &cookie).await
            .assert_error(StatusCode::NOT_FOUND, "not_found");
        let reply = server.sgdb_image(&format!("/api/v1/sgdb/games/{GAME}/image?kind=grid"), &cookie).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
        assert_eq!(reply.json()["details"], json!({ "kind": "validation.invalid_body" }));

        // A game whose list is empty has no best image.
        sqlx::query("INSERT INTO sgdb_cache (cache_key, response, fetched_at) VALUES ($1, '{\"assets\": []}', now())")
            .bind("assets:77:hero")
            .execute(server.pool())
            .await
            .unwrap();
        server.sgdb_image("/api/v1/sgdb/games/77/image?kind=hero", &cookie).await
            .assert_error(StatusCode::NOT_FOUND, "not_found");
        assert_eq!(fake.downloads(), 2);
    }
}

db_test! {
    async fn a_row_past_the_ttl_fetches_the_list_and_the_image_again(pool: PgPool) {
        let fake = FakeSgdb::new();
        let server = server_with(pool, &fake, fast_gate());
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let png = id(GAME, asset::ICON_PNG);
        server.sgdb_image(&asset_uri(GAME, png), &cookie).await.assert_image("image/png", &fake_image(png).1);
        let old_key = server.image_rows().await[0].5;
        let old_path = server.image_files().path(old_key);
        assert!(old_path.exists());

        // Six days: still fresh.
        sqlx::query("UPDATE sgdb_images SET fetched_at = now() - interval '6 days'")
            .execute(server.pool())
            .await
            .unwrap();
        server.sgdb_image(&asset_uri(GAME, png), &cookie).await.assert_image("image/png", &fake_image(png).1);
        assert_eq!((fake.lists(), fake.downloads()), (1, 1));

        // Past 7 days, for the list and the image.
        sqlx::query("UPDATE sgdb_images SET fetched_at = now() - interval '7 days 1 minute'")
            .execute(server.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE sgdb_cache SET fetched_at = now() - interval '7 days 1 minute'")
            .execute(server.pool())
            .await
            .unwrap();
        server.sgdb_image(&asset_uri(GAME, png), &cookie).await.assert_image("image/png", &fake_image(png).1);
        assert_eq!((fake.lists(), fake.downloads()), (2, 2));
        let rows = server.image_rows().await;
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0].5, old_key);
        assert!(!old_path.exists(), "the old file is deleted after the commit");
        assert!(server.image_files().path(rows[0].5).exists());
        let fresh: bool = sqlx::query_scalar("SELECT fetched_at > now() - interval '1 minute' FROM sgdb_images")
            .fetch_one(server.pool())
            .await
            .unwrap();
        assert!(fresh);
    }
}

db_test! {
    async fn concurrent_misses_of_one_image_share_one_download(pool: PgPool) {
        let fake = FakeSgdb::new();
        let server = server_with(pool, &fake, fast_gate());
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        // The lists first, so that only the download is held.
        server.get(&format!("/api/v1/sgdb/games/{GAME}/assets?kind=icon")).session(&cookie).send().await;
        fake.hold(true);

        let png = id(GAME, asset::ICON_PNG);
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let call = server.get(&asset_uri(GAME, png)).session(&cookie);
                tokio::spawn(async move {
                    let response = call.send_raw().await;
                    let status = response.status();
                    (status, to_bytes(response.into_body(), usize::MAX).await.unwrap())
                })
            })
            .collect();
        for _ in 0..200 {
            if fake.downloads() >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        fake.release(8);
        for task in tasks {
            let (status, bytes) = task.await.unwrap();
            assert_eq!(status, StatusCode::OK);
            assert_eq!(&bytes[..], &fake_image(png).1[..]);
        }
        assert_eq!(fake.downloads(), 1);
        assert_eq!(server.count("SELECT count(*) FROM sgdb_images").await, 1);
        assert_eq!(server.image_files().list().await.unwrap().len(), 1);
    }
}

db_test! {
    /// Only misses spend the user's SGDB limit: one unit for each upstream call that a request may make (an asset list,
    /// a download), so one image request spends up to three.
    async fn only_misses_spend_the_users_sgdb_limit_one_unit_per_upstream_call(pool: PgPool) {
        let fake = FakeSgdb::new();
        let server = server_with(pool, &fake, fast_gate());
        let (_, alice) = server.logged_in("alice@example.com", "alice").await;
        let (_, bob) = server.logged_in("bob@example.com", "bob").await;
        assert_eq!(SGDB_PER_USER_BURST, 10);

        // The best icon of a game: its icon list and the download, 2 units (8 left).
        let first = format!("/api/v1/sgdb/games/{GAME}/image?kind=icon");
        server.sgdb_image(&first, &alice).await.assert_image("image/png", &fake_image(id(GAME, asset::ICON_BEST)).1);
        assert_eq!((fake.lists(), fake.downloads()), (1, 1));
        // Hits cost nothing, however many.
        for _ in 0..3 * SGDB_PER_USER_BURST {
            assert_eq!(server.sgdb_image(&first, &alice).await.status, StatusCode::OK);
            assert_eq!(server.get(&format!("/api/v1/sgdb/games/{GAME}/assets?kind=icon")).session(&alice).send().await.status, StatusCode::OK);
        }
        // The best hero of three more games: 2 units each (2 left).
        for game in 1..=3 {
            let reply = server.sgdb_image(&format!("/api/v1/sgdb/games/{game}/image?kind=hero"), &alice).await;
            assert_eq!(reply.status, StatusCode::OK, "{game}: {}", reply.json());
        }
        assert_eq!((fake.lists(), fake.downloads()), (4, 4));
        // A hero by its asset ID needs the icon list, the hero list and the download: the third unit is refused,
        // after the two lists and before the download.
        let hero = asset_uri(4, id(4, asset::HERO_JPEG));
        let refused = server.sgdb_image(&hero, &alice).await;
        refused.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        assert!(refused.headers.get(header::RETRY_AFTER).is_some());
        assert_eq!((fake.lists(), fake.downloads()), (6, 4));
        // Nothing left: a new game is refused before any upstream call.
        let calls = fake.calls();
        server.sgdb_image("/api/v1/sgdb/games/99/image?kind=hero", &alice).await
            .assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        server.get("/api/v1/sgdb/games/99/assets?kind=icon").session(&alice).send().await
            .assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        assert_eq!(fake.calls(), calls);
        // Hits still work, and another user has their own limit.
        assert_eq!(server.sgdb_image(&first, &alice).await.status, StatusCode::OK);
        assert_eq!(server.sgdb_image("/api/v1/sgdb/games/99/image?kind=hero", &bob).await.status, StatusCode::OK);
        // Search and game lookup still count every request.
        server.get("/api/v1/sgdb/games/5").session(&alice).send().await
            .assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        // One unit later, the refused hero costs only its download: its lists are cached.
        server.clock().advance(Duration::from_secs(2));
        server.sgdb_image(&hero, &alice).await.assert_image("image/jpeg", &fake_image(id(4, asset::HERO_JPEG)).1);
        assert_eq!((fake.lists(), fake.downloads()), (7, 6));
    }
}

/// A config whose image cache holds `cap` bytes.
fn config_with_cap(cap: u64) -> crate::Config {
    let mut config = config();
    config.sgdb_cache_max_bytes = cap;
    config
}

/// Puts a row and its file in the cache, used `age_minutes` ago.
async fn cached(server: &Server, asset_id: i64, size: usize, age_minutes: i32) -> Uuid {
    let key = server
        .image_files()
        .write(Bytes::from(vec![7u8; size]))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO sgdb_images (asset_id, sgdb_game_id, kind, format, size_bytes, storage_key, fetched_at, last_used_at)
         VALUES ($1, 1, 'icon', 'png', $2, $3, now(), now() - make_interval(mins => $4))",
    )
    .bind(asset_id)
    .bind(size as i64)
    .bind(key)
    .bind(age_minutes)
    .execute(server.pool())
    .await
    .unwrap();
    key
}

db_test! {
    async fn eviction_deletes_the_least_recently_used_down_to_ninety_percent(pool: PgPool) {
        let fake = FakeSgdb::new();
        let server = server_with_config(pool, &fake, fast_gate(), config_with_cap(1000));
        // 1100 bytes over a cap of 1000: the target is 900, so 200 bytes must go, the oldest first.
        let oldest = cached(&server, 1, 150, 50).await;
        let second = cached(&server, 2, 100, 40).await;
        let third = cached(&server, 3, 300, 30).await;
        let newest = cached(&server, 4, 550, 10).await;
        let cache = server.state.sgdb_images().clone();
        let report = sgdb_images::evict(server.pool(), &cache).await.unwrap();
        assert_eq!((report.rows, report.bytes), (2, 250));
        let ids: Vec<i64> = sqlx::query_scalar("SELECT asset_id FROM sgdb_images ORDER BY asset_id")
            .fetch_all(server.pool())
            .await
            .unwrap();
        assert_eq!(ids, [3, 4]);
        let files = server.image_files();
        assert!(!files.path(oldest).exists());
        assert!(!files.path(second).exists());
        assert!(files.path(third).exists());
        assert!(files.path(newest).exists());

        // At or under the cap: nothing goes.
        assert_eq!(sgdb_images::evict(server.pool(), &cache).await.unwrap().rows, 0);
        let lower = ImageCache { cap_bytes: 850, ..cache.clone() };
        assert_eq!(sgdb_images::evict(server.pool(), &lower).await.unwrap().rows, 0);
        // An operator lowers the cap: it shrinks at once (850 → 765 is the target; 300 bytes go).
        let lower = ImageCache { cap_bytes: 849, ..cache };
        let report = sgdb_images::evict(server.pool(), &lower).await.unwrap();
        assert_eq!((report.rows, report.bytes), (1, 300));
        assert!(!files.path(third).exists());
    }
}

db_test! {
    async fn an_insert_over_the_cap_evicts_and_the_hourly_job_does_the_same(pool: PgPool) {
        let fake = FakeSgdb::new();
        let size = fake_image(id(11, asset::ICON_PNG)).1.len() as u64;
        // Room for exactly three images of this size; a fourth evicts down to 90 % of three, which leaves two.
        let cap = size * 3;
        let server = server_with_config(pool, &fake, fast_gate(), config_with_cap(cap));
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let mut assets = Vec::new();
        for game in [11, 12, 13, 14] {
            let asset = id(game, asset::ICON_PNG);
            assets.push(asset);
            server.sgdb_image(&asset_uri(game, asset), &cookie).await.assert_image("image/png", &fake_image(asset).1);
            // Each one used later than the one before.
            sqlx::query("UPDATE sgdb_images SET last_used_at = last_used_at - interval '1 hour' WHERE asset_id <> $1")
                .bind(asset as i64)
                .execute(server.pool())
                .await
                .unwrap();
        }
        let ids: Vec<i64> = server.image_rows().await.into_iter().map(|row| row.0).collect();
        assert_eq!(ids, [assets[2] as i64, assets[3] as i64]);
        assert_eq!(server.image_files().list().await.unwrap().len(), 2);
        assert!(sgdb_images::total_bytes(server.pool()).await.unwrap() <= sgdb_images::eviction_target(cap));

        // The hourly job's work, with a lower cap.
        let lower = ImageCache { cap_bytes: size, ..server.state.sgdb_images().clone() };
        let report = sgdb_images::evict(server.pool(), &lower).await.unwrap();
        assert_eq!(report.rows, 2);
        assert!(server.image_rows().await.is_empty());
        assert!(server.image_files().list().await.unwrap().is_empty());
    }
}

db_test! {
    async fn the_orphan_sweep_deletes_only_old_image_files_without_a_row(pool: PgPool) {
        let server = Server::new(pool);
        let files = server.image_files();
        let with_row = cached(&server, 1, 10, 0).await;
        let orphan = files.write(Bytes::from_static(b"orphan")).await.unwrap();
        let young_orphan = files.write(Bytes::from_static(b"young")).await.unwrap();
        let old_with_row = cached(&server, 2, 10, 0).await;
        let day_ago = std::time::SystemTime::now() - Duration::from_secs(25 * 60 * 60);
        for key in [with_row, orphan, old_with_row] {
            std::fs::File::options().write(true).open(files.path(key)).unwrap().set_modified(day_ago).unwrap();
        }
        // A temp file that a crash left, old, and a young one.
        let temps = server.state.config().data_dir.join("tmp/sgdb");
        std::fs::create_dir_all(&temps).unwrap();
        let old_temp = temps.join(Uuid::new_v4().to_string());
        let young_temp = temps.join(Uuid::new_v4().to_string());
        std::fs::write(&old_temp, b"x").unwrap();
        std::fs::write(&young_temp, b"x").unwrap();
        std::fs::File::options().write(true).open(&old_temp).unwrap().set_modified(day_ago).unwrap();
        // A file the store never made is left alone.
        let stranger = files.path(orphan).with_file_name("not-a-key");
        std::fs::write(&stranger, b"x").unwrap();
        std::fs::File::options().write(true).open(&stranger).unwrap().set_modified(day_ago).unwrap();

        let report = sgdb_images::sweep_orphans(server.pool(), &files, GRACE).await.unwrap();
        assert_eq!((report.images, report.temps), (1, 1));
        assert!(!files.path(orphan).exists());
        for key in [with_row, young_orphan, old_with_row] {
            assert!(files.path(key).exists());
        }
        assert!(!old_temp.exists());
        assert!(young_temp.exists());
        assert!(stranger.exists());
    }
}

db_test! {
    async fn the_admin_status_shows_the_key_the_caches_the_counters_and_the_catalog(pool: PgPool) {
        // Without a key.
        let server = Server::new(pool.clone());
        let (_, admin) = server.admin().await;
        let reply = server.get("/api/v1/admin/sgdb").session(&admin).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(
            reply.json,
            json!({
                "key_set": false,
                "cache": { "search": 0, "game": 0, "assets": 0, "not_found": 0 },
                "images": { "files": 0, "bytes": 0, "cap_bytes": 2u64 * 1024 * 1024 * 1024, "oldest_used_at": null },
                "replica": { "upstream_requests": 0, "upstream_failures": 0, "busy_refusals": 0, "last_failure_at": null },
                "verified_games": 0,
                "unverified_games": 0,
            })
        );

        // With a key, after some traffic.
        let fake = FakeSgdb::new();
        let server = server_with_config(pool, &fake, Some(UpstreamGate::new(Duration::from_secs(3600), sgdb_proxy::MAX_UPSTREAM_WAIT)), config_with_cap(64 * 1024 * 1024));
        let admin = server.login("root@example.com", super::PASSWORD).await;
        let (_, user) = server.logged_in("alice@example.com", "alice").await;
        // One upstream request (a search), then the gate is full for an hour: a refusal.
        server.get("/api/v1/sgdb/search?term=hades").session(&user).send().await;
        server.get("/api/v1/sgdb/games/5").session(&user).send().await
            .assert_error(StatusCode::SERVICE_UNAVAILABLE, "sgdb.busy");
        sqlx::query(
            "INSERT INTO sgdb_cache (cache_key, response, fetched_at) VALUES
                ('game:1', '{\"game\": {\"id\": 1, \"name\": \"x\", \"release_year\": null, \"verified\": false}}', now()),
                ('game:2', '\"not_found\"', now()),
                ('assets:1:icon', '{\"assets\": []}', now()),
                ('assets:2:icon', '\"not_found\"', now())",
        )
        .execute(server.pool())
        .await
        .unwrap();
        cached(&server, 1, 100, 90).await;
        cached(&server, 2, 50, 10).await;
        sqlx::query(
            "INSERT INTO games (id, name, verified_at, created_at) VALUES
                (gen_random_uuid(), 'A', now(), now()), (gen_random_uuid(), 'B', NULL, now()),
                (gen_random_uuid(), 'C', NULL, now())",
        )
        .execute(server.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO games (id, name, verified_at, created_at, merged_into_game_id)
             SELECT gen_random_uuid(), 'merged', NULL, now(), id FROM games WHERE name = 'A'",
        )
        .execute(server.pool())
        .await
        .unwrap();

        let reply = server.get("/api/v1/admin/sgdb").session(&admin).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let json = &reply.json;
        assert_eq!(json["key_set"], true);
        assert_eq!(json["cache"], json!({ "search": 1, "game": 1, "assets": 1, "not_found": 2 }));
        assert_eq!(json["images"]["files"], 2);
        assert_eq!(json["images"]["bytes"], 150);
        assert_eq!(json["images"]["cap_bytes"], 64 * 1024 * 1024);
        assert!(json["images"]["oldest_used_at"].is_string());
        assert_eq!(json["replica"]["upstream_requests"], 1);
        assert_eq!(json["replica"]["upstream_failures"], 0);
        assert_eq!(json["replica"]["busy_refusals"], 1);
        assert_eq!(json["replica"]["last_failure_at"], Value::Null);
        assert_eq!(json["verified_games"], 1);
        assert_eq!(json["unverified_games"], 2);

        // A failure is counted with its time.
        let server2 = server_with(server.pool().clone(), &fake, fast_gate());
        let admin2 = server2.login("root@example.com", super::PASSWORD).await;
        fake.set(Mode::Fail);
        server2.get("/api/v1/sgdb/search?term=celeste").session(&admin2).send().await
            .assert_error(StatusCode::BAD_GATEWAY, "sgdb.upstream_failed");
        let reply = server2.get("/api/v1/admin/sgdb").session(&admin2).send().await;
        assert_eq!(reply.json["replica"]["upstream_requests"], 1);
        assert_eq!(reply.json["replica"]["upstream_failures"], 1);
        assert!(reply.json["replica"]["last_failure_at"].is_string());

        // Only with `server.settings`, only with a session.
        server.get("/api/v1/admin/sgdb").session(&user).send().await
            .assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
        server.get("/api/v1/admin/sgdb").send().await
            .assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
        let tokens = server.pair(&admin, None).await;
        let reply = server.get("/api/v1/admin/sgdb").bearer(&tokens.access).send().await;
        reply.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
    }
}
