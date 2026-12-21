//! Profile pictures ([ADR 0082], [ADR 0083]): the conversion of each accepted type, the crop and the EXIF orientation,
//! the refusals (types, sizes, SVG limits, the body limit), the history with its eviction, the pick, the removal and
//! the delete with their times, who may see a picture, the headers, the device permission, the rate limit, the
//! conversion slots, the purge, the orphan sweep and the avatar IDs in the lists.
//!
//! The test images are made here, with the `image` crate's encoders (PNG, JPEG, lossless WebP) and as SVG text.
//!
//! [ADR 0082]: ../../../../../docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md
//! [ADR 0083]: ../../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md

use std::{
    io::Cursor,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, StatusCode, header},
};
use base64::Engine;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::{Call, NoAssets, PASSWORD, Reply, Server, public::Player};
use crate::{
    auth::limits::{Clock, Limits},
    db::USER_ROLE_ID,
    deletion, gc,
    pictures::ConversionSlots,
    testing::{config, db_test, hasher, state_with_config},
};

const PICTURES: &str = "/api/v1/me/pictures";
const CURRENT: &str = "/api/v1/me/pictures/current";
const HOUR: Duration = Duration::from_secs(60 * 60);

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const WHITE: [u8; 3] = [255, 255, 255];

// ---------------------------------------------------------------------------------------------------------------
// The test images

/// An opaque image whose pixel `(x, y)` is `color(x, y)`.
fn image_of(width: u32, height: u32, color: impl Fn(u32, u32) -> [u8; 3]) -> RgbaImage {
    RgbaImage::from_fn(width, height, |x, y| {
        let [r, g, b] = color(x, y);
        Rgba([r, g, b, 255])
    })
}

/// The image in `format`: PNG, JPEG (without alpha) or lossless WebP.
fn encode(image: &RgbaImage, format: ImageFormat) -> Vec<u8> {
    let image = DynamicImage::ImageRgba8(image.clone());
    let image = if format == ImageFormat::Jpeg {
        DynamicImage::ImageRgb8(image.to_rgb8())
    } else {
        image
    };
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

/// A small PNG of one colour.
fn png(color: [u8; 3]) -> Vec<u8> {
    encode(&image_of(16, 16, |_, _| color), ImageFormat::Png)
}

/// 300 by 200: red top left, green top right, blue bottom left, white bottom right.
fn quadrants() -> RgbaImage {
    image_of(300, 200, |x, y| match (x < 150, y < 100) {
        (true, true) => RED,
        (false, true) => GREEN,
        (true, false) => BLUE,
        (false, false) => WHITE,
    })
}

/// A JPEG with an EXIF APP1 segment that holds only the orientation tag.
fn jpeg_with_orientation(image: &RgbaImage, orientation: u16) -> Vec<u8> {
    let jpeg = encode(image, ImageFormat::Jpeg);
    assert_eq!(&jpeg[..2], [0xFF, 0xD8]);
    let mut tiff = b"MM\x00\x2a\x00\x00\x00\x08".to_vec();
    tiff.extend_from_slice(&[0x00, 0x01]);
    tiff.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01]);
    tiff.extend_from_slice(&orientation.to_be_bytes());
    tiff.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    let mut payload = b"Exif\x00\x00".to_vec();
    payload.extend_from_slice(&tiff);
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    chunk.extend_from_slice(&crc.finalize().to_be_bytes());
    chunk
}

/// A PNG whose header claims `width` by `height` pixels, with no pixel data.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut ihdr = width.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend(png_chunk(b"IHDR", &ihdr));
    png.extend(png_chunk(b"IEND", &[]));
    png
}

/// An SVG of 100 by 100 with this body.
fn svg(body: &str) -> Vec<u8> {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="100">{body}</svg>"#
    )
    .into_bytes()
}

const GREEN_RECT: &str = r##"<rect width="100" height="100" fill="#00ff00"/>"##;

/// `levels` nested elements, the root `svg` included.
fn nested_svg(levels: usize) -> Vec<u8> {
    let mut text =
        String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">"#);
    text.push_str(&"<g>".repeat(levels - 1));
    text.push_str(&"</g>".repeat(levels - 1));
    text.push_str("</svg>");
    text.into_bytes()
}

fn decode_webp(bytes: &[u8]) -> RgbaImage {
    image::load_from_memory_with_format(bytes, ImageFormat::WebP)
        .unwrap()
        .to_rgba8()
}

/// `true` when the pixel is opaque and each channel within 48 of `color` (lossy WebP and JPEG move colours a little).
fn is(pixel: Rgba<u8>, color: [u8; 3]) -> bool {
    pixel.0[3] > 240
        && pixel.0[..3]
            .iter()
            .zip(color)
            .all(|(a, b)| a.abs_diff(b) <= 48)
}

fn parse_time(value: &Value) -> OffsetDateTime {
    OffsetDateTime::parse(value.as_str().unwrap(), &Rfc3339).unwrap()
}

fn id_of(value: &Value) -> Uuid {
    value.as_str().unwrap().parse().unwrap()
}

fn history(reply: &Value) -> Vec<Uuid> {
    reply["pictures"]
        .as_array()
        .unwrap()
        .iter()
        .map(|picture| id_of(&picture["id"]))
        .collect()
}

/// Sets the modification time of a file or folder to `ago` before now.
fn set_mtime(path: &Path, ago: Duration) {
    std::fs::File::open(path)
        .unwrap()
        .set_modified(SystemTime::now() - ago)
        .unwrap();
}

// ---------------------------------------------------------------------------------------------------------------
// The server

/// How a call authenticates.
#[derive(Clone, Copy)]
enum Auth<'a> {
    Cookie(&'a str),
    Bearer(&'a str),
}

impl Call {
    fn auth(self, auth: Auth<'_>) -> Self {
        match auth {
            Auth::Cookie(cookie) => self.session(cookie),
            Auth::Bearer(token) => self.bearer(token),
        }
    }
}

/// A response with its raw body.
struct Fetched {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

/// A server whose rate limits run on a manual clock, with these conversion slots.
fn server_with(pool: PgPool, slots: ConversionSlots) -> Server {
    let state = state_with_config(pool, config(), hasher(4), NoAssets)
        .with_limits(Limits::new(Clock::manual()))
        .with_picture_slots(slots);
    Server::from_state(state)
}

fn pictures_server(pool: PgPool) -> Server {
    server_with(pool, ConversionSlots::default())
}

impl Server {
    /// Moves the rate limit clock an hour on: every limit is full again.
    fn refill_limits(&self) {
        self.clock().advance(HOUR);
    }

    /// `POST /api/v1/me/pictures?<query>` with this body and `Content-Type` (`None`: no header), on fresh limits.
    async fn upload_picture(
        &self,
        auth: Auth<'_>,
        query: &str,
        content_type: Option<&str>,
        bytes: Vec<u8>,
    ) -> Reply {
        self.refill_limits();
        let uri = if query.is_empty() {
            PICTURES.to_owned()
        } else {
            format!("{PICTURES}?{query}")
        };
        self.call(Method::POST, &uri)
            .auth(auth)
            .raw_body_as(Body::from(bytes), content_type)
            .send()
            .await
    }

    /// An upload that must succeed. Returns the new picture's ID and the answer.
    async fn uploaded(&self, auth: Auth<'_>, bytes: Vec<u8>, content_type: &str) -> (Uuid, Value) {
        let reply = self
            .upload_picture(auth, "", Some(content_type), bytes)
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        (id_of(&reply.json["current"]), reply.json)
    }

    async fn pick(&self, auth: Auth<'_>, picture: Uuid) -> Reply {
        self.refill_limits();
        self.put(CURRENT, json!({ "picture_id": picture }))
            .auth(auth)
            .send()
            .await
    }

    async fn remove(&self, auth: Auth<'_>) -> Reply {
        self.refill_limits();
        self.delete(CURRENT).auth(auth).send().await
    }

    async fn delete_picture(&self, auth: Auth<'_>, picture: &str) -> Reply {
        self.refill_limits();
        self.delete(&format!("{PICTURES}/{picture}"))
            .auth(auth)
            .send()
            .await
    }

    async fn my_pictures(&self, auth: Auth<'_>) -> Value {
        let reply = self.get(PICTURES).auth(auth).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        reply.json
    }

    /// `GET /api/v1/pictures/{picture}/{size}`, with no credential for `None`.
    async fn image(&self, auth: Option<Auth<'_>>, picture: &str, size: &str) -> Fetched {
        let mut call = self.get(&format!("/api/v1/pictures/{picture}/{size}"));
        if let Some(auth) = auth {
            call = call.auth(auth);
        }
        let response = call.send_raw().await;
        let (parts, body) = response.into_parts();
        Fetched {
            status: parts.status,
            headers: parts.headers,
            bytes: to_bytes(body, usize::MAX).await.unwrap().to_vec(),
        }
    }

    /// The decoded image of a size, which must be served.
    async fn picture(&self, auth: Auth<'_>, picture: Uuid, size: u32) -> RgbaImage {
        let fetched = self
            .image(Some(auth), &picture.to_string(), &size.to_string())
            .await;
        assert_eq!(fetched.status, StatusCode::OK);
        let image = decode_webp(&fetched.bytes);
        assert_eq!(image.dimensions(), (size, size));
        image
    }

    fn picture_dir(&self, user: Uuid, picture: Uuid) -> PathBuf {
        self.state.pictures().picture_dir(user, picture)
    }

    fn avatars(&self) -> PathBuf {
        self.state.config().data_dir.join("avatars")
    }

    async fn updated_at(&self, user: Uuid) -> Option<OffsetDateTime> {
        sqlx::query_scalar("SELECT profile_picture_updated_at FROM users WHERE id = $1")
            .bind(user)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn update_user(&self, sql: &'static str, user: Uuid) {
        sqlx::query(sql)
            .bind(user)
            .execute(self.pool())
            .await
            .unwrap();
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The conversion

db_test! {
    async fn each_accepted_type_becomes_four_webp_sizes(pool: PgPool) {
        let server = pictures_server(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        let picture = quadrants();
        let inputs = [
            ("image/png", encode(&picture, ImageFormat::Png), "png"),
            ("image/jpeg", encode(&picture, ImageFormat::Jpeg), "jpeg"),
            ("image/webp", encode(&picture, ImageFormat::WebP), "webp"),
            ("image/svg+xml", svg(GREEN_RECT), "svg"),
        ];
        let mut ids = Vec::new();
        for (content_type, bytes, source) in inputs {
            let (id, answer) = server.uploaded(auth, bytes, content_type).await;
            ids.insert(0, id);
            assert_eq!(answer["current"], json!(id), "{content_type}");
            assert_eq!(history(&answer), ids, "{content_type}");
            assert!(answer["updated_at"].is_string());
            let stored: String = sqlx::query_scalar("SELECT source_type FROM profile_pictures WHERE id = $1")
                .bind(id).fetch_one(server.pool()).await.unwrap();
            assert_eq!(stored, source);
            for size in [64, 128, 256, 512] {
                let image = server.picture(auth, id, size).await;
                let centre = *image.get_pixel(size / 2, size / 2);
                if source == "svg" {
                    assert!(is(centre, GREEN), "{content_type} {size} {centre:?}");
                }
                // Each file is lossy WebP with an alpha channel.
                let path = server.picture_dir(alice, id).join(format!("{size}.webp"));
                let bytes = std::fs::read(&path).unwrap();
                assert_eq!(&bytes[..4], b"RIFF");
                assert!(bytes.windows(4).any(|w| w == b"VP8 "), "{content_type} {size}");
            }
            // The centred square of the quadrants: 50 to 250 across, the whole height.
            if source != "svg" {
                let image = server.picture(auth, id, 64).await;
                assert!(is(*image.get_pixel(4, 4), RED), "{content_type}");
                assert!(is(*image.get_pixel(60, 4), GREEN), "{content_type}");
                assert!(is(*image.get_pixel(4, 60), BLUE), "{content_type}");
                assert!(is(*image.get_pixel(60, 60), WHITE), "{content_type}");
            }
        }
        // The `Content-Type` essence, with parameters and in any case.
        let (_, answer) = server.uploaded(auth, png(RED), "IMAGE/PNG; charset=binary").await;
        assert_eq!(history(&answer).len(), 5);
        // `GET` lists the same.
        let listed = server.my_pictures(auth).await;
        assert_eq!(listed, answer);
    }
}

db_test! {
    async fn transparency_survives_without_a_fringe(pool: PgPool) {
        let server = pictures_server(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        // A red disc on a transparent ground: the scaled edge must stay red, not darken.
        let disc = RgbaImage::from_fn(200, 200, |x, y| {
            let (dx, dy) = (x as i32 - 100, y as i32 - 100);
            if dx * dx + dy * dy < 80 * 80 { Rgba([255, 0, 0, 255]) } else { Rgba([0, 0, 0, 0]) }
        });
        let (id, _) = server.uploaded(auth, encode(&disc, ImageFormat::Png), "image/png").await;
        let image = server.picture(auth, id, 64).await;
        assert_eq!(image.get_pixel(0, 0).0[3], 0);
        assert!(is(*image.get_pixel(32, 32), RED));
        for pixel in image.pixels().filter(|pixel| pixel.0[3] > 64) {
            assert!(pixel.0[0] > 180 && pixel.0[1] < 80 && pixel.0[2] < 80, "{pixel:?}");
        }
    }
}

db_test! {
    async fn the_crop_is_kept_moved_into_the_image_or_centred(pool: PgPool) {
        let server = pictures_server(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        let bytes = encode(&quadrants(), ImageFormat::Png);
        let crop = async |query: &str| {
            let reply = server.upload_picture(auth, query, Some("image/png"), bytes.clone()).await;
            assert_eq!(reply.status, StatusCode::CREATED, "{query}: {}", reply.json);
            server.picture(auth, id_of(&reply.json["current"]), 64).await
        };
        // Exact: the red quarter only.
        let image = crop("x=0&y=0&size=100").await;
        assert!(image.pixels().all(|pixel| is(*pixel, RED)));
        // Exact: the white quarter, to its edges.
        let image = crop("x=200&y=100&size=100").await;
        assert!(image.pixels().all(|pixel| is(*pixel, WHITE)));
        // Past the edges: shrunk to 200 and moved to (100, 0): green over white on the right, red over blue on the
        // left.
        let image = crop("x=280&y=180&size=500").await;
        assert!(is(*image.get_pixel(60, 4), GREEN));
        assert!(is(*image.get_pixel(60, 60), WHITE));
        assert!(is(*image.get_pixel(4, 4), RED));
        assert!(is(*image.get_pixel(4, 60), BLUE));
        // Past the edge by a little: moved back, size kept (x 150 to 300, y 50 to 200).
        let image = crop("x=290&y=190&size=150").await;
        assert!(is(*image.get_pixel(32, 4), GREEN));
        assert!(is(*image.get_pixel(32, 60), WHITE));
        // No crop: the centred square of the shorter side, here the green band of three.
        let bands = image_of(300, 100, |x, _| match x / 100 { 0 => RED, 1 => GREEN, _ => BLUE });
        let (id, _) = server.uploaded(auth, encode(&bands, ImageFormat::Png), "image/png").await;
        let image = server.picture(auth, id, 64).await;
        assert!(image.pixels().all(|pixel| is(*pixel, GREEN)));

        // Some of the three, a size of 0, a value that is no number, an unknown parameter: `422` with `crop`.
        for query in ["x=1", "x=1&y=1", "size=10", "y=0&size=10", "x=0&y=0&size=0", "x=a&y=0&size=1", "x=-1&y=0&size=1", "z=1", "x=0&y=0&size=5&z=1"] {
            let reply = server.upload_picture(auth, query, Some("image/png"), bytes.clone()).await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"], json!({ "crop": "validation.invalid_body" }), "{query}");
        }
        assert_eq!(history(&server.my_pictures(auth).await).len(), 5);
    }
}

db_test! {
    async fn the_exif_orientation_is_applied_before_the_crop(pool: PgPool) {
        let server = pictures_server(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        // Stored 40 by 20: red left, blue right.
        let stored = image_of(40, 20, |x, _| if x < 20 { RED } else { BLUE });
        // 1: as stored; the centred square is red left, blue right.
        let (id, _) = server.uploaded(auth, jpeg_with_orientation(&stored, 1), "image/jpeg").await;
        let image = server.picture(auth, id, 64).await;
        assert!(is(*image.get_pixel(8, 32), RED) && is(*image.get_pixel(56, 32), BLUE));
        // 6: turned 90° clockwise, shown 20 by 40: red on top, blue below.
        let (id, _) = server.uploaded(auth, jpeg_with_orientation(&stored, 6), "image/jpeg").await;
        let image = server.picture(auth, id, 64).await;
        assert!(is(*image.get_pixel(32, 8), RED) && is(*image.get_pixel(32, 56), BLUE));
        // 3: turned 180°: blue left, red right.
        let (id, _) = server.uploaded(auth, jpeg_with_orientation(&stored, 3), "image/jpeg").await;
        let image = server.picture(auth, id, 64).await;
        assert!(is(*image.get_pixel(8, 32), BLUE) && is(*image.get_pixel(56, 32), RED));
        // 8: turned 90° counter-clockwise, shown 20 by 40, with a crop of the lower half in shown pixels: red.
        let reply = server.upload_picture(auth, "x=0&y=20&size=20", Some("image/jpeg"), jpeg_with_orientation(&stored, 8)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
        let image = server.picture(auth, id_of(&reply.json["current"]), 64).await;
        assert!(image.pixels().all(|pixel| is(*pixel, RED)));
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Refusals

db_test! {
    async fn wrong_types_and_bytes_are_refused_before_any_conversion(pool: PgPool) {
        // No conversion slot at all: a refusal that got as far as a slot would be `503`.
        let server = server_with(pool, ConversionSlots::new(0, Duration::from_millis(10), Duration::from_secs(10)));
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x00\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;".to_vec();
        let avif = b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00avifmif1miaf".to_vec();
        let red = png(RED);
        let unsupported: [(Option<&str>, Vec<u8>); 10] = [
            (Some("image/gif"), gif.clone()),
            (Some("image/avif"), avif.clone()),
            (Some("image/bmp"), red.clone()),
            (Some("text/plain"), red.clone()),
            (Some("application/octet-stream"), red.clone()),
            (None, red.clone()),
            // The bytes are not the declared format.
            (Some("image/png"), gif.clone()),
            (Some("image/webp"), avif.clone()),
            (Some("image/jpeg"), red.clone()),
            (Some("image/png"), encode(&quadrants(), ImageFormat::Jpeg)),
        ];
        for (content_type, bytes) in unsupported {
            let reply = server.upload_picture(auth, "", content_type, bytes).await;
            reply.assert_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "pictures.unsupported_type");
        }
        // A header that claims too many or no pixels: `422`, read from the header alone.
        for (width, height) in [(9000, 9000), (8193, 1), (1, 8193)] {
            let reply = server.upload_picture(auth, "", Some("image/png"), png_header(width, height)).await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        }
        // Bytes that only start right.
        let reply = server.upload_picture(auth, "", Some("image/png"), b"\x89PNG\r\n\x1a\nnot a png".to_vec()).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        let reply = server.upload_picture(auth, "", Some("image/jpeg"), vec![0xFF, 0xD8, 0xFF, 0x00]).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        // An SVG over 1 MiB.
        let mut big = svg(GREEN_RECT);
        big.splice(big.len() - 6..big.len() - 6, format!("<!--{}-->", "x".repeat(1024 * 1024)).into_bytes());
        let reply = server.upload_picture(auth, "", Some("image/svg+xml"), big).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        assert_eq!(server.count("SELECT count(*) FROM profile_pictures").await, 0);
    }
}

db_test! {
    async fn a_valid_header_over_the_side_limit_or_a_broken_body_is_invalid(pool: PgPool) {
        let server = pictures_server(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        // A whole PNG of 1 by 8193 pixels: under 10 MiB, but a side over the limit.
        let tall = encode(&image_of(1, 8193, |_, _| RED), ImageFormat::Png);
        let reply = server.upload_picture(auth, "", Some("image/png"), tall).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        // 1 by 8192 is fine.
        let tall = encode(&image_of(1, 8192, |_, _| RED), ImageFormat::Png);
        let (id, _) = server.uploaded(auth, tall, "image/png").await;
        assert!(server.picture(auth, id, 64).await.pixels().all(|pixel| is(*pixel, RED)));
        // A cut-off PNG: the header is fine, the data is not.
        let mut cut = encode(&quadrants(), ImageFormat::Png);
        cut.truncate(cut.len() / 2);
        let reply = server.upload_picture(auth, "", Some("image/png"), cut).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        // An animated PNG gives a picture (its first frame or default image), no error.
        // (`image` writes no APNG; a WebP and a PNG of one frame were converted above.)
    }
}

db_test! {
    async fn a_body_over_10_mib_is_too_large(pool: PgPool) {
        let server = pictures_server(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        let limit = usize::try_from(protocol::PICTURE_MAX_BYTES).unwrap();
        // Exactly 10 MiB is read, and then refused as an image.
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(limit, 0);
        let reply = server.upload_picture(auth, "", Some("image/png"), bytes.clone()).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        // One byte more, streamed without a length.
        bytes.push(0);
        let reply = server.upload_picture(auth, "", Some("image/png"), bytes.clone()).await;
        reply.assert_error(StatusCode::PAYLOAD_TOO_LARGE, "request.too_large");
        // And with a declared length, refused before the body is read.
        server.refill_limits();
        let reply = server
            .call(Method::POST, PICTURES)
            .session(&cookie)
            .header("content-length", &(limit + 1).to_string())
            .raw_body_as(Body::from(bytes), Some("image/png"))
            .send()
            .await;
        reply.assert_error(StatusCode::PAYLOAD_TOO_LARGE, "request.too_large");
        // Another route under `/me/pictures` keeps 64 KiB.
        server.refill_limits();
        let reply = server
            .call(Method::PUT, CURRENT)
            .session(&cookie)
            .raw_body(Body::from(vec![b' '; 65 * 1024]))
            .send()
            .await;
        reply.assert_error(StatusCode::PAYLOAD_TOO_LARGE, "request.too_large");
    }
}

db_test! {
    async fn svg_limits_and_nothing_from_outside(pool: PgPool) {
        let server = pictures_server(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        let upload_svg = async |bytes: Vec<u8>| server.upload_picture(auth, "", Some("image/svg+xml"), bytes).await;
        let centre = async |reply: &Reply| {
            assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json);
            *server.picture(auth, id_of(&reply.json["current"]), 64).await.get_pixel(32, 32)
        };

        // A plain one renders.
        assert!(is(centre(&upload_svg(svg(GREEN_RECT)).await).await, GREEN));

        // A red PNG in a file, and as a data URL: neither may appear.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("secret.png");
        let red = encode(&image_of(100, 100, |_, _| RED), ImageFormat::Png);
        std::fs::write(&file, &red).unwrap();
        let path = file.display();
        let data = base64::engine::general_purpose::STANDARD.encode(&red);
        // A vector file too, which `resvg` would draw without any raster decoder, if `usvg` were let to read it.
        let vector = dir.path().join("secret.svg");
        std::fs::write(&vector, svg(r#"<rect width="100" height="100" fill="red"/>"#)).unwrap();
        let vector = vector.display();
        for body in [
            format!(r#"<image href="{vector}" width="100" height="100"/>"#),
            format!(r#"<image href="file://{vector}" width="100" height="100"/>"#),
            format!(r#"<image href="{path}" width="100" height="100"/>"#),
            format!(r#"<image xlink:href="file://{path}" width="100" height="100"/>"#),
            r#"<image href="secret.png" width="100" height="100"/>"#.to_owned(),
            format!(r#"<image href="data:image/png;base64,{data}" width="100" height="100"/>"#),
            r#"<image href="data:image/svg+xml;utf8,&lt;svg xmlns='http://www.w3.org/2000/svg' width='100' height='100'&gt;&lt;rect width='100' height='100' fill='red'/&gt;&lt;/svg&gt;" width="100" height="100"/>"#.to_owned(),
            format!(r#"<filter id="f" x="0" y="0" width="1" height="1"><feImage href="{path}"/></filter><rect width="100" height="100" filter="url(#f)"/>"#),
            format!(r#"<use href="{path}#a"/>"#),
            format!(r#"<style>@import url("file://{path}"); rect {{ fill: url("file://{path}"); }}</style>"#),
        ] {
            let pixel = centre(&upload_svg(svg(&body)).await).await;
            assert_eq!(pixel.0[3], 0, "{body}: {pixel:?}");
        }
        // Text without fonts: drawn as nothing, no error. A script: ignored.
        let pixel = centre(&upload_svg(svg(r#"<text x="0" y="60" font-size="80">WW</text>"#)).await).await;
        assert_eq!(pixel.0[3], 0);
        let pixel = centre(&upload_svg(svg(&format!("<script>alert(1)</script>{GREEN_RECT}"))).await).await;
        assert!(is(pixel, GREEN));
        server.refill_limits();

        // A DOCTYPE, with or without entities.
        for text in [
            format!(r#"<!DOCTYPE svg>{}"#, String::from_utf8(svg(GREEN_RECT)).unwrap()),
            format!(
                r#"<?xml version="1.0"?><!DOCTYPE svg [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;">]>{}"#,
                String::from_utf8(svg("<text>&b;</text>")).unwrap()
            ),
            format!(
                r#"<!DOCTYPE svg [<!ENTITY x SYSTEM "file://{path}">]>{}"#,
                String::from_utf8(svg("<text>&x;</text>")).unwrap()
            ),
        ] {
            upload_svg(text.into_bytes()).await.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        }
        // 64 levels are fine, 65 are not; 10 000 elements are fine, 10 001 are not.
        assert_eq!(upload_svg(nested_svg(64)).await.status, StatusCode::CREATED);
        upload_svg(nested_svg(65)).await.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        assert_eq!(upload_svg(svg(&"<g/>".repeat(9_999))).await.status, StatusCode::CREATED);
        upload_svg(svg(&"<g/>".repeat(10_000))).await.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        // Not UTF-8, gzipped (SVGZ), not XML, not SVG, a size outside 1 to 8192.
        for bytes in [
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"><title>\xff</title></svg>".to_vec(),
            vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00],
            b"not xml".to_vec(),
            b"<html/>".to_vec(),
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="9000" height="10"/>"#.to_vec(),
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="0.2" height="10"/>"#.to_vec(),
        ] {
            upload_svg(bytes).await.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        }
        // The SVG's own crop, in its intrinsic size: the right half of a green-left, blue-right square.
        let halves = svg(r##"<rect width="50" height="100" fill="#00ff00"/><rect x="50" width="50" height="100" fill="#0000ff"/>"##);
        let reply = server.upload_picture(auth, "x=50&y=0&size=50", Some("image/svg+xml"), halves).await;
        assert!(is(centre(&reply).await, BLUE));
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The history, the pick, the removal and the delete

db_test! {
    async fn the_history_keeps_five_and_never_evicts_the_current_one(pool: PgPool) {
        let server = pictures_server(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        let mut ids = Vec::new();
        for _ in 0..5 {
            ids.push(server.uploaded(auth, png(RED), "image/png").await.0);
        }
        let [p1, p2, p3, p4, p5] = ids[..] else { unreachable!() };
        // The oldest is current: the next upload evicts the second oldest.
        assert_eq!(server.pick(auth, p1).await.status, StatusCode::OK);
        let (p6, answer) = server.uploaded(auth, png(GREEN), "image/png").await;
        assert_eq!(history(&answer), [p6, p5, p4, p3, p1]);
        assert!(!server.picture_dir(alice, p2).exists());
        assert!(server.picture_dir(alice, p1).exists());
        assert_eq!(server.image(Some(auth), &p2.to_string(), "64").await.status, StatusCode::NOT_FOUND);
        // The current one is new: the oldest goes now.
        let (p7, answer) = server.uploaded(auth, png(BLUE), "image/png").await;
        assert_eq!(history(&answer), [p7, p6, p5, p4, p3]);
        assert!(!server.picture_dir(alice, p1).exists());
        // The oldest picked again: the second oldest goes.
        server.pick(auth, p3).await;
        let (p8, answer) = server.uploaded(auth, png(WHITE), "image/png").await;
        assert_eq!(history(&answer), [p8, p7, p6, p5, p3]);
        assert!(!server.picture_dir(alice, p4).exists());
        assert_eq!(server.count("SELECT count(*) FROM profile_pictures").await, 5);
        // One folder per row, nothing else.
        let mut folders: Vec<Uuid> = std::fs::read_dir(server.avatars().join(alice.to_string()))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_str().unwrap().parse().unwrap())
            .collect();
        folders.sort();
        let mut expected = history(&answer);
        expected.sort();
        assert_eq!(folders, expected);
        assert_eq!(std::fs::read_dir(server.state.config().data_dir.join("tmp/avatars")).unwrap().count(), 0);
    }
}

db_test! {
    async fn pick_removal_and_delete_move_the_time_forward(pool: PgPool) {
        let server = pictures_server(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let (bob, bob_cookie) = server.logged_in("bob@example.com", "bob").await;
        let auth = Auth::Cookie(&cookie);
        // Nothing yet: no current, no time.
        assert_eq!(server.my_pictures(auth).await, json!({ "current": null, "updated_at": null, "pictures": [] }));
        assert_eq!(server.remove(auth).await.json["updated_at"], Value::Null);

        let (a, answer) = server.uploaded(auth, png(RED), "image/png").await;
        let mut last = parse_time(&answer["updated_at"]);
        let (b, answer) = server.uploaded(auth, png(GREEN), "image/png").await;
        let time = parse_time(&answer["updated_at"]);
        assert!(time > last);
        last = time;
        // Whole milliseconds.
        assert_eq!(last.nanosecond() % 1_000_000, 0);
        assert_eq!(server.updated_at(alice).await, Some(last));

        // The pick.
        let reply = server.pick(auth, a).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["current"], json!(a));
        assert_eq!(history(&reply.json), [b, a]);
        let time = parse_time(&reply.json["updated_at"]);
        assert!(time > last);
        last = time;
        // The current one again: nothing changes.
        let reply = server.pick(auth, a).await;
        assert_eq!(parse_time(&reply.json["updated_at"]), last);
        // Unknown, another user's, malformed: `404` / `422`.
        let (bobs, _) = server.uploaded(Auth::Cookie(&bob_cookie), png(BLUE), "image/png").await;
        server.pick(auth, Uuid::now_v7()).await.assert_error(StatusCode::NOT_FOUND, "not_found");
        server.pick(auth, bobs).await.assert_error(StatusCode::NOT_FOUND, "not_found");
        server.refill_limits();
        let reply = server.put(CURRENT, json!({ "picture_id": "nope" })).session(&cookie).send().await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");

        // The removal: no current, a later time; the picture stays in the history.
        let reply = server.remove(auth).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(reply.json["current"], Value::Null);
        assert_eq!(history(&reply.json), [b, a]);
        let time = parse_time(&reply.json["updated_at"]);
        assert!(time > last);
        last = time;
        // Again: nothing changes.
        assert_eq!(parse_time(&server.remove(auth).await.json["updated_at"]), last);

        // Delete from the history, not current: the time stays.
        server.pick(auth, b).await;
        last = server.updated_at(alice).await.unwrap();
        let reply = server.delete_picture(auth, &a.to_string()).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        assert_eq!(history(&reply.json), [b]);
        assert_eq!(reply.json["current"], json!(b));
        assert_eq!(parse_time(&reply.json["updated_at"]), last);
        assert!(!server.picture_dir(alice, a).exists());
        // Delete the current one: a removal too.
        let reply = server.delete_picture(auth, &b.to_string()).await;
        assert_eq!(reply.json, json!({ "current": null, "updated_at": reply.json["updated_at"], "pictures": [] }));
        assert!(parse_time(&reply.json["updated_at"]) > last);
        assert!(!server.picture_dir(alice, b).exists());
        // Gone, another user's, malformed.
        server.delete_picture(auth, &b.to_string()).await.assert_error(StatusCode::NOT_FOUND, "not_found");
        server.delete_picture(auth, &bobs.to_string()).await.assert_error(StatusCode::NOT_FOUND, "not_found");
        server.delete_picture(auth, "not-an-id").await.assert_error(StatusCode::NOT_FOUND, "not_found");
        assert!(server.picture_dir(bob, bobs).exists());
    }
}

db_test! {
    async fn every_change_is_at_least_a_millisecond_after_the_last(pool: PgPool) {
        let server = pictures_server(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        let (a, _) = server.uploaded(auth, png(RED), "image/png").await;
        let (b, _) = server.uploaded(auth, png(GREEN), "image/png").await;
        // A time ahead of the clock (another replica's clock, say): each change still moves it on, by 1 ms.
        server.update_user("UPDATE users SET profile_picture_updated_at = date_trunc('milliseconds', now()) + interval '1 hour' WHERE id = $1", alice).await;
        let mut last = server.updated_at(alice).await.unwrap();
        for step in 0..6 {
            let reply = match step % 3 {
                0 => server.pick(auth, a).await,
                1 => server.pick(auth, b).await,
                _ => server.remove(auth).await,
            };
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
            let time = parse_time(&reply.json["updated_at"]);
            assert_eq!(time, last + time::Duration::milliseconds(1), "{step}");
            last = time;
        }
        // Many quick changes at the clock's own pace: strictly increasing.
        server.update_user("UPDATE users SET profile_picture_updated_at = now() - interval '1 hour' WHERE id = $1", alice).await;
        let mut last = server.updated_at(alice).await.unwrap();
        for step in 0..20 {
            let reply = server.pick(auth, if step % 2 == 0 { a } else { b }).await;
            let time = parse_time(&reply.json["updated_at"]);
            assert!(time > last, "{step}");
            last = time;
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Serving

db_test! {
    async fn who_may_see_a_picture(pool: PgPool) {
        let server = pictures_server(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let (_, bob_cookie) = server.logged_in("bob@example.com", "bob").await;
        let alice_device = server.pair(&cookie, None).await;
        let bob_device = server.pair(&bob_cookie, None).await;
        let auth = Auth::Cookie(&cookie);
        let (old, _) = server.uploaded(auth, png(RED), "image/png").await;
        let (current, _) = server.uploaded(auth, png(GREEN), "image/png").await;
        let status = async |auth: Option<Auth<'_>>, picture: Uuid, size: &str| {
            server.image(auth, &picture.to_string(), size).await.status
        };
        let bob = Some(Auth::Cookie(&bob_cookie));

        // The owner: every picture, with the cookie or the bearer token.
        for who in [Auth::Cookie(&cookie), Auth::Bearer(&alice_device.access)] {
            for picture in [old, current] {
                for size in ["64", "128", "256", "512"] {
                    assert_eq!(status(Some(who), picture, size).await, StatusCode::OK);
                }
            }
        }
        // Another logged-in user: the current one only.
        assert_eq!(status(bob, current, "64").await, StatusCode::OK);
        assert_eq!(status(bob, old, "64").await, StatusCode::NOT_FOUND);
        // Another user's bearer token: nothing of Alice's.
        assert_eq!(status(Some(Auth::Bearer(&bob_device.access)), current, "64").await, StatusCode::NOT_FOUND);
        // No credential: `401`.
        assert_eq!(status(None, current, "64").await, StatusCode::UNAUTHORIZED);
        // Guessed IDs, bad sizes, malformed IDs: `404`.
        assert_eq!(status(Some(auth), Uuid::now_v7(), "64").await, StatusCode::NOT_FOUND);
        for size in ["32", "064", "+64", "64.0", "1024", "", "x"] {
            assert_eq!(server.image(Some(auth), &current.to_string(), size).await.status, StatusCode::NOT_FOUND, "{size}");
        }
        assert_eq!(server.image(Some(auth), "not-an-id", "64").await.status, StatusCode::NOT_FOUND);
        assert_eq!(server.image(Some(auth), &current.simple().to_string(), "64").await.status, StatusCode::OK);

        // After a removal it is history: Bob no longer sees it, Alice does.
        server.remove(auth).await;
        assert_eq!(status(bob, current, "64").await, StatusCode::NOT_FOUND);
        assert_eq!(status(Some(auth), current, "64").await, StatusCode::OK);
        server.pick(auth, current).await;
        assert_eq!(status(bob, current, "64").await, StatusCode::OK);

        // A private default does not hide it (ADR 0081 § 4).
        server.update_user("UPDATE users SET default_visibility = 'private' WHERE id = $1", alice).await;
        assert_eq!(status(bob, current, "64").await, StatusCode::OK);
        // Disabled, pending deletion, a tombstone: `404` to everyone else.
        for (disable, restore) in [
            ("UPDATE users SET is_active = false WHERE id = $1", "UPDATE users SET is_active = true WHERE id = $1"),
            (
                "UPDATE users SET deletion_requested_at = now() WHERE id = $1",
                "UPDATE users SET deletion_requested_at = NULL WHERE id = $1",
            ),
        ] {
            server.update_user(disable, alice).await;
            assert_eq!(status(bob, current, "64").await, StatusCode::NOT_FOUND, "{disable}");
            server.update_user(restore, alice).await;
            assert_eq!(status(bob, current, "64").await, StatusCode::OK, "{restore}");
        }
        server.update_user(
            "UPDATE users SET deleted_at = now(), is_active = false, email = NULL, username = NULL, password_hash = NULL WHERE id = $1",
            alice,
        ).await;
        assert_eq!(status(bob, current, "64").await, StatusCode::NOT_FOUND);
    }
}

db_test! {
    /// Only a `200` of the picture route and of the SGDB image routes is cacheable; every error of those routes, and
    /// every answer of any other API route, is `no-store`.
    async fn only_successful_picture_and_sgdb_images_are_cacheable(pool: PgPool) {
        let fake = super::sgdb::FakeSgdb::new();
        let server = super::sgdb::server_with(pool, &fake, None);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        let (id, _) = server.uploaded(auth, png(RED), "image/png").await;
        let cache = |headers: &HeaderMap| headers[header::CACHE_CONTROL].to_str().unwrap().to_owned();

        let picture = server.image(Some(auth), &id.to_string(), "64").await;
        assert_eq!(picture.status, StatusCode::OK);
        assert_eq!(cache(&picture.headers), "private, max-age=31536000, immutable");
        let icon = server.get("/api/v1/sgdb/games/5254/image?kind=icon").session(&cookie).send_raw().await;
        assert_eq!(icon.status(), StatusCode::OK);
        assert_eq!(cache(icon.headers()), "private, max-age=86400");
        // Served from the cache this time: the same headers.
        let hit = server.get("/api/v1/sgdb/games/5254/image?kind=icon").session(&cookie).send_raw().await;
        assert_eq!(hit.status(), StatusCode::OK);
        assert_eq!(cache(hit.headers()), "private, max-age=86400");

        // The errors of the same routes.
        for (what, status, headers) in [
            ("an unknown picture", server.image(Some(auth), &Uuid::now_v7().to_string(), "64").await),
            ("a size that does not exist", server.image(Some(auth), &id.to_string(), "65").await),
            ("no session", server.image(None, &id.to_string(), "64").await),
        ].map(|(what, fetched)| (what, fetched.status, fetched.headers)) {
            assert!(!status.is_success(), "{what}: {status}");
            assert_eq!(cache(&headers), "no-store", "{what}");
        }
        for uri in [
            "/api/v1/sgdb/games/0/image?kind=icon",
            "/api/v1/sgdb/games/5254/image?kind=frame",
            "/api/v1/sgdb/games/5254/assets/1/image",
        ] {
            let reply = server.get(uri).session(&cookie).send_raw().await;
            assert!(!reply.status().is_success(), "{uri}: {}", reply.status());
            assert_eq!(cache(reply.headers()), "no-store", "{uri}");
        }
        let anonymous = server.get("/api/v1/sgdb/games/5254/image?kind=icon").send_raw().await;
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(cache(anonymous.headers()), "no-store");
        // Any other API answer.
        for uri in [PICTURES, "/api/v1/me", "/api/v1/server-info", "/api/v1/sgdb/games/5254/assets?kind=icon"] {
            let reply = server.get(uri).session(&cookie).send_raw().await;
            assert_eq!(reply.status(), StatusCode::OK, "{uri}");
            assert_eq!(cache(reply.headers()), "no-store", "{uri}");
        }
    }
}

db_test! {
    async fn a_picture_has_its_headers_and_a_cache_lifetime(pool: PgPool) {
        let server = pictures_server(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        let (id, _) = server.uploaded(auth, png(RED), "image/png").await;
        let fetched = server.image(Some(auth), &id.to_string(), "128").await;
        assert_eq!(fetched.status, StatusCode::OK);
        assert_eq!(fetched.headers[header::CONTENT_TYPE], "image/webp");
        assert_eq!(fetched.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(fetched.headers[header::CONTENT_SECURITY_POLICY], "sandbox");
        assert_eq!(fetched.headers[header::CACHE_CONTROL], "private, max-age=31536000, immutable");
        assert_eq!(decode_webp(&fetched.bytes).dimensions(), (128, 128));
        // A `404` of the same route, and the JSON routes, keep `no-store`.
        let missing = server.image(Some(auth), &Uuid::now_v7().to_string(), "128").await;
        assert_eq!(missing.headers[header::CACHE_CONTROL], "no-store");
        let reply = server.get(PICTURES).session(&cookie).send().await;
        assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
        // No audit row for any picture change.
        server.pick(auth, id).await;
        server.remove(auth).await;
        server.delete_picture(auth, &id.to_string()).await;
        assert_eq!(server.count("SELECT count(*) FROM audit_log WHERE action LIKE '%picture%'").await, 0);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Credentials and limits

db_test! {
    async fn a_device_needs_can_upload_to_change_the_picture(pool: PgPool) {
        let server = pictures_server(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let full = server.pair(&cookie, None).await;
        let limited = server.pair(&cookie, None).await;
        server.set_device_flag(limited.device, "can_upload", false).await;

        // A full device syncs both ways, without a cookie, an `Origin` or the CSRF header.
        let (id, _) = server.uploaded(Auth::Bearer(&full.access), png(RED), "image/png").await;
        assert_eq!(server.my_pictures(Auth::Bearer(&full.access)).await["current"], json!(id));
        assert_eq!(server.pick(Auth::Bearer(&full.access), id).await.status, StatusCode::OK);

        // The limited one reads, and changes nothing.
        let auth = Auth::Bearer(&limited.access);
        assert_eq!(server.my_pictures(auth).await["current"], json!(id));
        assert_eq!(server.image(Some(auth), &id.to_string(), "512").await.status, StatusCode::OK);
        server.upload_picture(auth, "", Some("image/png"), png(RED)).await.assert_error(StatusCode::FORBIDDEN, "devices.upload_not_allowed");
        server.pick(auth, id).await.assert_error(StatusCode::FORBIDDEN, "devices.upload_not_allowed");
        server.remove(auth).await.assert_error(StatusCode::FORBIDDEN, "devices.upload_not_allowed");
        server.delete_picture(auth, &id.to_string()).await.assert_error(StatusCode::FORBIDDEN, "devices.upload_not_allowed");
        assert_eq!(server.count("SELECT count(*) FROM profile_pictures").await, 1);
        assert!(server.updated_at(alice).await.is_some());

        // A cookie write needs the CSRF header.
        server.refill_limits();
        let reply = server.delete(CURRENT).session(&cookie).without_csrf_header().send().await;
        reply.assert_error(StatusCode::FORBIDDEN, "csrf.rejected");
    }
}

db_test! {
    async fn a_pending_password_change_blocks_the_picture_routes(pool: PgPool) {
        let server = pictures_server(pool);
        server.user("carol@example.com", "carol", USER_ROLE_ID, true).await;
        let cookie = server.login("carol@example.com", PASSWORD).await;
        let auth = Auth::Cookie(&cookie);
        let reply = server.get(PICTURES).session(&cookie).send().await;
        reply.assert_error(StatusCode::FORBIDDEN, "auth.password_change_required");
        server.upload_picture(auth, "", Some("image/png"), png(RED)).await.assert_error(StatusCode::FORBIDDEN, "auth.password_change_required");
        server.remove(auth).await.assert_error(StatusCode::FORBIDDEN, "auth.password_change_required");
        let fetched = server.image(Some(auth), &Uuid::now_v7().to_string(), "64").await;
        assert_eq!(fetched.status, StatusCode::FORBIDDEN);
    }
}

db_test! {
    async fn picture_writes_are_limited_per_user(pool: PgPool) {
        let server = pictures_server(pool);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let (_, bob_cookie) = server.logged_in("bob@example.com", "bob").await;
        server.refill_limits();
        let remove = async |cookie: &str| server.delete(CURRENT).session(cookie).send().await;
        // A burst of 10 writes of any kind, refused or not.
        for n in 0..10 {
            let reply = if n == 0 {
                server.call(Method::POST, PICTURES).session(&cookie).raw_body_as(Body::from(png(RED)), Some("image/gif")).send().await
            } else {
                remove(&cookie).await
            };
            assert_ne!(reply.status, StatusCode::TOO_MANY_REQUESTS, "{n}");
        }
        let reply = remove(&cookie).await;
        reply.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        assert_eq!(reply.headers[header::RETRY_AFTER], "120");
        let reply = server.call(Method::POST, PICTURES).session(&cookie).raw_body_as(Body::from(png(RED)), Some("image/png")).send().await;
        reply.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        // Reads are not limited; another user has their own budget.
        assert_eq!(server.get(PICTURES).session(&cookie).send().await.status, StatusCode::OK);
        assert_eq!(remove(&bob_cookie).await.status, StatusCode::OK);
        // One more every 2 minutes: 30 an hour.
        server.clock().advance(Duration::from_secs(120));
        assert_eq!(remove(&cookie).await.status, StatusCode::OK);
        remove(&cookie).await.assert_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
}

db_test! {
    async fn no_free_slot_is_busy_and_a_slow_conversion_is_invalid(pool: PgPool) {
        let slots = ConversionSlots::new(1, Duration::from_millis(100), Duration::from_secs(10));
        let server = server_with(pool.clone(), slots);
        let (_, cookie) = server.logged_in("alice@example.com", "alice").await;
        let auth = Auth::Cookie(&cookie);
        let held = server.state.picture_slots().hold().await;
        let reply = server.upload_picture(auth, "", Some("image/png"), png(RED)).await;
        reply.assert_error(StatusCode::SERVICE_UNAVAILABLE, "pictures.busy");
        assert_eq!(reply.headers[header::RETRY_AFTER], "5");
        drop(held);
        server.uploaded(auth, png(RED), "image/png").await;

        // No time at all for the result: `422`, no row, no files; the slot comes back when the work ends.
        let slots = ConversionSlots::new(2, Duration::from_secs(10), Duration::ZERO);
        let server = server_with(pool, slots);
        let (bob, cookie) = server.logged_in("bob@example.com", "bob").await;
        let reply = server.upload_picture(Auth::Cookie(&cookie), "", Some("image/png"), encode(&quadrants(), ImageFormat::Png)).await;
        reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "pictures.invalid");
        assert_eq!(server.count("SELECT count(*) FROM profile_pictures WHERE user_id = (SELECT id FROM users WHERE username = 'bob')").await, 0);
        assert!(!server.avatars().join(bob.to_string()).exists());
        for _ in 0..500 {
            if server.state.picture_slots().available() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(server.state.picture_slots().available(), 2);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The purge and the sweep

db_test! {
    async fn the_purge_deletes_the_users_picture_folder(pool: PgPool) {
        let server = pictures_server(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let (bob, bob_cookie) = server.logged_in("bob@example.com", "bob").await;
        let (a1, _) = server.uploaded(Auth::Cookie(&cookie), png(RED), "image/png").await;
        server.uploaded(Auth::Cookie(&cookie), png(GREEN), "image/png").await;
        let (b1, _) = server.uploaded(Auth::Cookie(&bob_cookie), png(BLUE), "image/png").await;
        server.update_user(
            "UPDATE users SET is_active = false, deletion_requested_at = now() - interval '400 days' WHERE id = $1",
            alice,
        ).await;
        let report = deletion::purge_due(
            server.pool(),
            server.state.blobs().as_ref(),
            server.state.pictures(),
            server.state.config().trash_retention_days,
            OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
        assert_eq!(report.purged, 1);
        assert!(!server.avatars().join(alice.to_string()).exists());
        assert!(!server.picture_dir(alice, a1).exists());
        assert_eq!(server.count("SELECT count(*) FROM profile_pictures").await, 1);
        assert_eq!(server.updated_at(alice).await, None);
        assert!(server.picture_dir(bob, b1).exists());

        // A user without a folder purges too.
        let (carol, _) = server.logged_in("carol@example.com", "carol").await;
        server.update_user(
            "UPDATE users SET is_active = false, deletion_requested_at = now() - interval '400 days' WHERE id = $1",
            carol,
        ).await;
        let report = deletion::purge_due(
            server.pool(),
            server.state.blobs().as_ref(),
            server.state.pictures(),
            server.state.config().trash_retention_days,
            OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
        assert_eq!((report.purged, report.failed), (1, 0));
    }
}

db_test! {
    async fn the_sweep_deletes_old_picture_folders_without_rows(pool: PgPool) {
        let server = pictures_server(pool);
        let (alice, cookie) = server.logged_in("alice@example.com", "alice").await;
        let (bob, _) = server.logged_in("bob@example.com", "bob").await;
        let (kept, _) = server.uploaded(Auth::Cookie(&cookie), png(RED), "image/png").await;
        let avatars = server.avatars();
        let temp = server.state.config().data_dir.join("tmp/avatars");
        let alice_dir = avatars.join(alice.to_string());
        let folder = |path: PathBuf| {
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("512.webp"), b"x").unwrap();
            path
        };
        // In Alice's folder: her picture (old, with a row), an old and a young orphan. In Bob's: an old folder named
        // after Alice's picture, which has a row, but not of Bob.
        let old_orphan = folder(alice_dir.join(Uuid::now_v7().to_string()));
        let young_orphan = folder(alice_dir.join(Uuid::now_v7().to_string()));
        let bob_dir_picture = folder(avatars.join(bob.to_string()).join(kept.to_string()));
        set_mtime(&server.picture_dir(alice, kept), 48 * HOUR);
        set_mtime(&old_orphan, 25 * HOUR);
        set_mtime(&bob_dir_picture, 25 * HOUR);
        // Empty user folders: old and young. A name that is no ID is never touched.
        let empty_old = avatars.join(Uuid::now_v7().to_string());
        let empty_young = avatars.join(Uuid::now_v7().to_string());
        let stranger = avatars.join("lost+found");
        for dir in [&empty_old, &empty_young, &stranger] {
            std::fs::create_dir(dir).unwrap();
        }
        set_mtime(&empty_old, 25 * HOUR);
        set_mtime(&stranger, 25 * HOUR);
        // Bob's folder gets old once its picture folder is in it; Alice's stays young (her upload just changed it).
        set_mtime(&avatars.join(bob.to_string()), 25 * HOUR);
        // Temp folders: old and young.
        let temp_old = folder(temp.join(Uuid::now_v7().to_string()));
        let temp_young = folder(temp.join(Uuid::now_v7().to_string()));
        set_mtime(&temp_old, 25 * HOUR);

        let report = gc::sweep_picture_orphans(server.pool(), server.state.pictures(), gc::GRACE).await.unwrap();
        assert_eq!(report, gc::PictureSweepReport { pictures: 2, users: 2, temps: 1 });
        assert!(server.picture_dir(alice, kept).exists());
        assert!(!old_orphan.exists());
        assert!(young_orphan.exists());
        // Bob's folder held only the orphan, and was old before the sweep: it goes with it.
        assert!(!avatars.join(bob.to_string()).exists());
        assert!(!empty_old.exists());
        assert!(empty_young.exists());
        assert!(stranger.exists());
        assert!(!temp_old.exists());
        assert!(temp_young.exists());
        // The picture is still served.
        assert_eq!(server.image(Some(Auth::Cookie(&cookie)), &kept.to_string(), "512").await.status, StatusCode::OK);

        // With no minimum age (tests only), the young ones go too, never a folder with a row.
        let report = gc::sweep_picture_orphans(server.pool(), server.state.pictures(), Duration::ZERO).await.unwrap();
        assert_eq!(report, gc::PictureSweepReport { pictures: 1, users: 1, temps: 1 });
        assert!(server.picture_dir(alice, kept).exists());
        assert!(alice_dir.exists());
        assert!(stranger.exists());
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Avatars in the lists

db_test! {
    async fn the_current_picture_is_the_avatar_everywhere(pool: PgPool) {
        let server = pictures_server(pool);
        let alice: Player = server.social_player("alice").await;
        let viewer: Player = server.social_player("viewer").await;
        let (root, admin_cookie) = server.admin().await;
        let (picture, _) = server.uploaded(Auth::Cookie(&alice.cookie), png(RED), "image/png").await;

        // The own account, through the cookie and the bearer token.
        let me = server.get("/api/v1/me").session(&alice.cookie).send().await;
        assert_eq!(me.json["avatar"], json!(picture));
        let me = server.get("/api/v1/me").bearer(&alice.access).send().await;
        assert_eq!(me.json["avatar"], json!(picture));
        let me = server.get("/api/v1/me").session(&admin_cookie).send().await;
        assert_eq!(me.json["avatar"], Value::Null);
        // The admin users list.
        let users = server.get("/api/v1/admin/users").session(&admin_cookie).send().await;
        let row = users.json.as_array().unwrap().iter().find(|user| user["id"] == json!(alice.id)).unwrap().clone();
        assert_eq!(row["avatar"], json!(picture));
        let row = users.json.as_array().unwrap().iter().find(|user| user["id"] == json!(root)).unwrap().clone();
        assert_eq!(row["avatar"], Value::Null);

        // Rankings, the profile and the live feed.
        let (local, _) = server.social_game(&alice, Some(100), "Celeste", None).await;
        let start = OffsetDateTime::now_utc() - time::Duration::hours(2);
        server.play(&alice, local, start, 600, "tracked", "public").await;
        let reply = server.put(
            &format!("/api/v1/presence/{local}"),
            json!({
                "started_at": protocol::WireTime::try_from(OffsetDateTime::now_utc() - time::Duration::minutes(5)).unwrap().to_string(),
                "visibility": "public",
            }),
        ).bearer(&alice.access).send().await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let ranking = server.ranking(&viewer.cookie, "window=week").await;
        assert_eq!(ranking["entries"][0]["user"]["avatar"], json!(picture));
        let profile = server.profile(&viewer.cookie, alice.id).await;
        assert_eq!(profile["user"]["avatar"], json!(picture));
        assert_eq!(profile["now_playing"][0]["user"]["avatar"], json!(picture));
        let feed = server.get("/api/v1/presence").session(&viewer.cookie).send().await;
        assert_eq!(feed.json["entries"][0]["user"]["avatar"], json!(picture), "{}", feed.json);

        // After a removal the lists name no picture at once.
        server.remove(Auth::Cookie(&alice.cookie)).await;
        let profile = server.profile(&viewer.cookie, alice.id).await;
        assert_eq!(profile["user"]["avatar"], Value::Null);
        let ranking = server.ranking(&viewer.cookie, "window=week").await;
        assert_eq!(ranking["entries"][0]["user"]["avatar"], Value::Null);
        let me = server.get("/api/v1/me").session(&alice.cookie).send().await;
        assert_eq!(me.json["avatar"], Value::Null);
    }
}
