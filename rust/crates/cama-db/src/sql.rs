//! Small helpers for building queries and reading loosely typed columns.

use std::collections::BTreeSet;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode, params};

/// `count` comma-separated `?` markers, for an `IN (...)` list.
#[must_use]
pub fn placeholders(count: usize) -> String {
    std::iter::repeat_n("?", count)
        .collect::<Vec<_>>()
        .join(",")
}

/// Whether a flag column is set. Older rows hold flags as numbers or text.
#[must_use]
pub fn is_truthy(value: ValueRef<'_>) -> bool {
    match value {
        ValueRef::Null => false,
        ValueRef::Integer(value) => value != 0,
        ValueRef::Real(value) => value != 0.0,
        ValueRef::Text(value) | ValueRef::Blob(value) => !value.is_empty(),
    }
}

/// Whether a player row exists for `(discord_id, guild_id)`.
pub fn player_exists(
    connection: &Connection,
    discord_id: i64,
    guild_id: i64,
) -> Result<bool, rusqlite::Error> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM players WHERE discord_id = ?1 AND guild_id = ?2)",
        params![discord_id, guild_id],
        |row| row.get(0),
    )
}

/// Whether a dig tunnel row exists for `(discord_id, guild_id)`.
pub fn tunnel_exists(
    connection: &Connection,
    discord_id: i64,
    guild_id: i64,
) -> Result<bool, rusqlite::Error> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM tunnels WHERE discord_id = ?1 AND guild_id = ?2)",
        params![discord_id, guild_id],
        |row| row.get(0),
    )
}

/// Whether a table exists in SQLite's main schema catalog.
pub fn table_exists(connection: &Connection, table: &str) -> Result<bool, rusqlite::Error> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )
}

/// Collect the first text column returned by a parameterless query into a set.
pub fn query_string_set(
    connection: &Connection,
    sql: &str,
) -> Result<BTreeSet<String>, rusqlite::Error> {
    let mut statement = connection.prepare(sql)?;
    statement
        .query_map([], |row| row.get(0))?
        .collect::<Result<BTreeSet<_>, _>>()
}

/// Whether a SQLite error represents a constraint violation.
#[must_use]
pub fn is_constraint_violation(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(inner, _) if inner.code == ErrorCode::ConstraintViolation
    )
}
