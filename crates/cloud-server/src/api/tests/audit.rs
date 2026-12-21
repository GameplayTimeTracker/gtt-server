//! The audit log view and its CSV export ([ADR 0086]): the permission, the order and the paging, the filters, deleted
//! users, the details, the errors, and the CSV with its protections. The actions the code writes are checked against
//! the protocol's list by a scan of the source.
//!
//! [ADR 0086]: ../../../../../docs/decisions/0086-the-audit-log-view-and-its-csv-export.md

use std::collections::BTreeSet;

use axum::{body::to_bytes, http::header};
use protocol::{AUDIT_ACTIONS, AUDIT_TARGET_TYPES, AuditPage};
use time::OffsetDateTime;

use super::*;
use crate::{audit_view, deletion};

const AUDIT: &str = "/api/v1/admin/audit";
const EXPORT: &str = "/api/v1/admin/audit/export";

/// An `audit_log` row at `at` (RFC 3339), with the ID `id` (a number, so the order of IDs is known).
struct Row<'a> {
    id: u128,
    at: &'a str,
    actor: Option<Uuid>,
    action: &'a str,
    target: Option<(&'a str, Uuid)>,
    details: Option<Value>,
    ip: Option<&'a str>,
}

fn row<'a>(id: u128, at: &'a str, action: &'a str) -> Row<'a> {
    Row {
        id,
        at,
        actor: None,
        action,
        target: None,
        details: None,
        ip: None,
    }
}

fn uuid(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

impl Server {
    async fn put_audit(&self, row: Row<'_>) {
        sqlx::query(
            "INSERT INTO audit_log (id, actor_user_id, action, target_type, target_id, details, ip, created_at)
             VALUES ($1, $2, $3, $4, $5, $6::jsonb, $7::inet, $8::timestamptz)",
        )
        .bind(uuid(row.id))
        .bind(row.actor)
        .bind(row.action)
        .bind(row.target.map(|t| t.0))
        .bind(row.target.map(|t| t.1))
        .bind(row.details.map(|d| d.to_string()))
        .bind(row.ip)
        .bind(row.at)
        .execute(self.pool())
        .await
        .unwrap();
    }

    async fn audit_page(&self, cookie: &str, query: &str) -> Reply {
        self.get(&format!("{AUDIT}{query}"))
            .session(cookie)
            .send()
            .await
    }

    /// The IDs (as the numbers of [`uuid`]) of a page.
    async fn page_ids(&self, cookie: &str, query: &str) -> Vec<u128> {
        let reply = self.audit_page(cookie, query).await;
        assert_eq!(reply.status, StatusCode::OK, "{query}: {}", reply.json);
        ids(&reply.json)
    }

    /// The export as `(head, text)`.
    async fn export(&self, cookie: &str, query: &str) -> (axum::http::response::Parts, String) {
        let response = self
            .get(&format!("{EXPORT}{query}"))
            .session(cookie)
            .send_raw()
            .await;
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, usize::MAX).await.unwrap();
        (parts, String::from_utf8(bytes.to_vec()).unwrap())
    }
}

fn ids(page: &Value) -> Vec<u128> {
    page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap().parse::<Uuid>().unwrap().as_u128())
        .collect()
}

/// The records of a CSV text (without the BOM): RFC 4180, every cell quoted.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').expect("the BOM");
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut cell = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        assert_eq!(c, '"', "a cell starts with a quote");
        loop {
            match chars.next().expect("the cell ends") {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => break,
                other => cell.push(other),
            }
        }
        record.push(std::mem::take(&mut cell));
        match chars.next() {
            Some(',') => {}
            Some('\r') => {
                assert_eq!(chars.next(), Some('\n'));
                records.push(std::mem::take(&mut record));
            }
            None => {
                records.push(std::mem::take(&mut record));
                break;
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    records
}

/// A tombstone: the user is deleted through the API, and purged.
async fn purge_user(server: &Server, admin: &str, id: Uuid) {
    server
        .delete(&format!("/api/v1/admin/users/{id}"))
        .session(admin)
        .send()
        .await
        .assert_status(StatusCode::OK);
    sqlx::query("UPDATE users SET deletion_requested_at = deletion_requested_at - interval '40 days' WHERE id = $1")
        .bind(id)
        .execute(server.pool())
        .await
        .unwrap();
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
}

impl Reply {
    fn assert_status(&self, status: StatusCode) {
        assert_eq!(self.status, status, "{}", self.json);
    }
}

db_test! {
    async fn the_audit_routes_need_a_session_with_audit_read(pool: PgPool) {
        let server = Server::new(pool);
        let (_admin_id, admin) = server.admin().await;
        let (_, user) = server.logged_in("alice@example.com", "alice").await;
        let (_, other) = server.logged_in("bob@example.com", "bob").await;
        let device = server.pair(&other, None).await;

        for uri in [AUDIT, EXPORT] {
            server.get(uri).send().await.assert_error(StatusCode::UNAUTHORIZED, "auth.unauthenticated");
            server.get(uri).session(&user).send().await.assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
            // The permission comes before the query.
            server.get(&format!("{uri}?limit=0")).session(&user).send().await
                .assert_error(StatusCode::FORBIDDEN, "auth.forbidden");
            let reply = server.get(uri).bearer(&device.access).send().await;
            assert!(
                reply.status == StatusCode::UNAUTHORIZED || reply.status == StatusCode::FORBIDDEN,
                "{uri}: {}", reply.json
            );
            assert_eq!(server.get(uri).session(&admin).send_raw().await.status(), StatusCode::OK);
        }
        // Reading the log writes nothing.
        let before = server.audit().await.len();
        server.audit_page(&admin, "").await;
        server.export(&admin, "").await;
        assert_eq!(server.audit().await.len(), before);
    }
}

db_test! {
    async fn entries_come_newest_first_and_page_by_keyset(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        // Five entries at one instant (so the ID breaks the tie), one older, one newer.
        let same = "2026-03-01T10:00:00.250Z";
        server.put_audit(row(1, "2026-03-01T09:00:00Z", "user.create")).await;
        for id in [10, 11, 12, 13, 14] {
            server.put_audit(row(id, same, "user.update")).await;
        }
        server.put_audit(row(20, "2026-03-01T11:00:00Z", "user.disable")).await;
        // The admin's login is not an audit row; the bootstrap is not run here, so only these exist.
        assert_eq!(server.page_ids(&admin, "").await, vec![20, 14, 13, 12, 11, 10, 1]);

        // Pages of 3, and the last page has no `next_before`.
        let mut seen = Vec::new();
        let mut query = "?limit=3".to_owned();
        let mut pages = 0;
        loop {
            let reply = server.audit_page(&admin, &query).await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
            seen.extend(ids(&reply.json));
            pages += 1;
            match reply.json["next_before"].as_str() {
                Some(next) => {
                    assert_eq!(next, uuid(*seen.last().unwrap()).to_string());
                    query = format!("?limit=3&before={next}");
                }
                None => break,
            }
        }
        assert_eq!(pages, 3);
        assert_eq!(seen, vec![20, 14, 13, 12, 11, 10, 1]);

        // Exactly a full page is the last one.
        let reply = server.audit_page(&admin, "?limit=7").await;
        assert!(reply.json["next_before"].is_null());
        // `before` in the middle of a tie.
        assert_eq!(server.page_ids(&admin, &format!("?before={}", uuid(12))).await, vec![11, 10, 1]);
        // The created time has milliseconds, UTC.
        let page: AuditPage = serde_json::from_value(server.audit_page(&admin, &format!("?before={}&limit=1", uuid(20))).await.json).unwrap();
        assert_eq!(page.entries[0].created_at.to_string(), "2026-03-01T10:00:00.250Z");
        assert_eq!(page.entries[0].action, "user.update");
        // The default page is 50.
        for id in 100..160 {
            server.put_audit(row(id, "2026-04-01T00:00:00Z", "user.update")).await;
        }
        assert_eq!(server.page_ids(&admin, "").await.len(), 50);
        assert_eq!(server.page_ids(&admin, "?limit=200").await.len(), 67);
    }
}

db_test! {
    async fn the_filters_combine(pool: PgPool) {
        let server = Server::new(pool);
        let (admin_id, admin) = server.admin().await;
        let (alice, _) = server.logged_in("alice@example.com", "Ålice").await;
        let (bob, _) = server.logged_in("bob@example.com", "bob").await;
        let device = uuid(900);
        server.put_audit(Row { actor: Some(admin_id), target: Some(("user", alice)), ..row(1, "2026-01-01T00:00:00Z", "user.update") }).await;
        server.put_audit(Row { actor: Some(admin_id), target: Some(("user", bob)), ..row(2, "2026-01-02T00:00:00Z", "user.disable") }).await;
        server.put_audit(Row { actor: Some(alice), target: Some(("device", device)), ..row(3, "2026-01-03T00:00:00Z", "device.revoke") }).await;
        server.put_audit(Row { actor: None, target: Some(("user", alice)), ..row(4, "2026-01-04T00:00:00Z", "user.purge") }).await;
        server.put_audit(Row { actor: Some(admin_id), target: Some(("device", alice)), ..row(5, "2026-01-05T00:00:00Z", "device.update") }).await;
        server.put_audit(row(6, "2026-01-06T00:00:00Z", "settings.registration_mode")).await;

        // The user, by ID: actor or target of type user (entry 5 has a device with the same ID).
        assert_eq!(server.page_ids(&admin, &format!("?user={alice}")).await, vec![4, 3, 1]);
        assert_eq!(server.page_ids(&admin, &format!("?user={bob}")).await, vec![2]);
        assert_eq!(server.page_ids(&admin, &format!("?user={}", Uuid::new_v4())).await, Vec::<u128>::new());
        // By name: NFKC and lower case. "Ålice" with a precomposed Å (U+00C5) is found by a decomposed form and by
        // lower case, and a full-width "ＢＯＢ" is "bob".
        assert_eq!(server.page_ids(&admin, "?user=%C3%A5lice").await, vec![4, 3, 1]);
        assert_eq!(server.page_ids(&admin, "?user=A%CC%8Alice").await, vec![4, 3, 1]);
        assert_eq!(server.page_ids(&admin, "?user=%EF%BC%A2%EF%BC%AF%EF%BC%A2").await, vec![2]);
        assert_eq!(server.page_ids(&admin, "?user=nobody").await, Vec::<u128>::new());
        let reply = server.audit_page(&admin, "?user=nobody").await;
        assert!(reply.json["next_before"].is_null());
        // An empty `user` is no filter.
        assert_eq!(server.page_ids(&admin, "?user=").await.len(), 6);

        // Time: `from` is included, `to` is not.
        assert_eq!(server.page_ids(&admin, "?from=2026-01-02T00:00:00Z&to=2026-01-05T00:00:00Z").await, vec![4, 3, 2]);
        assert_eq!(server.page_ids(&admin, "?from=2026-01-06T00:00:00.000Z").await, vec![6]);
        assert_eq!(server.page_ids(&admin, "?to=2026-01-01T00:00:00Z").await, Vec::<u128>::new());
        // An offset (`+` as `%2B`).
        assert_eq!(server.page_ids(&admin, "?from=2026-01-06T01:00:00%2B01:00").await, vec![6]);

        assert_eq!(server.page_ids(&admin, "?action=user.disable").await, vec![2]);
        assert_eq!(server.page_ids(&admin, "?target_type=device").await, vec![5, 3]);
        assert_eq!(server.page_ids(&admin, "?target_type=user").await, vec![4, 2, 1]);
        assert_eq!(server.page_ids(&admin, "?target_type=game").await, Vec::<u128>::new());
        // Combined, and with paging.
        assert_eq!(server.page_ids(&admin, &format!("?user={alice}&target_type=user&from=2026-01-02T00:00:00Z")).await, vec![4]);
        assert_eq!(server.page_ids(&admin, &format!("?user={admin_id}&action=user.update&target_type=user")).await, vec![1]);
        assert_eq!(server.page_ids(&admin, &format!("?user={alice}&limit=1&before={}", uuid(4))).await, vec![3]);
    }
}

db_test! {
    async fn a_deleted_user_shows_as_deleted_with_the_id(pool: PgPool) {
        let server = Server::new(pool);
        let (admin_id, admin) = server.admin().await;
        let (alice, _) = server.logged_in("alice@example.com", "alice").await;
        let (carol, _) = server.logged_in("carol@example.com", "carol").await;
        // Carol acted before, and is the target of an admin action.
        server.put_audit(Row { actor: Some(carol), target: Some(("user", carol)), ip: Some("192.0.2.9"), ..row(1, "2026-01-01T00:00:00Z", "user.update") }).await;
        server.put_audit(Row { actor: Some(admin_id), target: Some(("user", alice)), ..row(2, "2026-01-02T00:00:00Z", "user.update") }).await;
        purge_user(&server, &admin, carol).await;

        let reply = server.audit_page(&admin, &format!("?user={carol}")).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.json);
        let page: AuditPage = serde_json::from_value(reply.json).unwrap();
        // Entry 1; the delete request (the admin as actor, carol as target); the purge (no actor, carol as target).
        let actions: Vec<_> = page.entries.iter().map(|e| e.action.as_str()).collect();
        assert_eq!(actions, vec!["user.purge", "user.delete_request", "user.update"]);
        let gone = protocol::AuditUser { id: carol, username: None, deleted: true };
        let first = page.entries.last().unwrap();
        assert_eq!(first.actor.as_ref(), Some(&gone));
        assert_eq!(first.target_user.as_ref(), Some(&gone));
        assert_eq!(first.ip.as_deref(), Some("192.0.2.9"));
        let request = &page.entries[1];
        assert_eq!(request.actor.as_ref().unwrap().username.as_deref(), Some("root"));
        assert!(!request.actor.as_ref().unwrap().deleted);
        assert_eq!(request.target_user.as_ref(), Some(&gone));
        let purge = &page.entries[0];
        assert!(purge.actor.is_none());
        assert_eq!(purge.target_user.as_ref(), Some(&gone));

        // The name no longer finds her; the ID does.
        assert_eq!(server.page_ids(&admin, "?user=carol").await, Vec::<u128>::new());
        // The live user is shown with the name, and a non-user target has no `target_user`.
        let reply = server.audit_page(&admin, &format!("?user={alice}&limit=1")).await;
        assert_eq!(reply.json["entries"][0]["target_user"], json!({ "id": alice, "username": "alice", "deleted": false }));
        // The CSV says "deleted user".
        let (_, text) = server.export(&admin, &format!("?user={carol}")).await;
        let records = parse_csv(&text);
        assert_eq!(records.len(), 4);
        let last = records.last().unwrap();
        assert_eq!(&last[2..7], &[carol.to_string(), "deleted user".into(), "user".into(), carol.to_string(), "deleted user".into()]);
        assert_eq!(records[1][2], "", "the purge has no actor");
        assert_eq!(records[1][3], "");
    }
}

db_test! {
    async fn details_are_flattened(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        server.put_audit(Row {
            details: Some(json!({ "display_name": { "before": null, "after": "Ada" }, "roles": ["admin", "user"], "n": 3, "empty": {} })),
            ..row(1, "2026-01-01T00:00:00Z", "user.update")
        }).await;
        let long = "x".repeat(1500);
        server.put_audit(Row { details: Some(json!({ "long": long })), ..row(2, "2026-01-02T00:00:00Z", "user.update") }).await;
        let many: serde_json::Map<String, Value> = (0..150).map(|i| (format!("k{i:03}"), json!(i))).collect();
        server.put_audit(Row { details: Some(Value::Object(many)), ..row(3, "2026-01-03T00:00:00Z", "user.update") }).await;
        server.put_audit(row(4, "2026-01-04T00:00:00Z", "user.update")).await;

        let reply = server.audit_page(&admin, "").await;
        let entries = reply.json["entries"].as_array().unwrap();
        assert_eq!(entries[0]["details"], json!([]));
        assert_eq!(entries[1]["details"].as_array().unwrap().len(), 100);
        assert_eq!(entries[2]["details"][0]["value"].as_str().unwrap().len(), 1000);
        // `jsonb` sorts keys by length, then bytes; the flattening keeps the order it reads.
        let keys: Vec<_> = entries[3]["details"].as_array().unwrap().iter()
            .map(|d| (d["key"].as_str().unwrap(), d["value"].as_str().unwrap())).collect();
        assert_eq!(keys.len(), 6);
        for pair in [("display_name.after", "Ada"), ("display_name.before", "null"), ("roles.0", "admin"), ("roles.1", "user"), ("n", "3"), ("empty", "{}")] {
            assert!(keys.contains(&pair), "{pair:?} in {keys:?}");
        }
    }
}

db_test! {
    async fn bad_filters_are_422_with_the_field(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        server.put_audit(row(1, "2026-01-01T00:00:00Z", "user.update")).await;
        let unknown = Uuid::new_v4();
        let cases: Vec<(String, &str, &str)> = vec![
            ("?action=user.delete".into(), "action", "validation.invalid_body"),
            ("?action=".into(), "action", "validation.invalid_body"),
            ("?target_type=snapshot".into(), "target_type", "validation.invalid_body"),
            ("?limit=0".into(), "limit", "validation.out_of_range"),
            ("?limit=201".into(), "limit", "validation.out_of_range"),
            ("?limit=many".into(), "limit", "validation.invalid_body"),
            ("?limit=-1".into(), "limit", "validation.invalid_body"),
            ("?from=yesterday".into(), "from", "validation.invalid_body"),
            ("?to=2026-01-01".into(), "to", "validation.invalid_body"),
            ("?before=x".into(), "before", "validation.invalid_body"),
            (format!("?before={unknown}"), "before", "validation.invalid_body"),
            ("?colour=red".into(), "query", "validation.invalid_body"),
        ];
        for (query, field, code) in &cases {
            let reply = server.audit_page(&admin, query).await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"][field], *code, "{query}: {}", reply.json);
        }
        // The export takes the filters only.
        for (query, field, code) in [
            ("?action=nope", "action", "validation.invalid_body"),
            ("?target_type=nope", "target_type", "validation.invalid_body"),
            ("?from=x", "from", "validation.invalid_body"),
            ("?limit=5", "query", "validation.invalid_body"),
            ("?before=x", "before", "validation.invalid_body"),
        ] {
            let reply = server.get(&format!("{EXPORT}{query}")).session(&admin).send().await;
            reply.assert_error(StatusCode::UNPROCESSABLE_ENTITY, "validation.failed");
            assert_eq!(reply.json["details"][field], code, "{query}: {}", reply.json);
        }
        // Every action and target type of the lists is accepted.
        for action in AUDIT_ACTIONS {
            server.audit_page(&admin, &format!("?action={action}")).await.assert_status(StatusCode::OK);
        }
        for target in AUDIT_TARGET_TYPES {
            server.audit_page(&admin, &format!("?target_type={target}")).await.assert_status(StatusCode::OK);
        }
    }
}

db_test! {
    async fn the_export_is_a_safe_csv_file(pool: PgPool) {
        let server = Server::new(pool);
        let (admin_id, admin) = server.admin().await;
        let (alice, _) = server.logged_in("alice@example.com", "alice").await;
        // A username that starts with a formula character cannot be registered, but the cell must be safe anyway.
        sqlx::query("UPDATE users SET username = '=HYPERLINK(\"x\")' WHERE id = $1")
            .bind(alice).execute(server.pool()).await.unwrap();
        server.put_audit(Row {
            actor: Some(alice), target: Some(("user", admin_id)), ip: Some("203.0.113.5"),
            details: Some(json!({ "a": "=1+1", "b": "+x", "c": "say \"hi\"", "d": "line\nbreak", "e": "@y", "f": "-z" })),
            ..row(1, "2026-02-03T04:05:06.789Z", "user.update")
        }).await;
        server.put_audit(Row { details: Some(json!({ "=x": "v" })), ..row(2, "2026-02-04T00:00:00Z", "settings.registration_mode") }).await;

        let (parts, text) = server.export(&admin, "").await;
        assert_eq!(parts.status, StatusCode::OK);
        let h = |name| parts.headers.get(name).unwrap().to_str().unwrap().to_owned();
        assert_eq!(h(header::CONTENT_TYPE), "text/csv; charset=utf-8");
        let disposition = h(header::CONTENT_DISPOSITION);
        assert!(disposition.starts_with("attachment; filename=\"audit-"), "{disposition}");
        let stem = disposition.split("filename=\"audit-").nth(1).unwrap();
        let stamp = &stem[..15];
        assert!(stem[15..].starts_with(".csv\""), "{disposition}");
        let (date, time) = stamp.split_once('-').unwrap();
        assert!(date.len() == 8 && time.len() == 6 && stamp.replace('-', "").bytes().all(|b| b.is_ascii_digit()), "{stamp}");
        assert!(disposition.contains("filename*=UTF-8''audit-"));
        assert_eq!(h(header::X_CONTENT_TYPE_OPTIONS), "nosniff");
        assert_eq!(h(header::CONTENT_SECURITY_POLICY), "sandbox");
        assert_eq!(h(header::CACHE_CONTROL), "no-store");

        assert!(text.starts_with('\u{feff}'));
        assert!(text.ends_with("\r\n"));
        assert!(!text.replace("\r\n", "").contains('\r') || text.contains("\"'\r"), "only CRLF ends a record");
        let records = parse_csv(&text);
        assert_eq!(records[0], ["time", "action", "actor_id", "actor", "target_type", "target_id", "target", "ip", "details"]);
        assert_eq!(records.len(), 3);
        // Newest first; the entry without actor or target has empty cells; a detail key is defused only at the start.
        assert_eq!(records[1], ["2026-02-04T00:00:00.000Z", "settings.registration_mode", "", "", "", "", "", "", "'=x=v"]);
        assert_eq!(records[2][0], "2026-02-03T04:05:06.789Z");
        assert_eq!(records[2][1], "user.update");
        assert_eq!(records[2][2], alice.to_string());
        assert_eq!(records[2][3], "'=HYPERLINK(\"x\")", "the username starts with =");
        assert_eq!(&records[2][4..7], &["user".to_owned(), admin_id.to_string(), "root".to_owned()]);
        assert_eq!(records[2][7], "203.0.113.5");
        assert_eq!(records[2][8], "a==1+1; b=+x; c=say \"hi\"; d=line\nbreak; e=@y; f=-z");
        // The raw text has the quotes doubled and the apostrophe inside the quotes.
        assert!(text.contains("\"'=HYPERLINK(\"\"x\"\")\""), "{text}");

        // Cells that start with a tab or a carriage return.
        let mut cell = String::new();
        audit_view::push_cell(&mut cell, "\tx");
        assert_eq!(cell, "\"'\tx\"");
    }
}

db_test! {
    async fn the_export_applies_the_filters_and_has_a_header_when_empty(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        let (alice, _) = server.logged_in("alice@example.com", "alice").await;
        server.put_audit(Row { actor: Some(alice), ..row(1, "2026-01-01T00:00:00Z", "user.update") }).await;
        server.put_audit(Row { actor: Some(alice), ..row(2, "2026-01-02T00:00:00Z", "device.revoke") }).await;
        server.put_audit(row(3, "2026-01-03T00:00:00Z", "user.update")).await;

        let actions = |text: &str| parse_csv(text).iter().skip(1).map(|r| r[1].clone()).collect::<Vec<_>>();
        let (_, text) = server.export(&admin, "?user=ALICE").await;
        assert_eq!(actions(&text), ["device.revoke", "user.update"]);
        let (_, text) = server.export(&admin, "?action=user.update&from=2026-01-02T00:00:00Z").await;
        assert_eq!(actions(&text), ["user.update"]);
        let (_, text) = server.export(&admin, "?user=nobody").await;
        assert_eq!(text.strip_prefix('\u{feff}').unwrap(), "\"time\",\"action\",\"actor_id\",\"actor\",\"target_type\",\"target_id\",\"target\",\"ip\",\"details\"\r\n");
        let (_, text) = server.export(&admin, "?target_type=game").await;
        assert_eq!(parse_csv(&text).len(), 1);
    }
}

db_test! {
    async fn the_export_stops_at_100000_rows(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        sqlx::query(
            "INSERT INTO audit_log (id, action, created_at)
             SELECT ('00000000-0000-7000-8000-' || lpad(to_hex(n), 12, '0'))::uuid, 'user.update',
                    timestamptz '2026-01-01' + n * interval '1 second'
             FROM generate_series(1, 100001) AS n",
        )
        .execute(server.pool())
        .await
        .unwrap();
        let (_, text) = server.export(&admin, "").await;
        let records = parse_csv(&text);
        assert_eq!(records.len(), 1 + 100_000);
        // The newest first: the oldest row (n = 1) is the one that is left out.
        assert_eq!(records[1][0], "2026-01-02T03:46:41.000Z");
        assert_eq!(records[100_000][0], "2026-01-01T00:00:02.000Z");
    }
}

db_test! {
    async fn an_admin_runs_one_export_at_once(pool: PgPool) {
        let server = Server::new(pool);
        let (_, admin) = server.admin().await;
        let second = server.user("second@example.com", "second", ADMIN_ROLE_ID, false).await;
        let _ = second;
        let other = server.login("second@example.com", PASSWORD).await;
        // More pages than the body channel holds, so that an unread body keeps the producer (and its slot) busy.
        sqlx::query(
            "INSERT INTO audit_log (id, action, created_at)
             SELECT gen_random_uuid(), 'user.update', now() - n * interval '1 second' FROM generate_series(1, 5000) AS n",
        )
        .execute(server.pool())
        .await
        .unwrap();
        let first = server.get(EXPORT).session(&admin).send_raw().await;
        assert_eq!(first.status(), StatusCode::OK);
        let refused = server.get(EXPORT).session(&admin).send_raw().await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refused.headers().get(header::RETRY_AFTER).unwrap(), "5");
        let body: Value = serde_json::from_slice(&to_bytes(refused.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_eq!(body["code"], "rate_limited");
        // The list is not an export, and another admin has a slot of their own.
        server.audit_page(&admin, "").await.assert_status(StatusCode::OK);
        let other_export = server.get(EXPORT).session(&other).send_raw().await;
        assert_eq!(other_export.status(), StatusCode::OK);
        drop(other_export);

        // A body read to its end frees the slot.
        let text = String::from_utf8(to_bytes(first.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
        assert_eq!(parse_csv(&text).len(), 1 + 5000);
        let mut status = StatusCode::TOO_MANY_REQUESTS;
        for _ in 0..50 {
            let again = server.get(EXPORT).session(&admin).send_raw().await;
            status = again.status();
            if status == StatusCode::OK {
                // A dropped body frees it too.
                drop(again);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(status, StatusCode::OK);
    }
}

/// The source files of the server, without the test modules: `(path, text before the first `#[cfg(test)]`)`.
fn source_files() -> Vec<(String, String)> {
    fn walk(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            if path.is_dir() {
                if name != "tests" {
                    walk(&path, out);
                }
            } else if name.ends_with(".rs") && name != "tests.rs" {
                let text = std::fs::read_to_string(&path).unwrap();
                let code = text.split("#[cfg(test)]").next().unwrap().to_owned();
                out.push((path.display().to_string(), code));
            }
        }
    }
    let mut files = Vec::new();
    walk(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    files
}

/// The text of every string literal in `line` that is exactly `<area>.<verb>` in lower case.
fn dotted_literals(text: &str) -> BTreeSet<String> {
    text.split('"')
        .skip(1)
        .step_by(2)
        .filter(|s| {
            s.split_once('.').is_some_and(|(a, b)| {
                [a, b].iter().all(|p| {
                    !p.is_empty() && p.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
                })
            })
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_action_the_code_writes_is_in_the_protocol_list() {
    let files = source_files();
    let mut written = BTreeSet::new();
    for (path, code) in &files {
        let in_admin = path.ends_with("api/admin.rs");
        let mut lines = code.lines().peekable();
        while let Some(line) = lines.next() {
            let line = line.trim();
            // `action: "user.purge",`
            if let Some(rest) = line.strip_prefix("action:") {
                written.extend(dotted_literals(rest));
            }
            // `admin.rs`: the literals that stand alone on a line (the `record` call), and the `let action = if` chain.
            if in_admin && line.starts_with('"') && line.ends_with("\",") {
                written.extend(dotted_literals(line));
            }
            if in_admin && line.starts_with("let action = if") {
                for next in lines.by_ref().take(6) {
                    written.extend(dotted_literals(next));
                    if next.trim() == "};" {
                        break;
                    }
                }
            }
        }
    }
    assert!(
        written.len() >= 15,
        "the scan finds the actions: {written:?}"
    );
    let listed: BTreeSet<String> = AUDIT_ACTIONS.iter().map(|a| (*a).to_owned()).collect();
    let missing: Vec<_> = written.difference(&listed).collect();
    assert!(missing.is_empty(), "AUDIT_ACTIONS lacks {missing:?}");

    // The other way: every listed action is in the source as a literal.
    let all: String = files.iter().map(|(_, code)| code.as_str()).collect();
    for action in AUDIT_ACTIONS {
        assert!(
            all.contains(&format!("\"{action}\"")),
            "{action} is listed but no code writes it"
        );
    }
}

#[test]
fn every_target_type_the_code_writes_is_in_the_protocol_list() {
    let mut written = BTreeSet::new();
    for (path, code) in source_files() {
        let in_admin = path.ends_with("api/admin.rs");
        for line in code.lines() {
            let line = line.trim();
            // `target: Some(("user", id)),` and, in the admin `record` calls, `Some(("invite", id)),`.
            if (line.starts_with("target:") || (in_admin && line.starts_with("Some((\"")))
                && let Some((_, rest)) = line.split_once("Some((\"")
            {
                written.insert(rest.split('"').next().unwrap().to_owned());
            }
        }
    }
    assert!(
        written.len() >= 4,
        "the scan finds the target types: {written:?}"
    );
    let listed: BTreeSet<String> = AUDIT_TARGET_TYPES.iter().map(|a| (*a).to_owned()).collect();
    assert!(
        written.is_subset(&listed),
        "AUDIT_TARGET_TYPES lacks {:?}",
        written.difference(&listed)
    );
    assert_eq!(written, listed, "every listed target type is written");
}
