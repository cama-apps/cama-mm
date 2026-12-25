//! Conversions between Discord snowflakes and the signed IDs SQLite stores.

/// Convert a Discord snowflake into the signed form SQLite stores.
pub fn signed_id(value: u64, label: &str) -> Result<i64, String> {
    cama_domain::guild::signed_discord_id(value)
        .map_err(|_| format!("Discord {label} ID exceeds SQLite INTEGER"))
}

/// Convert an optional Discord snowflake into the signed form SQLite stores.
pub fn optional_signed_id(value: Option<u64>, label: &str) -> Result<Option<i64>, String> {
    value.map(|id| signed_id(id, label)).transpose()
}

/// Convert a stored signed ID back into a Discord snowflake.
pub fn unsigned_id(value: i64, label: &str) -> Result<u64, String> {
    u64::try_from(value).map_err(|_| format!("stored {label} ID is negative"))
}

/// Construct a Discord jump URL for a guild channel message.
#[must_use]
pub fn message_jump_url(guild_id: u64, channel_id: u64, message_id: u64) -> String {
    format!("https://discord.com/channels/{guild_id}/{channel_id}/{message_id}")
}
