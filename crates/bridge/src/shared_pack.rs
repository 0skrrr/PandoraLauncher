use std::{path::PathBuf, sync::Arc};

/// How an instance is shared with others.
#[derive(Debug, Clone, Default)]
pub struct SharedPack {
    /// The link or file that this instance gets its pack from.
    pub follows: Option<Arc<str>>,
    /// Where this instance was saved for others to follow.
    pub shared_to: Option<PathBuf>,
}
