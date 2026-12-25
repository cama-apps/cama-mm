//! Attribution for balance changes.
//!
//! The ledger triggers copy the single `economy_ledger_context` row into every
//! ledger entry they write. Set it before changing a balance and clear it
//! before committing. Callers must hold a single immediate write transaction
//! across setting the context, updating balances (and reading
//! `last_insert_rowid()` where linked), and clearing the row.

use std::borrow::Cow;

use rusqlite::{Connection, params};

/// Why the balance changes that follow happen.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LedgerContext<'a> {
    pub source: &'a str,
    pub reason: Cow<'a, str>,
    pub actor_id: Option<i64>,
    pub related_type: Option<&'a str>,
    pub related_id: Option<String>,
    /// Serialized JSON.
    pub metadata: Option<Cow<'a, str>>,
}

impl<'a> LedgerContext<'a> {
    #[must_use]
    pub fn new(source: &'a str, reason: impl Into<Cow<'a, str>>) -> Self {
        Self {
            source,
            reason: reason.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn actor(mut self, discord_id: impl Into<Option<i64>>) -> Self {
        self.actor_id = discord_id.into();
        self
    }

    /// The record the change belongs to, such as a match or another player.
    #[must_use]
    pub fn related(mut self, kind: &'a str, id: impl ToString) -> Self {
        self.related_id = Some(id.to_string());
        self.related_type(kind)
    }

    /// The kind of record the change belongs to, when no ID names it.
    #[must_use]
    pub fn related_type(mut self, kind: &'a str) -> Self {
        self.related_type = Some(kind);
        self
    }

    #[must_use]
    pub fn metadata(mut self, json: impl Into<Cow<'a, str>>) -> Self {
        self.metadata = Some(json.into());
        self
    }

    /// Attribute every balance change from here until [`clear`].
    pub fn set(&self, connection: &Connection) -> rusqlite::Result<()> {
        connection.execute(
            "INSERT OR REPLACE INTO economy_ledger_context
                 (id, source, actor_id, related_type, related_id, reason, metadata)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                self.source,
                self.actor_id,
                self.related_type,
                self.related_id,
                self.reason,
                self.metadata,
            ],
        )?;
        Ok(())
    }

    /// Attribute only the balance changes that `operation` makes.
    pub fn during<T>(
        &self,
        connection: &Connection,
        operation: impl FnOnce() -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        self.set(connection)?;
        let outcome = operation();
        let cleared = clear(connection);
        let value = outcome?;
        cleared?;
        Ok(value)
    }
}

/// Leave the balance changes that follow unattributed.
pub fn clear(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute("DELETE FROM economy_ledger_context", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::fast_migrated_database;

    #[test]
    fn a_context_covers_its_operation_and_is_cleared_even_after_a_failure() {
        let database = fast_migrated_database();
        let connection = crate::open_runtime_connection(database.path()).unwrap();
        let recorded = || {
            connection.query_row(
                "SELECT json_array(source, actor_id, related_type, related_id, reason, metadata)
                 FROM economy_ledger_context",
                [],
                |row| row.get::<_, String>(0),
            )
        };
        let context = LedgerContext::new("tip", "tip sender debit")
            .actor(7)
            .related("player_tip", 8)
            .metadata("{}");
        assert_eq!(
            context.during(&connection, recorded).unwrap(),
            r#"["tip",7,"player_tip","8","tip sender debit","{}"]"#
        );
        assert_eq!(recorded(), Err(rusqlite::Error::QueryReturnedNoRows));
        assert!(
            context
                .during(&connection, || Err::<(), _>(rusqlite::Error::InvalidQuery))
                .is_err()
        );
        assert_eq!(recorded(), Err(rusqlite::Error::QueryReturnedNoRows));

        context.set(&connection).unwrap();
        LedgerContext::new("mana", "stipend")
            .related_type("bankruptcy_stipend")
            .set(&connection)
            .unwrap();
        assert_eq!(
            recorded().unwrap(),
            r#"["mana",null,"bankruptcy_stipend",null,"stipend",null]"#
        );
    }
}
