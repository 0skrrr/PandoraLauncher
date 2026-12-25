use std::sync::Arc;

use schema::unique_bytes::UniqueBytes;

/// A texture with only a part of a skin, such as a hat, to put on other skins.
#[derive(Debug, Clone, PartialEq)]
pub struct SkinPart {
    pub name: Arc<str>,
    pub png: UniqueBytes,
}

#[derive(Debug)]
pub enum SkinPartChange {
    Add {
        name: Arc<str>,
        png: Arc<[u8]>,
    },
    Rename {
        from: Arc<str>,
        to: Arc<str>,
    },
    Delete {
        name: Arc<str>,
    },
}

/// A skin from the editor that's in the library now.
#[derive(Debug, Clone)]
pub struct SavedSkin {
    /// Its file in the library, to replace it with a newer version later.
    pub file: Arc<str>,
    pub skin: UniqueBytes,
}
