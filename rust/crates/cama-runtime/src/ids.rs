//! Conversions between Discord snowflakes and the signed IDs SQLite stores.

/// Convert a Discord snowflake into the signed form SQLite stores.
pub fn signed_id(value: u64, label: &str) -> Result<i64, String> {
    cama_domain::guild::signed_discord_id(value)
        .map_err(|_| format!("Discord {label} ID exceeds SQLite INTEGER"))
}

/// Convert a stored signed ID back into a Discord snowflake.
pub fn unsigned_id(value: i64, label: &str) -> Result<u64, String> {
    u64::try_from(value).map_err(|_| format!("stored {label} ID is negative"))
}
