use std::{path::Path, sync::Arc, time::SystemTime};

use schema::unique_bytes::UniqueBytes;

/// A skin the game downloaded to show a player.
#[derive(Debug, Clone)]
pub struct SkinMet {
    pub skin: UniqueBytes,
    pub path: Arc<Path>,
    pub seen: SystemTime,
    /// `None` if Pandora didn't see which instance downloaded it.
    pub instance: Option<Arc<str>>,
}
