use std::path::PathBuf;

use schema::instance::InstanceConfiguration;

/// Something that can become an instance.
#[derive(Debug, Clone)]
pub struct FoundFolder {
    /// The folder with the mods, worlds and so on.
    pub minecraft: PathBuf,
    pub icon: Option<PathBuf>,
    pub name: String,
    /// The Minecraft version is empty if Pandora can't tell.
    pub configuration: InstanceConfiguration,
    pub mods: usize,
    pub worlds: usize,
    /// How many bytes are copied.
    pub size: u64,
}
