//! Adding a file from this computer that may be a new version of something the instance has.

use std::sync::Arc;

use crate::install::ContentInstallFile;

/// Something in the instance that a new file looks like a new version of.
#[derive(Debug, Clone)]
pub struct OldVersion {
    pub name: Arc<str>,
    pub version: Arc<str>,
    pub filename: Arc<str>,
    /// Installs the new file in place of the old version.
    pub replacement: ContentInstallFile,
    /// Installs the new file and keeps the old version, also if they have the same file name.
    pub addition: ContentInstallFile,
}
