//! Player balances and the guild reserve, as every feature reads and writes them.

use rusqlite::{Connection, OptionalExtension, params};

/// A player's balance, or `None` when they are not registered in the guild.
pub fn player_balance(
    connection: &Connection,
    discord_id: i64,
    guild_id: i64,
) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(
            "SELECT COALESCE(jopacoin_balance,0) FROM players
             WHERE discord_id=?1 AND guild_id=?2",
            params![discord_id, guild_id],
            |row| row.get(0),
        )
        .optional()
}

/// The JC held in the guild's reserve.
pub fn nonprofit_total(connection: &Connection, guild_id: i64) -> rusqlite::Result<i64> {
    connection
        .query_row(
            "SELECT COALESCE(total_collected,0) FROM nonprofit_fund WHERE guild_id=?1",
            [guild_id],
            |row| row.get(0),
        )
        .optional()
        .map(Option::unwrap_or_default)
}

/// Replace the guild's reserve in the caller's transaction and ledger context.
pub fn set_nonprofit_total(
    connection: &Connection,
    guild_id: i64,
    total: i64,
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO nonprofit_fund (guild_id,total_collected,updated_at)
         VALUES (?1,?2,CURRENT_TIMESTAMP)
         ON CONFLICT(guild_id) DO UPDATE SET
           total_collected=excluded.total_collected,
           updated_at=CURRENT_TIMESTAMP",
        params![guild_id, total],
    )?;
    Ok(())
}

/// Credit collected JC in the caller's transaction and ledger context.
pub fn credit_nonprofit(
    connection: &Connection,
    guild_id: i64,
    amount: i64,
) -> rusqlite::Result<()> {
    if amount > 0 {
        let changed = connection.execute(
            "INSERT INTO nonprofit_fund (guild_id,total_collected,updated_at)
             VALUES (?1,?2,CURRENT_TIMESTAMP)
             ON CONFLICT(guild_id) DO UPDATE SET
               total_collected=COALESCE(nonprofit_fund.total_collected,0)+excluded.total_collected,
               updated_at=CURRENT_TIMESTAMP
             WHERE COALESCE(nonprofit_fund.total_collected,0)<=?3",
            params![guild_id, amount, i64::MAX - amount],
        )?;
        if changed == 0 {
            return Err(rusqlite::Error::ToSqlConversionFailure(
                "nonprofit balance overflow".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonprofit_deposits_cannot_overflow_the_integer_balance() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch("CREATE TABLE nonprofit_fund(guild_id INTEGER PRIMARY KEY,total_collected INTEGER,updated_at TEXT)").unwrap();
        credit_nonprofit(&connection, 7, i64::MAX).unwrap();
        assert!(credit_nonprofit(&connection, 7, 1).is_err());
        assert_eq!(
            connection
                .query_row(
                    "SELECT total_collected FROM nonprofit_fund WHERE guild_id=7",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            i64::MAX
        );
    }
}
