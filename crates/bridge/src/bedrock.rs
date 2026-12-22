use std::{path::PathBuf, sync::Arc};

use schema::unique_bytes::UniqueBytes;

/// The Bedrock Edition of this computer.
#[derive(Debug, Clone, Default)]
pub struct Bedrock {
    pub game: BedrockGame,
    /// Always empty if `game` manages its own add-ons.
    pub packs: Vec<BedrockPack>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum BedrockGame {
    /// Minecraft for Windows, with the folder that its packs are in.
    Windows { folder: PathBuf },
    /// The app that runs Minecraft for Windows on a Mac. It keeps the packs itself.
    Blockintosh { app: PathBuf },
    /// It's not on this computer, but could be.
    Missing,
    /// There's no Bedrock Edition for this system.
    #[default]
    Unavailable,
}

#[derive(Debug, Clone)]
pub struct BedrockPack {
    /// Where it is in the folder of the game.
    pub path: Arc<str>,
    pub kind: BedrockPackKind,
    pub name: Arc<str>,
    pub version: Arc<str>,
    pub icon: Option<UniqueBytes>,
    pub size: u64,
}

/// What became of a download.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BedrockInstalled {
    /// How many packs were added.
    pub packs: usize,
    /// The files that the game, or the app that runs it, has to open itself.
    pub to_open: Vec<PathBuf>,
    /// The app to open them with. `None` for the one that the system uses.
    pub app: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BedrockPackKind {
    Behavior,
    Resources,
    Skins,
}

impl BedrockPackKind {
    pub const ALL: [Self; 3] = [Self::Behavior, Self::Resources, Self::Skins];

    pub fn folder(self) -> &'static str {
        match self {
            Self::Behavior => "behavior_packs",
            Self::Resources => "resource_packs",
            Self::Skins => "skin_packs",
        }
    }
}
