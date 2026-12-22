//! Mods that were only added because another mod needed them.

use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusedMod {
    pub file: Arc<str>,
    pub name: Arc<str>,
}
