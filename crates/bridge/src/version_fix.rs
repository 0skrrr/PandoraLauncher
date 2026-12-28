//! Versions of mods that work together, for a game that doesn't start because its mods don't fit.

use std::sync::Arc;

use schema::content::ContentSource;

/// What to change so that the game starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionFix {
    /// The one that solves the conflict comes first. The others are needed because of it.
    pub changes: Vec<VersionChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionChange {
    /// The id of the mod.
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub from: Arc<str>,
    /// `None` turns the mod off.
    pub to: Option<NewVersion>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewVersion {
    pub version: Arc<str>,
    pub sha1: [u8; 20],
    /// `None` if the instance has this version already.
    pub download: Option<VersionDownload>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionDownload {
    pub filename: Arc<str>,
    pub url: Arc<str>,
    pub size: usize,
    pub source: ContentSource,
}

#[derive(Debug, Clone, Default)]
pub struct VersionFixes {
    /// The best one comes first.
    pub fixes: Vec<VersionFix>,
    /// Some versions couldn't be looked up, for example without internet.
    pub incomplete: bool,
}

/// The version without what comes after `+`, which mostly is the version of Minecraft.
pub fn short_version(version: &str) -> &str {
    match version.split_once('+') {
        Some((short, _)) if !short.is_empty() => short,
        _ => version,
    }
}
