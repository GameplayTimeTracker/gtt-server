//! The audit log view and its CSV export ([ADR 0086]): the cookie only, and `audit.read`. Without a session
//! `401 auth.unauthenticated`, without the permission `403 auth.forbidden`; the permission is checked before the
//! query. Neither route writes an audit row: reading the log is not an admin write.
//!
//! - `GET /api/v1/admin/audit?user=&from=&to=&action=&target_type=&before=&limit=` ([`list`]): one page, newest first.
//!   A filter that does not pass is `422` with the field's name: `limit` outside 1 to 200 `validation.out_of_range`;
//!   `action` or `target_type` not in the lists, a `from`, `to` or `before` that does not parse, and a `before` that
//!   names no entry, `validation.invalid_body`; any other query problem `{ query: validation.invalid_body }`.
//! - `GET /api/v1/admin/audit/export?user=&from=&to=&action=&target_type=` ([`export`]): the same filters as a CSV
//!   file, at most [`AUDIT_EXPORT_MAX_ROWS`] rows, streamed in pages of [`EXPORT_PAGE`] rows through the body channel
//!   of [`crate::downloads`]. An admin who runs an export on this replica gets `429 rate_limited` with
//!   `Retry-After: 5` for a second one; the slot lives in the producer task, so a client that reads nothing frees it
//!   at the stall timeout.
//!
//! Choices that the ADR leaves open:
//!
//! - The first page of an export is read before the response head, so a database fault is a `500`, not a cut file.
//! - A `user` filter that is empty or only spaces is no filter. A text that parses as a UUID is an ID, never a name.
//! - A target user whose row is gone (cannot happen: users are never deleted) counts as deleted.
//! - An export whose filter matches nothing (an unknown username) is a file with the header row only.
//!
//! [ADR 0086]: ../../../../docs/decisions/0086-the-audit-log-view-and-its-csv-export.md

use axum::{
    Json,
    body::Body,
    extract::{Query, State, rejection::QueryRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use protocol::{
    AUDIT_EXPORT_MAX_ROWS, AUDIT_PAGE_DEFAULT, AuditExportQuery, AuditPage, AuditQuery, WireTime,
    codes,
};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState,
    audit_view::{self, Filter, Found},
    auth::{AuditRead, RequirePermission},
    downloads::{
        ARCHIVE_RETRY_AFTER_SECS, BodySender, ProduceError, channel, content_disposition,
        download_headers, finish,
    },
    error::{ApiError, FieldError},
    hardening::DOWNLOAD_STALL_TIMEOUT,
};

/// Rows of one database page, and of one chunk of the export body.
pub const EXPORT_PAGE: u32 = 500;

type Reader = RequirePermission<AuditRead>;

type RawQuery = Result<Query<Vec<(String, String)>>, QueryRejection>;

/// The error of a query that did not parse: the field that fails, else `query`.
fn query_error(raw: &RawQuery) -> ApiError {
    let field = raw
        .as_ref()
        .ok()
        .and_then(|Query(pairs)| {
            pairs.iter().find_map(|(key, value)| match key.as_str() {
                "from" => value.parse::<WireTime>().is_err().then_some("from"),
                "to" => value.parse::<WireTime>().is_err().then_some("to"),
                "before" => Uuid::try_parse(value).is_err().then_some("before"),
                "limit" => value.parse::<u32>().is_err().then_some("limit"),
                _ => None,
            })
        })
        .unwrap_or("query");
    ApiError::field(field, FieldError::InvalidBody)
}

/// A `check()` failure of the protocol as an error: its field and code.
fn check_error((field, code): (&'static str, &'static str)) -> ApiError {
    ApiError::field(
        field,
        if code == codes::VALIDATION_OUT_OF_RANGE {
            FieldError::OutOfRange
        } else {
            FieldError::InvalidBody
        },
    )
}

/// `GET /api/v1/admin/audit` (`audit.read`): one page. See the module docs.
pub async fn list(
    State(state): State<AppState>,
    _reader: Reader,
    raw: RawQuery,
    query: Result<Query<AuditQuery>, QueryRejection>,
) -> Result<Json<AuditPage>, ApiError> {
    let Ok(Query(query)) = query else {
        return Err(query_error(&raw));
    };
    query.check().map_err(check_error)?;
    let limit = query.limit.unwrap_or(AUDIT_PAGE_DEFAULT);
    let mut conn = state.db().acquire().await?;
    let before = match query.before {
        None => None,
        Some(id) => Some(
            audit_view::cursor_of(&mut conn, id)
                .await?
                .ok_or_else(|| ApiError::field("before", FieldError::InvalidBody))?,
        ),
    };
    let Some(filter) = audit_view::resolve_filter(&mut conn, &query.filters()).await? else {
        return Ok(Json(AuditPage {
            entries: Vec::new(),
            next_before: None,
        }));
    };
    let mut found = audit_view::fetch(&mut conn, &filter, before, i64::from(limit) + 1).await?;
    let more = found.len() > limit as usize;
    found.truncate(limit as usize);
    let next_before = more.then(|| found.last().map(|f| f.entry.id)).flatten();
    Ok(Json(AuditPage {
        entries: found.into_iter().map(|f| f.entry).collect(),
        next_before,
    }))
}

/// `GET /api/v1/admin/audit/export` (`audit.read`): the CSV. See the module docs.
pub async fn export(
    State(state): State<AppState>,
    reader: Reader,
    raw: RawQuery,
    query: Result<Query<AuditExportQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Ok(Query(query)) = query else {
        return Err(query_error(&raw));
    };
    query.check().map_err(check_error)?;
    let slot = state
        .audit_export_slots()
        .try_acquire(reader.user.id)
        .ok_or(ApiError::RateLimited {
            retry_after_secs: ARCHIVE_RETRY_AFTER_SECS,
        })?;
    let filter = audit_view::resolve_filter(&mut *state.db().acquire().await?, &query).await?;
    let first = match &filter {
        Some(filter) => {
            audit_view::fetch(
                &mut *state.db().acquire().await?,
                filter,
                None,
                i64::from(EXPORT_PAGE.min(AUDIT_EXPORT_MAX_ROWS)),
            )
            .await?
        }
        None => Vec::new(),
    };

    let now = OffsetDateTime::now_utc();
    let name = format!(
        "audit-{:04}{:02}{:02}-{:02}{:02}{:02}.csv",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    let headers = download_headers("text/csv; charset=utf-8", content_disposition(&name, &name));
    let (sender, body) = channel(DOWNLOAD_STALL_TIMEOUT, Some(slot), None);
    let pool = state.db().clone();
    let id = reader.user.id;
    tokio::spawn(async move {
        let result = produce(&pool, filter, first, &sender).await;
        finish(sender, result, "audit export", id);
    });
    Ok((StatusCode::OK, headers, Body::new(body)).into_response())
}

/// Sends the file: the BOM and the header with the first page, then the next pages by keyset, up to the row cap.
async fn produce(
    pool: &sqlx::PgPool,
    filter: Option<Filter>,
    first: Vec<Found>,
    sender: &BodySender,
) -> Result<(), ProduceError> {
    let cap = u64::from(AUDIT_EXPORT_MAX_ROWS);
    let mut sent = 0u64;
    let mut page = first;
    let mut head = Some(format!("{}{}", audit_view::BOM, audit_view::CSV_HEADER));
    loop {
        let mut text = head.take().unwrap_or_default();
        for found in &page {
            audit_view::push_row(&mut text, &found.entry);
        }
        if !text.is_empty() {
            sender.send(Bytes::from(text)).await?;
        }
        sent += page.len() as u64;
        let full = page.len() as u64 == u64::from(EXPORT_PAGE);
        let Some(last) = page.last().map(|f| f.cursor) else {
            return Ok(());
        };
        let (true, Some(filter)) = (full && sent < cap, filter.as_ref()) else {
            return Ok(());
        };
        let limit = u64::from(EXPORT_PAGE).min(cap - sent);
        page = audit_view::fetch(
            &mut *pool.acquire().await.map_err(anyhow::Error::from)?,
            filter,
            Some(last),
            i64::try_from(limit).map_err(anyhow::Error::from)?,
        )
        .await
        .map_err(anyhow::Error::from)?;
    }
}
