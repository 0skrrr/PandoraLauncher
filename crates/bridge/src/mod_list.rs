use std::sync::Arc;

use crate::install::ContentDownload;

/// A mod, resource pack or shader from a pasted list.
#[derive(Debug, Clone)]
pub struct ListedContent {
    pub name: Arc<str>,
    pub state: ListedState,
}

#[derive(Debug, Clone)]
pub enum ListedState {
    Available(ContentDownload),
    /// The instance has it already.
    Installed,
    /// It has no version for the instance's loader and Minecraft version.
    NoVersion,
    /// The author only allows downloading it from CurseForge's own website.
    Blocked,
}

#[derive(Debug, Clone, Default)]
pub struct FoundList {
    pub content: Vec<ListedContent>,
    /// Lines that aren't a link to something that exists.
    pub unknown: Vec<String>,
}
