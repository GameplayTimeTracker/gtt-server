//! The admin catalog merge ([ADR 0082], [ADR 0085]): the cookie only, and `catalog.merge`. Without a session
//! `401 auth.unauthenticated`, without the permission `403 auth.forbidden`; the permission is checked before the path
//! and the body.
//!
//! - `GET /api/v1/admin/games?q=&merged=&unverified=&after=&limit=` ([`list`]): the catalog, by the lower-cased name
//!   and the ID. `q` is a text that the name contains, case ignored (trimmed; empty is no filter; at most 200
//!   characters, else `422 { q: validation.out_of_range }`). Merged games are hidden unless `merged=true`.
//!   `limit` is 1 to 100 (default 50), else `422 { limit: validation.out_of_range }`; a cursor that does not decode is
//!   `422 { after: validation.invalid_body }`, a query that does not parse `422 { query: validation.invalid_body }`.
//! - `GET /api/v1/admin/games/{id}/merge-preview?into=` ([`preview`]): what the merge would do; writes nothing.
//! - `POST /api/v1/admin/games/{id}/merge` `{ into_game_id }` ([`merge`]): the merge ([`crate::catalog::merge`]) and
//!   its audit entry `catalog.merge`, in one transaction.
//!
//! An unknown game (or an `{id}` that is not a UUID) is `404`; a game into itself `409 catalog.same_game`; a source or
//! target that is merged already `409 catalog.already_merged`.
//!
//! [ADR 0082]: ../../../../docs/decisions/0082-c3-wire-types-their-release-and-the-s3-routes.md
//! [ADR 0085]: ../../../../docs/decisions/0085-the-catalog-merge-and-the-fold.md

use axum::{
    Json,
    extract::{Path, Query, State, rejection::QueryRejection},
};
use protocol::{
    CATALOG_PAGE_DEFAULT, CATALOG_PAGE_MAX, CatalogMergePreview, CatalogMergePreviewQuery,
    CatalogMergeRequest, CatalogMergeResult, CatalogPage, CatalogQuery,
};
use serde_json::json;
use uuid::Uuid;

use crate::{
    AppState,
    api::ApiJson,
    audit,
    auth::{CatalogMerge, RequirePermission},
    catalog::{self, ListFilter, QUERY_MAX_CHARS},
    error::{ApiError, FieldError},
    request_context::RequestContext,
};

type Merger = RequirePermission<CatalogMerge>;

/// A game ID from the path. One that does not parse names nothing: `404`.
fn parse_id(id: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(id).map_err(|_| ApiError::NotFound)
}

/// The checked query of the list. See the module docs.
fn list_filter(query: CatalogQuery) -> Result<ListFilter, ApiError> {
    let limit = query.limit.unwrap_or(CATALOG_PAGE_DEFAULT);
    if !(1..=CATALOG_PAGE_MAX).contains(&limit) {
        return Err(ApiError::field("limit", FieldError::OutOfRange));
    }
    let q = query
        .q
        .map(|q| q.trim().to_owned())
        .filter(|q| !q.is_empty());
    if q.as_ref()
        .is_some_and(|q| q.chars().count() > QUERY_MAX_CHARS)
    {
        return Err(ApiError::field("q", FieldError::OutOfRange));
    }
    let after = query
        .after
        .as_deref()
        .map(|cursor| {
            catalog::decode_cursor(cursor).ok_or(ApiError::field("after", FieldError::InvalidBody))
        })
        .transpose()?;
    Ok(ListFilter {
        q,
        merged: query.merged.unwrap_or(false),
        unverified: query.unverified.unwrap_or(false),
        after,
        limit,
    })
}

/// `GET /api/v1/admin/games` (`catalog.merge`): one page of the catalog. See the module docs.
pub async fn list(
    State(state): State<AppState>,
    _admin: Merger,
    query: Result<Query<CatalogQuery>, QueryRejection>,
) -> Result<Json<CatalogPage>, ApiError> {
    let Query(query) = query.map_err(|_| ApiError::field("query", FieldError::InvalidBody))?;
    let filter = list_filter(query)?;
    let mut conn = state.db().acquire().await?;
    Ok(Json(catalog::list(&mut conn, &filter).await?))
}

/// `GET /api/v1/admin/games/{id}/merge-preview?into=` (`catalog.merge`): what the merge of `{id}` into `into` would
/// do. Writes nothing.
pub async fn preview(
    State(state): State<AppState>,
    _admin: Merger,
    Path(id): Path<String>,
    query: Result<Query<CatalogMergePreviewQuery>, QueryRejection>,
) -> Result<Json<CatalogMergePreview>, ApiError> {
    let source = parse_id(&id)?;
    let Query(query) = query.map_err(|_| ApiError::field("query", FieldError::InvalidBody))?;
    let mut conn = state.db().acquire().await?;
    Ok(Json(catalog::preview(&mut conn, source, query.into).await?))
}

/// `POST /api/v1/admin/games/{id}/merge {into_game_id}` (`catalog.merge`): merges `{id}` into `into_game_id`, in one
/// transaction with the audit entry `catalog.merge` (the admin as actor, the source game as target, and the counts).
pub async fn merge(
    State(state): State<AppState>,
    context: RequestContext,
    admin: Merger,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<CatalogMergeRequest>,
) -> Result<Json<CatalogMergeResult>, ApiError> {
    let source = parse_id(&id)?;
    let mut tx = state.db().begin().await?;
    let result = catalog::merge(&mut tx, source, body.into_game_id).await?;
    audit::record(
        &mut tx,
        audit::Entry {
            actor_user_id: Some(admin.user.id),
            action: "catalog.merge",
            target: Some(("game", source)),
            details: Some(json!({
                "into_game_id": result.into_game_id,
                "user_games_moved": result.user_games_moved,
                "user_games_folded": result.user_games_folded,
                "external_ids_moved": result.external_ids_moved,
            })),
            ip: context.client_ip,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(result))
}
