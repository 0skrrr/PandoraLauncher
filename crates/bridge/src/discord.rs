//! Showing on Discord what you play.

/// The number of Pandora's application on discord.com/developers, whose name Discord shows as the
/// game. Set when Pandora is built. Without it, Pandora doesn't offer Discord activity.
pub const APP_ID: Option<&str> = option_env!("PANDORA_DISCORD_APP_ID");
