//! Small helpers for building queries and reading loosely typed columns.

use rusqlite::types::ValueRef;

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
