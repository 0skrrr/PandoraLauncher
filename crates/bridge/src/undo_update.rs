//! Undoing the last update of an instance's mods, resource packs and shaders.

use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastUpdate {
    /// How many files were updated.
    pub count: usize,
    /// In the format of [`crate::recently_deleted::DATE_FORMAT`].
    pub date: Arc<str>,
}
