//! Saving everything that Pandora keeps as one zip file.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataKind {
    /// The instances, with their mods and settings, but without what they share.
    Instances,
    /// The synced folder: worlds, resource packs, shaders and whatever else instances share.
    Synced,
    /// The skin library, and the skins of players that the user met.
    Skins,
    /// The worlds and packs of Bedrock Edition, and the backups of its worlds.
    Bedrock,
    RecentlyDeleted,
    /// Minecraft itself, Java and other downloads. Pandora can download them again.
    Game,
    /// Pandora's own settings, lists and themes. These are always in the zip file.
    Settings,
}

#[derive(Debug, Default, Clone)]
pub struct DataFound {
    /// How many bytes there are of each kind, without the kinds that have none.
    pub sizes: Vec<(DataKind, u64)>,
}
