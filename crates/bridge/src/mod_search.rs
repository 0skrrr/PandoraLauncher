//! Finding the mod that breaks a game, by turning off half of the mods at a time.

use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModSearchStatus {
    /// Some mods are off. The user should play and tell whether the problem is still there.
    Testing {
        mods_on: usize,
        mods_total: usize,
        /// Counts from 1.
        attempt: usize,
        /// About how many attempts it takes in total.
        attempts: usize,
    },
    /// Done. More than one mod means that they only break together.
    Found {
        mods: Vec<Arc<str>>,
        /// What was left off: one of the found mods, and the mods that need it.
        turned_off: Vec<Arc<str>>,
    },
    /// The problem is there without any mods. All mods are on again.
    NotMods,
}
