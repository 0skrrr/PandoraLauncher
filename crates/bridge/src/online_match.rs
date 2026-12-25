//! Linking files that were added by hand to what they are on Modrinth or CurseForge.

use std::sync::Arc;

use schema::content::ContentSource;

/// How sure it is that something online is the same as a file. Later is surer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Certainty {
    /// Only what the user searched for.
    Different,
    SimilarName,
    SameName,
    /// The site has this exact file.
    SameFile,
}

#[derive(Debug, Clone)]
pub struct OnlineMatch {
    pub source: ContentSource,
    pub certainty: Certainty,
    pub name: Arc<str>,
    /// Empty if unknown.
    pub author: Arc<str>,
    pub description: Arc<str>,
    pub icon_url: Option<Arc<str>>,
    pub url: Arc<str>,
}

/// A mod, resource pack or shader of an instance, with what it could be online, best first.
#[derive(Debug, Clone)]
pub struct LocalFile {
    pub hash: [u8; 20],
    pub name: Arc<str>,
    pub matches: Vec<OnlineMatch>,
}

#[derive(Debug, Clone, Default)]
pub struct FoundMatches {
    pub files: Vec<LocalFile>,
    /// The sites that didn't answer, and why.
    pub failed: Vec<(&'static str, String)>,
}

#[derive(Debug, Clone)]
pub struct ContentLink {
    pub hash: [u8; 20],
    /// What the file is now, or `None` to undo a link.
    pub to: Option<OnlineMatch>,
}
