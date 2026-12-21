//! Reads `audit_log` for the admin view and its CSV export ([ADR 0086]): the filters, the keyset paging, the details
//! flattened to key and value pairs, and the CSV text. The routes are in [`crate::api::audit`]; the writer is
//! [`crate::audit`].
//!
//! [ADR 0086]: ../../../docs/decisions/0086-the-audit-log-view-and-its-csv-export.md

use protocol::{
    AUDIT_DETAIL_VALUE_MAX_CHARS, AUDIT_DETAILS_MAX, AuditDetail, AuditEntry, AuditExportQuery,
    AuditUser, WireTime,
};
use serde_json::Value;
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::validate;

/// Exports that one admin may run at once on one replica.
pub const EXPORTS_PER_ADMIN: usize = 1;

/// The shown name of a purged user in the CSV.
pub const DELETED_USER_TEXT: &str = "deleted user";

/// The filters of a query, resolved: the `user` text is a user ID now.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// The actor or the target (of type `user`).
    pub user: Option<Uuid>,
    pub from: Option<OffsetDateTime>,
    pub to: Option<OffsetDateTime>,
    pub action: Option<String>,
    pub target_type: Option<String>,
}

/// Resolves the `user` filter: an ID as it is, else a username in its NFKC, lower-cased form. `None` when the name
/// is unknown (and so nothing matches). A tombstone has no username, so a name never finds one.
pub async fn resolve_filter(
    conn: &mut PgConnection,
    query: &AuditExportQuery,
) -> Result<Option<Filter>, sqlx::Error> {
    let user = match query
        .user
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        None => None,
        Some(text) => match Uuid::try_parse(text) {
            Ok(id) => Some(id),
            Err(_) => {
                let found: Option<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM users
                     WHERE lower(normalize(username, NFKC)) = $1 AND deleted_at IS NULL",
                )
                .bind(validate::username_key(text))
                .fetch_optional(&mut *conn)
                .await?;
                match found {
                    Some(id) => Some(id),
                    None => return Ok(None),
                }
            }
        },
    };
    Ok(Some(Filter {
        user,
        from: query.from.map(OffsetDateTime::from),
        to: query.to.map(OffsetDateTime::from),
        action: query.action.clone(),
        target_type: query.target_type.clone(),
    }))
}

/// The position of an entry in the order: `(created_at, id)`.
pub type Cursor = (OffsetDateTime, Uuid);

/// The cursor of the entry with this ID, if it exists.
pub async fn cursor_of(conn: &mut PgConnection, id: Uuid) -> Result<Option<Cursor>, sqlx::Error> {
    let at: Option<OffsetDateTime> =
        sqlx::query_scalar("SELECT created_at FROM audit_log WHERE id = $1")
            .bind(id)
            .fetch_optional(conn)
            .await?;
    Ok(at.map(|at| (at, id)))
}

/// One entry and its exact position.
#[derive(Debug)]
pub struct Found {
    pub entry: AuditEntry,
    pub cursor: Cursor,
}

type Row = (
    Uuid,
    OffsetDateTime,
    String,
    Option<Uuid>,
    Option<String>,
    Option<bool>,
    Option<String>,
    Option<Uuid>,
    Option<Uuid>,
    Option<String>,
    Option<bool>,
    Option<String>,
    Option<String>,
);

/// Up to `limit` entries that match `filter`, strictly older than `before`, newest first.
pub async fn fetch(
    conn: &mut PgConnection,
    filter: &Filter,
    before: Option<Cursor>,
    limit: i64,
) -> Result<Vec<Found>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT a.id, a.created_at, a.action, a.actor_user_id, au.username, au.deleted_at IS NOT NULL,
                a.target_type, a.target_id, tu.id, tu.username, tu.deleted_at IS NOT NULL,
                a.details::text, host(a.ip)
         FROM audit_log a
         LEFT JOIN users au ON au.id = a.actor_user_id
         LEFT JOIN users tu ON a.target_type = 'user' AND tu.id = a.target_id
         WHERE ($1::uuid IS NULL OR a.actor_user_id = $1 OR (a.target_type = 'user' AND a.target_id = $1))
           AND ($2::timestamptz IS NULL OR a.created_at >= $2)
           AND ($3::timestamptz IS NULL OR a.created_at < $3)
           AND ($4::text IS NULL OR a.action = $4)
           AND ($5::text IS NULL OR a.target_type = $5)
           AND ($6::timestamptz IS NULL OR (a.created_at, a.id) < ($6, $7))
         ORDER BY a.created_at DESC, a.id DESC
         LIMIT $8",
    )
    .bind(filter.user)
    .bind(filter.from)
    .bind(filter.to)
    .bind(&filter.action)
    .bind(&filter.target_type)
    .bind(before.map(|(at, _)| at))
    .bind(before.map(|(_, id)| id))
    .bind(limit)
    .fetch_all(conn)
    .await?;
    rows.into_iter().map(found).collect()
}

fn found(row: Row) -> Result<Found, sqlx::Error> {
    let (
        id,
        created_at,
        action,
        actor_id,
        actor_name,
        actor_deleted,
        target_type,
        target_id,
        target_user_id,
        target_name,
        target_deleted,
        details,
        ip,
    ) = row;
    let actor = actor_id.map(|id| AuditUser {
        id,
        username: actor_name,
        // The foreign key means the row exists; `deleted` is only `None` if it did not.
        deleted: actor_deleted.unwrap_or(true),
    });
    let target_user = match (target_type.as_deref(), target_id) {
        (Some("user"), Some(id)) => Some(AuditUser {
            id,
            username: target_name,
            // A target row that is gone counts as deleted.
            deleted: target_user_id.is_none() || target_deleted.unwrap_or(false),
        }),
        _ => None,
    };
    let details = match details {
        Some(text) => flatten_details(
            &serde_json::from_str(&text).map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
        ),
        None => Vec::new(),
    };
    let created = WireTime::try_from(created_at).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
    Ok(Found {
        entry: AuditEntry {
            id,
            created_at: created,
            action,
            actor,
            target_type,
            target_id,
            target_user,
            details,
            ip,
        },
        cursor: (created_at, id),
    })
}

/// Flattens the JSON of an entry's details ([ADR 0086]): an object's keys are joined with `.`, an array's items get
/// their index, a scalar is its JSON text (a string without quotes, `null` as `null`). An empty object or array
/// inside the value is one pair with `{}` or `[]`; an empty value at the top (no key) gives no pair. At most
/// [`AUDIT_DETAILS_MAX`] pairs; a value is cut at [`AUDIT_DETAIL_VALUE_MAX_CHARS`] characters.
///
/// [ADR 0086]: ../../../docs/decisions/0086-the-audit-log-view-and-its-csv-export.md
pub fn flatten_details(value: &Value) -> Vec<AuditDetail> {
    let mut out = Vec::new();
    flatten_into(&mut out, "", value);
    out
}

fn flatten_into(out: &mut Vec<AuditDetail>, key: &str, value: &Value) {
    if out.len() >= AUDIT_DETAILS_MAX as usize {
        return;
    }
    let join = |child: &str| {
        if key.is_empty() {
            child.to_owned()
        } else {
            format!("{key}.{child}")
        }
    };
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (child, item) in map {
                flatten_into(out, &join(child), item);
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for (index, item) in items.iter().enumerate() {
                flatten_into(out, &join(&index.to_string()), item);
            }
        }
        Value::Object(_) | Value::Array(_) if key.is_empty() => {}
        other => {
            let text = match other {
                Value::String(s) => s.clone(),
                Value::Object(_) => "{}".to_owned(),
                Value::Array(_) => "[]".to_owned(),
                scalar => scalar.to_string(),
            };
            out.push(AuditDetail {
                key: key.to_owned(),
                value: text
                    .chars()
                    .take(AUDIT_DETAIL_VALUE_MAX_CHARS as usize)
                    .collect(),
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// CSV
// ---------------------------------------------------------------------------------------------------------------------

/// The UTF-8 byte order mark that starts the file.
pub const BOM: &str = "\u{feff}";

/// The header row of the export, with its line ending.
pub const CSV_HEADER: &str = "\"time\",\"action\",\"actor_id\",\"actor\",\"target_type\",\"target_id\",\"target\",\"ip\",\"details\"\r\n";

/// A quoted CSV cell: `"` doubled, and a leading `'` when the text starts with `=`, `+`, `-`, `@`, a tab, a
/// carriage return or a line feed, so that a spreadsheet app reads text, not a formula (OWASP, [ADR 0086]).
///
/// [ADR 0086]: ../../../docs/decisions/0086-the-audit-log-view-and-its-csv-export.md
pub fn push_cell(out: &mut String, text: &str) {
    out.push('"');
    if text.starts_with(['=', '+', '-', '@', '\t', '\r', '\n']) {
        out.push('\'');
    }
    for c in text.chars() {
        if c == '"' {
            out.push('"');
        }
        out.push(c);
    }
    out.push('"');
}

fn user_text(user: Option<&AuditUser>) -> &str {
    match user {
        None => "",
        Some(AuditUser { deleted: true, .. }) => DELETED_USER_TEXT,
        Some(user) => user.username.as_deref().unwrap_or(""),
    }
}

/// One row of the CSV, with its `\r\n`.
pub fn push_row(out: &mut String, entry: &AuditEntry) {
    let details = entry
        .details
        .iter()
        .map(|d| format!("{}={}", d.key, d.value))
        .collect::<Vec<_>>()
        .join("; ");
    let cells = [
        entry.created_at.to_string(),
        entry.action.clone(),
        entry
            .actor
            .as_ref()
            .map(|u| u.id.to_string())
            .unwrap_or_default(),
        user_text(entry.actor.as_ref()).to_owned(),
        entry.target_type.clone().unwrap_or_default(),
        entry.target_id.map(|id| id.to_string()).unwrap_or_default(),
        user_text(entry.target_user.as_ref()).to_owned(),
        entry.ip.clone().unwrap_or_default(),
        details,
    ];
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_cell(out, cell);
    }
    out.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn pairs(value: Value) -> Vec<(String, String)> {
        flatten_details(&value)
            .into_iter()
            .map(|d| (d.key, d.value))
            .collect()
    }

    fn kv(key: &str, value: &str) -> (String, String) {
        (key.to_owned(), value.to_owned())
    }

    #[test]
    fn flattens_objects_arrays_and_scalars() {
        assert_eq!(
            pairs(json!({
                "before": null,
                "after": "Ada",
                "n": 3,
                "ok": true,
                "roles": ["admin", "user"],
                "nested": { "a": { "b": 1.5 }, "list": [{ "x": "y" }] },
            })),
            vec![
                kv("after", "Ada"),
                kv("before", "null"),
                kv("n", "3"),
                kv("nested.a.b", "1.5"),
                kv("nested.list.0.x", "y"),
                kv("ok", "true"),
                kv("roles.0", "admin"),
                kv("roles.1", "user"),
            ],
            "serde_json orders keys, so the order is stable"
        );
    }

    #[test]
    fn an_empty_object_or_array_is_one_pair() {
        assert_eq!(
            pairs(json!({ "a": {}, "b": [], "c": { "d": [] } })),
            vec![kv("a", "{}"), kv("b", "[]"), kv("c.d", "[]")]
        );
        assert!(pairs(json!({})).is_empty());
        assert!(pairs(json!([])).is_empty());
        assert_eq!(pairs(json!("x")), vec![kv("", "x")]);
    }

    #[test]
    fn at_most_100_pairs_and_1000_characters_a_value() {
        let many: serde_json::Map<String, Value> =
            (0..150).map(|i| (format!("k{i:03}"), json!(i))).collect();
        let flat = pairs(Value::Object(many));
        assert_eq!(flat.len(), 100);
        assert_eq!(flat[99].0, "k099");

        let nested = json!({ "a": (0..150).collect::<Vec<_>>() });
        assert_eq!(pairs(nested).len(), 100);

        // Characters, not bytes: 1 000 two-byte characters stay, the 1 001st goes.
        let long = "é".repeat(1500);
        let flat = pairs(json!({ "v": long }));
        assert_eq!(flat[0].1.chars().count(), 1000);
        assert_eq!(flat[0].1.len(), 2000);
        let exact = "x".repeat(1000);
        assert_eq!(pairs(json!({ "v": exact.clone() }))[0].1, exact);
    }

    #[test]
    fn cells_are_quoted_and_defused() {
        let cell = |text: &str| {
            let mut out = String::new();
            push_cell(&mut out, text);
            out
        };
        assert_eq!(cell("plain"), "\"plain\"");
        assert_eq!(cell(""), "\"\"");
        assert_eq!(cell("say \"hi\""), "\"say \"\"hi\"\"\"");
        for lead in ["=", "+", "-", "@", "\t", "\r", "\n"] {
            assert_eq!(cell(&format!("{lead}x")), format!("\"'{lead}x\""));
        }
        assert_eq!(cell("a=b"), "\"a=b\"");
        assert_eq!(cell("'=x"), "\"'=x\"");
        assert_eq!(cell("line\r\nbreak"), "\"line\r\nbreak\"");
        // A line feed first: a spreadsheet app could read the next line as a formula.
        assert_eq!(cell("\n=1+1"), "\"'\n=1+1\"");
    }
}
